use async_trait::async_trait;
use lr_cli::commands::confirm::Console;
use lr_cli::commands::down_cmd::{Roles, ServiceState};
use lr_cli::commands::rights::{agree, Need, Session};
use lr_cli::commands::service_cmd::restart_runner_services_on;
use lr_cli::commands::slow::{Step, Ticker};
use lr_cli::commands::up_cmd::RunningRoles;
use lr_cli::commands::upgrade_copies::{finish, look, Binaries, Finished, Found, Machine};
use lr_cli::commands::upgrade_hooks::Registrations;
use lr_cli::commands::upgrade_pool::{LinkAnswer, PoolRunner};
use lr_cli::os_service::{Action, Os, System};
use lr_cli::paths::Layout;
use lr_cli::render::Level;
use lr_proto::{DownMode, DrainReason};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A service manager that restarts every service asked of it.
struct Restarts;

impl System for Restarts {
    fn apply(&self, _action: &Action) -> Result<(), String> {
        Ok(())
    }
}

/// A scripted update of the broker service.
pub type Update = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>;

/// What [`FakeRoles`] records when the live line is removed.
pub const LIVE_END: &str = "<live end>";

/// An installation in `dir` with runner `r1`.
pub fn with_runner(dir: &super::TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(root.join("runner").join("r1")).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    Layout::new(root, config)
}

/// The texts a watched file had at each step of a command.
#[derive(Clone, Default)]
pub struct Watch {
    pub file: PathBuf,
    pub texts: Arc<Mutex<Vec<(String, String)>>>,
    /// Written to the file of this name beside the watched one when the hub is told to stop.
    pub changed_at_stop: Option<(String, String)>,
    /// Written to the watched file when a binary is replaced.
    pub changed_at_replace: Option<String>,
}

impl Watch {
    pub fn look(&self, step: &str) {
        if let Ok(text) = std::fs::read_to_string(&self.file) {
            self.texts.lock().unwrap().push((step.to_string(), text));
        }
    }
}

/// How often something was asked.
pub struct Probes(pub tokio::sync::Semaphore);

impl Default for Probes {
    fn default() -> Probes {
        Probes(tokio::sync::Semaphore::new(0))
    }
}

/// A job the runner services hold until the test ends it: until then no service that was told
/// to stop has stopped.
#[derive(Default)]
pub struct HeldJob {
    pub ended: AtomicBool,
    /// The services do not answer on their control channel while the job runs.
    pub channel_lost: bool,
    /// The service manager starts the drained service again once the job has ended: a new
    /// process with another pid stands there.
    pub restarts: bool,
    /// Gets a permit each time a drained runner is asked whether it is still there.
    pub probed: Probes,
    pub interrupt: tokio::sync::Notify,
}

/// Running roles whose runners keep answering for `answers_left` probes (`usize::MAX`: they
/// never exit); the broker is an OS service when `service`.
pub struct FakeRoles {
    pub service: bool,
    pub is_live: bool,
    pub lived: Mutex<Vec<String>>,
    answers_left: AtomicUsize,
    pub told: Mutex<Vec<(String, DownMode)>>,
    pub reasons: Mutex<Vec<Option<DrainReason>>>,
    pub lock_file: Mutex<Option<PathBuf>>,
    pub lock_seen: Mutex<Vec<bool>>,
    pub hub_stops: AtomicUsize,
    pub broker_stops: AtomicUsize,
    pub jobs: Mutex<Option<Vec<String>>>,
    pub listed: Mutex<Option<Vec<lr_cli::commands::upgrade_jobs::RunningJob>>>,
    pub unreadable: Mutex<Vec<String>>,
    /// The runners that joined the broker of this machine.
    pub joined: Mutex<Vec<String>>,
    pub outcomes: Mutex<Vec<(String, String)>>,
    pub said: Mutex<Vec<String>>,
    pub said_err: Mutex<Vec<String>>,
    pub broker_unreachable: bool,
    pub broker_state: ServiceState,
    pub after_restart: Mutex<Vec<PoolRunner>>,
    /// The runners installed as OS services: whether each runs (`None`: not known).
    pub service_runners: BTreeMap<String, Option<bool>>,
    /// The runners of which it cannot be told whether they are OS services, with the reason.
    pub service_doubts: BTreeMap<String, String>,
    /// The runners whose control channel cannot be opened, with the reason.
    pub closed_channels: BTreeMap<String, String>,
    pub held_job: Option<Arc<HeldJob>>,
    /// A job a runner took after the binary was replaced.
    pub late_job: Option<Arc<HeldJob>>,
    /// The runners whose systemd unit has `Restart=always`.
    pub restart_always: std::collections::BTreeSet<String>,
    pub service_unreachable: bool,
    /// The runners that refuse the request to stop.
    pub refuses: std::collections::BTreeSet<String>,
    /// The runners that keep answering whatever `answers_left` says.
    pub stays: std::collections::BTreeSet<String>,
    /// The broker service of this machine and the version of its binary.
    pub machine_broker: Option<Option<String>>,
    pub pool_hangs: bool,
    /// The runners show up in `after_restart` only this long after the first question.
    pub back_after: Option<std::time::Duration>,
    /// What the pool holds before `back_after` has passed.
    pub before_back: Vec<PoolRunner>,
    /// The question about the pool, counted from 1, that never answers.
    pub hang_call: Option<usize>,
    pool_asked: AtomicUsize,
    pub first_asked: Mutex<Option<tokio::time::Instant>>,
    pub service_rights: bool,
    pub service_starts: Mutex<Vec<Vec<String>>>,
    pub dashboard: bool,
    pub dashboard_fails: bool,
    pub dashboard_starts: AtomicUsize,
    /// The binaries the dashboard and the runner services were started from.
    pub started_from: Mutex<Vec<PathBuf>>,
    /// What the control channel of every runner answers.
    pub link: LinkAnswer,
    /// The runner whose control channel never answers; with it set, the others answer only
    /// after a second.
    pub link_hangs: Option<String>,
    /// Every control channel answers once and is silent from then on.
    pub link_once: bool,
    link_asked: AtomicUsize,
    /// The unmanaged runners registered in the broker of this machine.
    pub unmanaged: Registrations,
    /// Whether the registrations were asked for with a running hub.
    pub unmanaged_asked: Mutex<Vec<bool>>,
    /// The definition of the installed broker service.
    pub definition: Option<String>,
    /// The environment of the shell.
    pub env: Vec<(String, String)>,
    /// The configuration files of the broker service; any other does not exist.
    pub service_files: Vec<(String, Result<String, std::io::ErrorKind>)>,
    pub watch: Watch,
    /// What the roles were told, in order; shared with the other fakes of a test.
    pub events: Arc<Mutex<Vec<String>>>,
    pub agrees: bool,
    /// The rights are asked for as this session would, instead of `agrees`.
    pub session: Option<Session>,
    /// The binaries that do not exist.
    pub missing: Vec<PathBuf>,
    /// The programs the runner services start; a runner without one cannot be read.
    pub service_programs: BTreeMap<String, PathBuf>,
    pub service_old: bool,
    pub service_needs_repair: bool,
    pub runner_needs_limit: bool,
    pub old_autostart_entries: bool,
    pub update_fails: bool,
    /// The update of the broker service, run instead of the plain answer when set.
    pub update: Mutex<Option<Update>>,
    /// The roles that answer after they were started.
    pub answering: Mutex<RunningRoles>,
    /// The steps, in order.
    pub steps: Mutex<Vec<Ticker>>,
    /// The Linux machine whose other localrunner binaries are looked for, with the
    /// registrations known before the upgrade; none is looked for without it.
    pub machine: Option<(Arc<dyn Machine>, Registrations)>,
    /// What starts the helper with the rights; without it every step asks for itself.
    pub helper: Option<HelperStart>,
}

/// The elevation of a helper and the installation it is started for.
pub struct HelperStart {
    pub elevator: Arc<dyn lr_cli::config_edit::Elevator + Send + Sync>,
    pub root: PathBuf,
    /// A file in place of the new binary.
    pub exe: PathBuf,
}

impl FakeRoles {
    pub fn new(service: bool, answers_left: usize) -> FakeRoles {
        FakeRoles {
            service,
            is_live: false,
            lived: Mutex::new(Vec::new()),
            answers_left: AtomicUsize::new(answers_left),
            told: Mutex::new(Vec::new()),
            reasons: Mutex::new(Vec::new()),
            lock_file: Mutex::new(None),
            lock_seen: Mutex::new(Vec::new()),
            hub_stops: AtomicUsize::new(0),
            broker_stops: AtomicUsize::new(0),
            jobs: Mutex::new(None),
            listed: Mutex::new(None),
            unreadable: Mutex::new(Vec::new()),
            joined: Mutex::new(Vec::new()),
            outcomes: Mutex::new(Vec::new()),
            said: Mutex::new(Vec::new()),
            said_err: Mutex::new(Vec::new()),
            broker_unreachable: false,
            broker_state: ServiceState::NotInstalled,
            after_restart: Mutex::new(Vec::new()),
            service_runners: BTreeMap::new(),
            service_doubts: BTreeMap::new(),
            closed_channels: BTreeMap::new(),
            held_job: None,
            late_job: None,
            restart_always: Default::default(),
            service_unreachable: false,
            refuses: Default::default(),
            stays: Default::default(),
            machine_broker: None,
            pool_hangs: false,
            back_after: None,
            before_back: Vec::new(),
            hang_call: None,
            pool_asked: AtomicUsize::new(0),
            first_asked: Mutex::new(None),
            service_rights: true,
            service_starts: Mutex::new(Vec::new()),
            dashboard: false,
            dashboard_fails: false,
            dashboard_starts: AtomicUsize::new(0),
            started_from: Mutex::default(),
            link: LinkAnswer::Unaskable("the test asks no channel".into()),
            link_hangs: None,
            link_once: false,
            link_asked: AtomicUsize::new(0),
            unmanaged: Registrations::Known(Vec::new()),
            unmanaged_asked: Mutex::default(),
            definition: None,
            env: Vec::new(),
            service_files: Vec::new(),
            watch: Watch::default(),
            events: Arc::default(),
            agrees: true,
            session: None,
            missing: Vec::new(),
            service_programs: BTreeMap::new(),
            service_old: true,
            service_needs_repair: false,
            runner_needs_limit: false,
            old_autostart_entries: false,
            update_fails: false,
            update: Mutex::new(None),
            answering: Mutex::default(),
            steps: Mutex::default(),
            machine: None,
            helper: None,
        }
    }

    /// A broker whose admin channel cannot be reached; `state` is what the OS says of it.
    pub fn unreachable_broker(state: ServiceState) -> FakeRoles {
        FakeRoles {
            broker_unreachable: true,
            broker_state: state,
            ..FakeRoles::new(true, 0)
        }
    }

    pub fn said_err(&self) -> Vec<String> {
        self.said_err.lock().unwrap().clone()
    }

    pub fn said(&self) -> Vec<String> {
        self.said.lock().unwrap().clone()
    }

    pub fn broker_stops(&self) -> usize {
        self.broker_stops.load(Ordering::SeqCst)
    }

    fn jobs_now(&self) -> Option<Vec<lr_cli::commands::upgrade_jobs::RunningJob>> {
        let mut listed = self.listed.lock().unwrap().clone()?;
        let late = self.late_job.as_ref().filter(|j| {
            !j.ended.load(Ordering::SeqCst)
                && self.events.lock().unwrap().iter().any(|e| e == "replace")
        });
        if let Some(job) = late {
            listed.push(lr_cli::commands::upgrade_jobs::RunningJob {
                job: "j9".into(),
                runner: Some("local:r1".into()),
                running_ms: Some(10),
            });
            job.probed.0.add_permits(1);
        }
        Some(listed)
    }

    fn event(&self, line: impl Into<String>) {
        self.events.lock().unwrap().push(line.into());
    }
}

#[async_trait]
impl Roles for FakeRoles {
    async fn stop_runner(
        &self,
        name: &str,
        mode: DownMode,
        reason: Option<DrainReason>,
    ) -> Result<bool, String> {
        self.event(format!("drain {name}"));
        self.told.lock().unwrap().push((name.to_string(), mode));
        self.reasons.lock().unwrap().push(reason);
        if let Some(path) = self.lock_file.lock().unwrap().as_ref() {
            self.lock_seen.lock().unwrap().push(path.exists());
        }
        if self.refuses.contains(name) {
            return Err("refused".into());
        }
        Ok(!self.service_unreachable)
    }

    async fn runner_service_pid(&self, _name: &str) -> Option<u32> {
        let job = self.held_job.as_ref().filter(|j| j.restarts)?;
        Some(match job.ended.load(Ordering::SeqCst) {
            true => 200,
            false => 100,
        })
    }

    async fn runner_restarts_always(&self, name: &str) -> bool {
        self.restart_always.contains(name)
    }

    fn machine_broker_service(&self) -> Option<Option<String>> {
        self.machine_broker.clone()
    }

    async fn runner_service_program(&self, name: &str) -> Option<PathBuf> {
        self.service_programs.get(name).cloned()
    }

    async fn runner_service_doubt(&self, name: &str) -> Option<String> {
        self.service_doubts.get(name).cloned()
    }

    async fn runner_service(&self, name: &str) -> Option<Option<bool>> {
        if self.service_doubts.contains_key(name) {
            return Some(None);
        }
        let state = self.service_runners.get(name).copied()?;
        let told = self.told.lock().unwrap().iter().any(|(n, _)| n == name);
        if !told || self.service_unreachable || state.is_none() {
            return Some(state);
        }
        if let Some(job) = self.held_job.as_ref().filter(|j| j.restarts) {
            let again = job.ended.load(Ordering::SeqCst) && job.channel_lost;
            return Some((!again).then_some(true));
        }
        Some(Some(match &self.held_job {
            Some(job) => !job.ended.load(Ordering::SeqCst),
            None => self.answers_left.load(Ordering::SeqCst) > 0,
        }))
    }

    async fn runner_channel(&self, name: &str) -> Result<(), String> {
        self.closed_channels.get(name).cloned().map_or(Ok(()), Err)
    }

    async fn dashboard_running(&self) -> bool {
        self.dashboard
    }

    fn broker_service_definition(&self) -> Option<String> {
        self.definition.clone()
    }

    fn broker_service_file(&self, name: &str) -> std::io::Result<String> {
        match self.service_files.iter().find(|(n, _)| n == name) {
            Some((_, Ok(text))) => Ok(text.clone()),
            Some((_, Err(kind))) => Err((*kind).into()),
            None => Err(std::io::ErrorKind::NotFound.into()),
        }
    }

    fn env(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    async fn runner_link(&self, name: &str) -> LinkAnswer {
        if let Some(hanging) = &self.link_hangs {
            if hanging == name {
                std::future::pending::<()>().await;
            }
            let later = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
            tokio::time::sleep_until(later).await;
        }
        if self.link_once && self.link_asked.fetch_add(1, Ordering::SeqCst) > 0 {
            return LinkAnswer::Silent;
        }
        self.link.clone()
    }

    async fn unmanaged_runners(&self, hub: bool) -> Registrations {
        if self.unmanaged != Registrations::Known(Vec::new()) {
            self.event("read registrations");
        }
        self.unmanaged_asked.lock().unwrap().push(hub);
        self.unmanaged.clone()
    }

    fn freeze_helper(&self, installed: &Path, found: &Registrations) -> Vec<(Level, String)> {
        let Registrations::Known(known) = found else {
            return Vec::new();
        };
        let names: Vec<&str> = known.iter().map(|r| r.name.as_str()).collect();
        if names.is_empty() {
            return Vec::new();
        }
        self.event(format!(
            "helper of {} from {}",
            names.join(","),
            installed.display()
        ));
        vec![(Level::Info, "the helper is set up".into())]
    }

    fn raise_autostart_entries(&self) -> Vec<(Level, String)> {
        if !self.old_autostart_entries {
            return Vec::new();
        }
        self.event("raise autostart entries");
        vec![(Level::Info, "autostart entry runner-r1 is raised".into())]
    }

    async fn other_copies(&self, binaries: &Binaries, _hub: bool) -> Found {
        match &self.machine {
            Some((m, known)) => look(m.as_ref(), Os::Linux, binaries, known.clone(), self.service),
            None => Found::nothing(),
        }
    }

    async fn finish_copies(
        &self,
        binaries: &Binaries,
        found: &Found,
        registrations: Registrations,
        rights: bool,
    ) -> Finished {
        match &self.machine {
            Some((m, _)) => finish(m.as_ref(), binaries, found, registrations, rights),
            None => Finished::untouched(registrations),
        }
    }

    async fn start_helper(
        &self,
        _exe: &Path,
        steps: &lr_cli::commands::rights_helper::Steps,
    ) -> Result<Option<lr_cli::commands::rights_helper::Helper>, String> {
        let Some(helper) = &self.helper else {
            return Ok(None);
        };
        let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1));
        lr_cli::commands::rights_helper::start(
            helper.elevator.clone(),
            Arc::new(clock),
            &helper.root,
            &helper.exe,
            steps,
        )
        .await
    }

    async fn start_dashboard(&self, exe: &Path) -> Result<String, String> {
        self.started_from.lock().unwrap().push(exe.to_path_buf());
        self.dashboard_starts.fetch_add(1, Ordering::SeqCst);
        match self.dashboard_fails {
            true => Err("the port is busy".into()),
            false => Ok("http://127.0.0.1:50000/?token=t".into()),
        }
    }

    async fn start_runner_services(&self, names: &[String], exe: &Path) -> Vec<String> {
        self.event(format!("start services {}", names.join(" ")));
        self.started_from.lock().unwrap().push(exe.to_path_buf());
        self.service_starts.lock().unwrap().push(names.to_vec());
        if !self.service_rights {
            return Vec::new();
        }
        restart_runner_services_on(&Restarts, Os::current(), names, &|line| self.say(line));
        names.to_vec()
    }

    async fn running_jobs(&self) -> Option<Vec<String>> {
        self.jobs.lock().unwrap().clone()
    }

    async fn running_job_list(&self) -> Option<Vec<lr_cli::commands::upgrade_jobs::RunningJob>> {
        self.jobs_now()
    }

    async fn unreadable_brokers(&self) -> Vec<String> {
        self.unreadable.lock().unwrap().clone()
    }

    async fn idle_runners(&self, names: &[String]) -> Vec<String> {
        let listed = self.jobs_now();
        let seen = lr_cli::commands::upgrade_jobs::Activity {
            listing: listed.is_some(),
            running_jobs: listed.unwrap_or_default(),
            unreadable: self.unreadable.lock().unwrap().clone(),
            ..Default::default()
        };
        seen.idle(names)
    }

    async fn joined_runners(&self) -> Vec<String> {
        self.joined.lock().unwrap().clone()
    }

    async fn job_outcome(&self, job: &str) -> Option<String> {
        self.outcomes
            .lock()
            .unwrap()
            .iter()
            .find(|(j, _)| j == job)
            .map(|(_, o)| o.clone())
    }

    fn say(&self, line: &str) {
        self.said.lock().unwrap().push(line.to_string());
    }

    fn step(&self, ticker: Ticker) -> Step {
        self.steps.lock().unwrap().push(ticker);
        Step::default()
    }

    fn is_live(&self) -> bool {
        self.is_live
    }

    fn live(&self, line: &str) {
        self.lived.lock().unwrap().push(line.to_string());
    }

    fn live_end(&self) {
        self.lived.lock().unwrap().push(LIVE_END.to_string());
    }

    async fn runner_answers(&self, name: &str) -> bool {
        if self.stays.contains(name) {
            return true;
        }
        if let Some(job) = &self.held_job {
            job.probed.0.add_permits(1);
            return !job.channel_lost && (job.restarts || !job.ended.load(Ordering::SeqCst));
        }
        let left = self.answers_left.load(Ordering::SeqCst);
        if left == usize::MAX {
            return true;
        }
        if left == 0 {
            return false;
        }
        self.answers_left.store(left - 1, Ordering::SeqCst);
        true
    }

    async fn stop_hub(&self) -> Result<bool, String> {
        self.event("stop hub");
        self.watch.look("stop hub");
        if let Some((name, text)) = &self.watch.changed_at_stop {
            std::fs::write(self.watch.file.with_file_name(name), text).unwrap();
        }
        self.hub_stops.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }

    async fn stop_broker(&self) -> Result<Option<Vec<String>>, String> {
        self.broker_stops.fetch_add(1, Ordering::SeqCst);
        if self.broker_unreachable {
            return Ok(None);
        }
        match self.service {
            true => Ok(Some(vec!["runs as an OS service and stays".into()])),
            false => Ok(Some(Vec::new())),
        }
    }

    fn broker_is_service(&self) -> bool {
        self.service
    }

    async fn answering_roles(&self, _layout: &Layout) -> RunningRoles {
        self.answering.lock().unwrap().clone()
    }

    fn broker_service_is_old(&self) -> bool {
        self.service_old
    }

    fn broker_service_needs_repair(&self) -> bool {
        self.service_needs_repair
    }

    fn runner_service_needs_limit(&self, _name: &str) -> bool {
        self.runner_needs_limit
    }

    fn agree_rights(&self, steps: &[Need<'_>], yes: bool, console: &mut Console<'_>) -> bool {
        let named: Vec<&str> = steps.iter().map(|s| s.what).collect();
        self.event(format!("agree rights: {}", named.join(", ")));
        match &self.session {
            Some(session) => agree(steps, session, Os::current(), yes, console),
            None => self.agrees,
        }
    }

    fn binary_source_exists(&self, path: &Path) -> bool {
        !self.missing.iter().any(|m| m == path)
    }

    async fn update_broker_service(&self, _exe: &Path) -> Result<(), String> {
        self.event("update service");
        let update = self.update.lock().unwrap().take();
        if let Some(update) = update {
            return update.await;
        }
        match self.update_fails {
            true => Err("administrator rights were not granted".into()),
            false => Ok(()),
        }
    }

    fn say_err(&self, line: &str) {
        self.said_err.lock().unwrap().push(line.to_string());
    }

    async fn broker_service_state(&self) -> ServiceState {
        self.broker_state
    }

    async fn pool_after_restart(&self) -> Vec<PoolRunner> {
        let call = self.pool_asked.fetch_add(1, Ordering::SeqCst) + 1;
        if self.pool_hangs || self.hang_call == Some(call) {
            let far = tokio::time::Instant::now() + std::time::Duration::from_secs(3600);
            tokio::time::sleep_until(far).await;
        }
        if let Some(delay) = self.back_after {
            let first = *self
                .first_asked
                .lock()
                .unwrap()
                .get_or_insert(tokio::time::Instant::now());
            if first.elapsed() < delay {
                return self.before_back.clone();
            }
        }
        self.after_restart.lock().unwrap().clone()
    }
}

/// The role side of `config` commands: whether writing needs rights, which roles were reloaded
/// (running ones answer `reloaded` with `restart_required`, `refuse` makes them refuse,
/// `reload_error` makes the call fail) and restarted, and a restart command named after the
/// role.
pub struct FakeControl {
    pub rights: bool,
    pub running: bool,
    pub refuse: Option<String>,
    pub reload_error: Option<String>,
    pub restart_required: Vec<String>,
    pub broker_service: bool,
    reloads: Mutex<Vec<lr_cli::commands::down_cmd::Target>>,
    restarts: Mutex<Vec<lr_cli::commands::down_cmd::Target>>,
}

impl FakeControl {
    pub fn new(rights: bool, running: bool) -> FakeControl {
        FakeControl {
            rights,
            running,
            refuse: None,
            reload_error: None,
            restart_required: Vec::new(),
            broker_service: false,
            reloads: Mutex::new(Vec::new()),
            restarts: Mutex::new(Vec::new()),
        }
    }

    pub fn reloads(&self) -> Vec<lr_cli::commands::down_cmd::Target> {
        self.reloads.lock().unwrap().clone()
    }

    pub fn restarts(&self) -> Vec<lr_cli::commands::down_cmd::Target> {
        self.restarts.lock().unwrap().clone()
    }
}

fn role_name(role: &lr_cli::commands::down_cmd::Target) -> String {
    use lr_cli::commands::down_cmd::Target;
    match role {
        Target::Runner(n) => n.clone(),
        Target::Hub => "hub".into(),
        Target::Broker => "broker".into(),
    }
}

#[async_trait(?Send)]
impl lr_cli::config_edit::RoleControl for FakeControl {
    fn needs_rights(&self, _path: &std::path::Path) -> bool {
        self.rights
    }

    fn clock(&self) -> &dyn lr_abstractions::Clock {
        &lr_exec::SystemClock
    }

    async fn reload(
        &self,
        _layout: &Layout,
        _target: &lr_cli::config_edit::Target,
        role: &lr_cli::commands::down_cmd::Target,
    ) -> Result<lr_cli::commands::reload_cmd::Outcome, String> {
        use lr_cli::commands::reload_cmd::Outcome;
        self.reloads.lock().unwrap().push(role.clone());
        if let Some(e) = &self.reload_error {
            return Err(e.clone());
        }
        if let Some(why) = &self.refuse {
            return Ok(Outcome::Refused(why.clone()));
        }
        Ok(match self.running {
            true => Outcome::Reloaded {
                restart_required: self.restart_required.clone(),
            },
            false => Outcome::NotRunning,
        })
    }

    fn restart_command(
        &self,
        _layout: &Layout,
        role: &lr_cli::commands::down_cmd::Target,
    ) -> String {
        format!("restart-command-of-{}", role_name(role))
    }

    async fn restart(
        &self,
        _layout: &Layout,
        role: &lr_cli::commands::down_cmd::Target,
        _err: &mut dyn std::io::Write,
    ) -> lr_cli::config_edit::RestartOutcome {
        self.restarts.lock().unwrap().push(role.clone());
        lr_cli::config_edit::RestartOutcome::Restarted
    }

    fn broker_is_service(&self, _layout: &Layout) -> bool {
        self.broker_service
    }
}

/// An elevator that records each call and gives `answer`; nothing is started.
pub struct FakeElevator {
    answer: Result<i32, String>,
    calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
}

impl FakeElevator {
    pub fn new(answer: Result<i32, String>) -> FakeElevator {
        FakeElevator {
            answer,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<(PathBuf, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl lr_cli::config_edit::Elevator for FakeElevator {
    fn run_elevated(&self, exe: &std::path::Path, args: &[String]) -> Result<i32, String> {
        self.calls
            .lock()
            .unwrap()
            .push((exe.to_path_buf(), args.to_vec()));
        self.answer.clone()
    }
}

/// User-process roles for a restart: `verdict` is `up`'s start check, `answers` whether the
/// started role ever answers; stops and starts are recorded.
pub struct FakeProcesses {
    pub verdict: Result<Option<String>, String>,
    pub answers: bool,
    pub stopped: Mutex<Vec<lr_cli::commands::down_cmd::Target>>,
    pub started: Mutex<Vec<Vec<String>>>,
    pub probes: AtomicUsize,
    pub service_restarts: Mutex<Vec<String>>,
}

impl FakeProcesses {
    pub fn new(verdict: Result<Option<String>, String>, answers: bool) -> FakeProcesses {
        FakeProcesses {
            verdict,
            answers,
            stopped: Mutex::new(Vec::new()),
            started: Mutex::new(Vec::new()),
            probes: AtomicUsize::new(0),
            service_restarts: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait(?Send)]
impl lr_cli::config_edit::RoleProcesses for FakeProcesses {
    fn start_verdict(
        &self,
        _layout: &Layout,
        _role: &lr_cli::commands::down_cmd::Target,
    ) -> Result<Option<String>, String> {
        self.verdict.clone()
    }

    async fn stop(
        &self,
        _layout: &Layout,
        role: &lr_cli::commands::down_cmd::Target,
    ) -> Result<i32, String> {
        self.stopped.lock().unwrap().push(role.clone());
        Ok(0)
    }

    fn start(&self, _layout: &Layout, argv: &[String]) -> Result<(), String> {
        self.started.lock().unwrap().push(argv.to_vec());
        Ok(())
    }

    async fn answers(&self, _layout: &Layout, _role: &lr_cli::commands::down_cmd::Target) -> bool {
        self.probes.fetch_add(1, Ordering::SeqCst);
        self.answers
    }

    async fn run_service_restart(&self, line: &str) -> Result<i32, String> {
        self.service_restarts.lock().unwrap().push(line.to_string());
        Ok(0)
    }
}

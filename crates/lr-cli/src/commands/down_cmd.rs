//! `down [names] [--drain | --cancel]` (spec 3.9, 11.1): runners through their local control
//! channel, then the hub through its CLI channel, then the broker through its admin channel.
//! Without names every role of this installation that runs stops; runners told to drain finish
//! their job before the broker goes, so the result still reaches it. Ctrl+C ends only that
//! wait: the draining runners and the broker keep running. With `--cancel` the wait is at
//! most 30 s, also before a broker run by the OS service manager, which answers that it stays.

use super::confirm::{proceed, Console, Stdio, Strength};
use super::slow::{Step, Ticker};
use super::stop_window::StopWindow;
use super::upgrade_pool::{channel_failure, unset, LinkAnswer};
use crate::ipc_client::IpcClient;
use crate::os_service::state::{ask_manager, restart_command, service_running, status_command};
use crate::os_service::{service_binary, service_installed, Os};
use crate::paths::Layout;
use crate::stop_events;
use async_trait::async_trait;
use lr_abstractions::Clock;
use lr_proto::{
    AdminReply, AdminRequest, CliReply, CliRequest, ControlReply, DownMode, DrainReason, JobSummary,
};
use lr_proto::{IpcChannel, RunnerControl, StopSource};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const POLL: Duration = Duration::from_millis(200);
const ROLE_GONE_WITHIN: Duration = Duration::from_secs(15);
const STOPPED_WITHIN: Duration = Duration::from_secs(3);
const CANCELLED_EXIT_WITHIN: Duration = Duration::from_secs(30);
/// How long `upgrade` waits for a step on OS services: the one that updates the broker service
/// and the one that starts the runner services again (the rights prompt and the service manager
/// together).
pub const SERVICES_WITHIN: Duration = Duration::from_secs(300);

/// How long `upgrade` waits, after [`SERVICES_WITHIN`], for the end of a command of another OS user
/// it told to stop.
pub const COPIES_STOPPED_WITHIN: Duration = Duration::from_secs(10);

/// How long `upgrade` waits, after [`SERVICES_WITHIN`], for an update of the broker service that
/// has begun: the roles do not start while the service is being replaced.
pub const SERVICE_UPDATE_WITHIN: Duration = Duration::from_secs(900);

/// The command line, after the program, of the elevated update of the broker service in
/// `window`.
pub fn update_service_args(layout: &Layout, window: &StopWindow) -> Vec<String> {
    let mut args = super::rights::layout_args(layout);
    args.extend(["broker".into(), "update-service".into()]);
    args.extend(window.args());
    args
}

/// Runs the update of the broker service, which asks for the rights and may wait for an answer
/// for as long as nobody gives one. `run` gets the [`StopWindow`] in which the update may begin.
/// After [`SERVICES_WITHIN`] the window is closed: an update that has not begun never will, and
/// one that has is waited for up to [`SERVICE_UPDATE_WITHIN`] more.
pub async fn update_service_within(
    clock: &dyn Clock,
    root: &Path,
    run: impl FnOnce(&StopWindow) -> Result<i32, String> + Send + 'static,
) -> Result<(), String> {
    let window = StopWindow::open(root, clock, SERVICES_WITHIN)?;
    let (tx, mut ended) = tokio::sync::oneshot::channel();
    let given = window.clone();
    std::thread::spawn(move || {
        let _ = tx.send(run(&given));
    });
    let mut done = tokio::select! {
        done = &mut ended => Some(done),
        _ = clock.sleep(SERVICES_WITHIN) => None,
    };
    if done.is_none() {
        if window.close() {
            window.remove();
            return Err(format!(
                "no answer within {} s from the rights prompt; a prompt answered now changes nothing",
                SERVICES_WITHIN.as_secs()
            ));
        }
        eprintln!(
            "the update of the broker service has begun and is not finished: the roles start after it (waiting up to {} s more)",
            SERVICE_UPDATE_WITHIN.as_secs()
        );
        done = tokio::select! {
            done = &mut ended => Some(done),
            _ = clock.sleep(SERVICE_UPDATE_WITHIN) => None,
        };
    }
    let Some(done) = done else {
        return Err(format!(
            "its update began and did not finish within {} s: the roles start while it may still run; check `localrunner doctor`",
            (SERVICES_WITHIN + SERVICE_UPDATE_WITHIN).as_secs()
        ));
    };
    window.remove();
    match done {
        Ok(Ok(0)) => Ok(()),
        Ok(Ok(code)) => Err(format!("`broker update-service` ended with code {code}")),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("`broker update-service` ended without a result".into()),
    }
}

/// The elevated step of `upgrade` that updates the broker OS service.
pub const UPDATE_SERVICE: super::rights::Need<'static> = super::rights::Need {
    what: "broker update-service",
    why: "replace the broker service's copy of the binary and restart the service",
};

/// The elevated step of `upgrade` that starts the runner OS services again.
pub const RESTART_SERVICES: super::rights::Need<'static> = super::rights::Need {
    what: "runner restart-service",
    why: "start the OS services of the runners again after the binary was replaced",
};

/// The elevated step of `restart` that starts the services of the runners it drained.
pub const RESTART_SERVICE_AGAIN: super::rights::Need<'static> = super::rights::Need {
    what: "runner restart-service",
    why: "start the runner service again",
};

/// Runs `work` on its own thread and waits at most `limit` for its result; `None` when it did
/// not finish (the thread is left to end on its own, the process does not wait for it).
pub async fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    tokio::time::timeout(limit, rx).await.ok()?.ok()
}

/// As [`within`]; work that did not finish in `limit` is told to `stop` and has `grace` more to
/// end with its own result. The second value is whether it was stopped.
pub async fn within_or_stopped<T: Send + 'static>(
    limit: Duration,
    grace: Duration,
    work: impl FnOnce() -> T + Send + 'static,
    stop: impl FnOnce(),
) -> (Option<T>, bool) {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    if let Ok(done) = tokio::time::timeout(limit, &mut rx).await {
        return (done.ok(), false);
    }
    stop();
    let done = tokio::time::timeout(grace, rx).await;
    (done.ok().and_then(Result::ok), true)
}

/// Updates the binaries of other OS users on `machine`, whose commands `stop` ends, for at most
/// [`SERVICES_WITHIN`]; what is left after that is only named.
pub async fn finish_within<M>(
    machine: M,
    stop: impl FnOnce(),
    binaries: &super::upgrade_copies::Binaries,
    found: &super::upgrade_copies::Found,
    registrations: super::upgrade_hooks::Registrations,
) -> super::upgrade_copies::Finished
where
    M: super::upgrade_copies::Machine + Clone + 'static,
{
    use super::upgrade_copies::{finish, OsMachine};
    let (b, f, r) = (binaries.clone(), found.clone(), registrations.clone());
    let work = move || finish(&machine, &b, &f, r, true);
    let (done, stopped) =
        within_or_stopped(SERVICES_WITHIN, COPIES_STOPPED_WITHIN, work, stop).await;
    if stopped {
        eprintln!(
            "other localrunner binaries: not finished within {} s and stopped, the rest is left to you",
            SERVICES_WITHIN.as_secs()
        );
    }
    done.unwrap_or_else(|| {
        let mut left = finish(&OsMachine::default(), binaries, found, registrations, false);
        left.left = true;
        left.lines
            .insert(0, (crate::render::Level::Warn, STILL_RUNNING.into()));
        left
    })
}

const STILL_RUNNING: &str = "a command that reads or replaces a localrunner binary of another OS user did not stop: a replacement may still finish later, so check the version of each binary named below before you update it by hand";

/// What `down` stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A runner of this installation.
    Runner(String),
    /// The hub of this OS user.
    Hub,
    /// The broker of this installation.
    Broker,
}

/// The targets of `down names`, runners first; without names every runner of the
/// installation, the hub and the broker. The word `runner` stands for every runner.
pub fn down_targets(layout: &Layout, names: &[String]) -> Vec<Target> {
    let mut out: Vec<Target> = if names.is_empty() {
        let mut all: Vec<Target> = layout
            .runner_names()
            .into_iter()
            .map(Target::Runner)
            .collect();
        all.extend([Target::Hub, Target::Broker]);
        all
    } else {
        names
            .iter()
            .flat_map(|n| match n.as_str() {
                "hub" => vec![Target::Hub],
                "broker" => vec![Target::Broker],
                "runner" => layout
                    .runner_names()
                    .into_iter()
                    .map(Target::Runner)
                    .collect(),
                _ => vec![Target::Runner(n.clone())],
            })
            .collect()
    };
    out.sort_by_key(|t| match t {
        Target::Runner(_) => 0,
        Target::Hub => 1,
        Target::Broker => 2,
    });
    out.dedup();
    out
}

/// What a role that did not open its channel means for `down`: `Ok(false)` when it does not
/// run, the report of a role that runs on another major protocol version (it cannot be told
/// to stop from here) as an error.
pub fn not_reached(error: &str) -> Result<bool, String> {
    match crate::ipc_client::protocol_refusal(error) {
        true => Err(format!(
            "it is running and answers on the old protocol, so `down` cannot stop it: {error}"
        )),
        false => Ok(false),
    }
}

async fn answers(address: &str, channel: IpcChannel) -> bool {
    match IpcClient::connect(address, channel).await {
        Err(_) => false,
        Ok(c) => {
            c.close().await;
            true
        }
    }
}

async fn until_gone(address: &str, channel: IpcChannel, within: Duration) -> bool {
    let start = tokio::time::Instant::now();
    while answers(address, channel).await {
        if start.elapsed() >= within {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
    true
}

/// Polls `still_running` until it says no; `false` when `interrupt` came first.
pub async fn drained<F, Fut>(mut still_running: F, interrupt: impl Future<Output = ()>) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let all = async {
        while still_running().await {
            tokio::time::sleep(POLL).await;
        }
    };
    tokio::select! {
        _ = all => true,
        _ = interrupt => false,
    }
}

async fn runner(
    opened: Result<IpcClient, String>,
    mode: DownMode,
    reason: Option<DrainReason>,
    source: StopSource,
) -> Result<bool, String> {
    let c = match opened {
        Ok(c) => c,
        Err(e) => return not_reached(&e),
    };
    match c
        .call::<_, ControlReply>(&RunnerControl::Down {
            mode,
            reason,
            source: Some(source),
        })
        .await?
    {
        ControlReply::Ok => Ok(true),
        ControlReply::Failed { message } => Err(message),
        ControlReply::Link { .. }
        | ControlReply::Reloaded { .. }
        | ControlReply::Dropped { .. }
        | ControlReply::Cleaned { .. }
        | ControlReply::Variables { .. } => Err("unexpected answer to down".into()),
    }
}

async fn link_of(opened: Result<IpcClient, String>) -> LinkAnswer {
    let client = match opened {
        Ok(client) => client,
        Err(e) => return channel_failure(&e),
    };
    let reply = client.call::<_, ControlReply>(&RunnerControl::Status).await;
    client.close().await;
    match reply {
        Ok(ControlReply::Link {
            connected,
            version,
            secrets,
            ..
        }) => LinkAnswer::Link {
            connected,
            version,
            unset_secrets: unset(&secrets),
        },
        _ => LinkAnswer::Silent,
    }
}

async fn hub(layout: &Layout, principal: &str, source: StopSource) -> Result<bool, String> {
    let address = layout.hub_ipc(principal);
    let c = match IpcClient::connect(&address, IpcChannel::Cli).await {
        Ok(c) => c,
        Err(e) => return not_reached(&e),
    };
    let stop = CliRequest::Shutdown {
        source: Some(source),
    };
    match c.call::<_, CliReply>(&stop).await {
        Ok(CliReply::Stopping) | Err(_) => {}
        Ok(other) => return Err(format!("unexpected answer: {other:?}")),
    }
    c.close().await;
    match until_gone(&address, IpcChannel::Cli, ROLE_GONE_WITHIN).await {
        true => Ok(true),
        false => Err("still answers after it was told to stop".into()),
    }
}

/// Tells the broker of `layout` to stop and waits until neither its IPC nor its admin channel
/// answers. `None`
/// when no broker answers; otherwise the broker's warnings (a broker run as an OS service
/// keeps running and says so). A broker that stops before its answer leaves counts as
/// stopping.
pub async fn stop_broker(
    layout: &Layout,
    command: &str,
) -> Result<Option<Vec<String>>, String> {
    let address = layout.admin_ipc();
    let c = match IpcClient::connect_broker_admin(&address).await {
        Ok(c) => c,
        Err(e) => return not_reached(&e).map(|_| None),
    };
    let stop = AdminRequest::Shutdown {
        source: Some(stop_events::source(command)),
    };
    let warnings = match c.call::<_, AdminReply>(&stop).await {
        Ok(AdminReply::Ok { warnings }) => warnings,
        Ok(AdminReply::Failed { message }) => return Err(message),
        Ok(other) => return Err(format!("unexpected answer: {other:?}")),
        Err(_) => Vec::new(),
    };
    c.close().await;
    if warnings.is_empty() {
        let start = tokio::time::Instant::now();
        while super::up_cmd::broker_answers(layout).await {
            if start.elapsed() >= ROLE_GONE_WITHIN {
                return Err("still answers after it was told to stop".into());
            }
            tokio::time::sleep(POLL).await;
        }
    }
    Ok(Some(warnings))
}

/// How the wait for stopping runners ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// Every runner went.
    Gone,
    /// After `--cancel` a runner still answered 30 s later.
    TimedOut,
    /// The `--wait-timeout` of `upgrade` ran out first.
    WaitTimedOut,
    /// Ctrl+C came first.
    Interrupted,
}

/// Waits until `still_running` says no: with `cancel` at most 30 s, otherwise until
/// `interrupt` or, when `limit` is set, until it has passed.
pub async fn wait_for_runners<F, Fut>(
    still_running: F,
    cancel: bool,
    limit: Option<Duration>,
    interrupt: impl Future<Output = ()>,
) -> Waited
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let timed_out = AtomicBool::new(false);
    let wait_timed_out = AtomicBool::new(false);
    let stop = async {
        match (cancel, limit) {
            (true, _) => tokio::select! {
                _ = interrupt => {}
                _ = tokio::time::sleep(CANCELLED_EXIT_WITHIN) => {
                    timed_out.store(true, Ordering::Relaxed);
                }
            },
            (false, Some(limit)) => tokio::select! {
                _ = interrupt => {}
                _ = tokio::time::sleep(limit) => {
                    wait_timed_out.store(true, Ordering::Relaxed);
                }
            },
            (false, None) => interrupt.await,
        }
    };
    match drained(still_running, stop).await {
        true => Waited::Gone,
        false if timed_out.load(Ordering::Relaxed) => Waited::TimedOut,
        false if wait_timed_out.load(Ordering::Relaxed) => Waited::WaitTimedOut,
        false => Waited::Interrupted,
    }
}

async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn still_running(name: &str, has_job: Option<bool>) -> String {
    match has_job {
        Some(false) => format!(
            "{name}: still running with no job: it is delivering its outbox or stopping its services; it leaves on its own within {} s of the stop, or once its services have stopped (what it could not deliver is sent on its next start)",
            lr_runner::STOP_BOUND.as_secs()
        ),
        _ => format!(
            "{name}: still draining its job, it stops when the job ends (`localrunner status` shows the job)"
        ),
    }
}

/// Waits up to [`STOPPED_WITHIN`] for the runners `names` to stop answering and reports each:
/// `stopped`, or `still running` (it is stopping: it finishes or cancels its job first, so
/// this is not an error). A runner known to run no job is told apart: it is delivering its
/// outbox or stopping its services and leaves on its own.
async fn report_stopped(roles: &dyn Roles, names: &[String]) {
    let _step = roles.step(Ticker::new(format!(
        "waiting for {} to exit",
        names.join(", ")
    )));
    let start = tokio::time::Instant::now();
    let mut left: Vec<&String> = names.iter().collect();
    loop {
        let mut still = Vec::new();
        for n in left {
            if roles.runner_answers(n).await {
                still.push(n);
            } else {
                roles.say(&format!("{n}: stopped"));
            }
        }
        left = still;
        if left.is_empty() {
            return;
        }
        if start.elapsed() >= STOPPED_WITHIN {
            for n in left {
                let has_job = roles.runner_has_job(n).await;
                roles.say(&still_running(n, has_job));
            }
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// What runners are told: `--cancel` cancels the current job, otherwise (`--drain` or no
/// flag) they finish it.
pub fn down_mode(cancel: bool) -> DownMode {
    if cancel {
        DownMode::Cancel
    } else {
        DownMode::Drain
    }
}

/// How the awaited job `s` ended or where it stands: the state, the reason and the exit code
/// when there are any, the profile (without one the client label) and the command that shows
/// its log.
pub fn outcome_text(s: &JobSummary) -> String {
    let mut out = super::history_cmd::shown_state(s);
    let reason = super::history_cmd::reason_text(s);
    if reason != "-" {
        out.push_str(&format!(", {reason}"));
    }
    if let Some(code) = s.exit_code {
        out.push_str(&format!(", exit code {code}"));
    }
    match s.profile.as_deref().filter(|p| !p.is_empty()) {
        Some(profile) => out.push_str(&format!(" (profile {profile})")),
        None if !s.client_label.is_empty() => {
            out.push_str(&format!(" (client {})", s.client_label))
        }
        None => {}
    }
    format!("{out}; log: localrunner log {}", s.job)
}

/// How `down` reaches the roles of an installation.
#[async_trait]
pub trait Roles: Send + Sync {
    /// Tells runner `name` to stop in `mode` (a drain for `reason`); `false` when it does not
    /// run.
    async fn stop_runner(
        &self,
        name: &str,
        mode: DownMode,
        reason: Option<DrainReason>,
    ) -> Result<bool, String>;
    /// The running jobs as lines, or `None` when they are not known.
    async fn running_jobs(&self) -> Option<Vec<String>> {
        None
    }
    /// How many orders the hub holds (running and waiting), or `None` when that is not known.
    async fn hub_orders(&self) -> Option<usize> {
        self.running_jobs().await.map(|l| l.len())
    }
    /// The running jobs with their runners and run times, or `None` when they are not known.
    async fn running_job_list(&self) -> Option<Vec<super::upgrade_jobs::RunningJob>> {
        None
    }
    /// A line per broker whose jobs could not be read just now, with the reason.
    async fn unreadable_brokers(&self) -> Vec<String> {
        Vec::new()
    }
    /// The runners of `names` that surely run no job, read just now, see
    /// [`super::upgrade_jobs::Activity::idle`].
    async fn idle_runners(&self, _names: &[String]) -> Vec<String> {
        Vec::new()
    }
    /// The runners that joined the broker of this machine and are not allowed to work from
    /// another one, see [`super::upgrade_pool::joined_runners`].
    async fn joined_runners(&self) -> Vec<String> {
        Vec::new()
    }
    /// How job `job` ended or where it stands, as [`outcome_text`] words it; `None` when the
    /// brokers do not say.
    async fn job_outcome(&self, _job: &str) -> Option<String> {
        None
    }
    /// Whether runner `name` runs a job, from [`Roles::running_jobs`]; `None` when not known.
    async fn runner_has_job(&self, name: &str) -> Option<bool> {
        let on = format!(" on {name} (");
        let local = format!(" on local:{name} (");
        self.running_jobs()
            .await
            .map(|lines| lines.iter().any(|l| l.contains(&on) || l.contains(&local)))
    }
    /// Prints a line of the report of `down`.
    fn say(&self, line: &str) {
        println!("{line}");
    }
    /// Names what is done now until the result is dropped, with the lines of `ticker`.
    fn step(&self, ticker: Ticker) -> Step {
        super::slow::open(ticker)
    }
    /// Whether a line can be rewritten in place, so a wait is shown live.
    fn is_live(&self) -> bool {
        false
    }
    /// Shows `line` in place of the previous live line.
    fn live(&self, _line: &str) {}
    /// Removes the live line before other output.
    fn live_end(&self) {}
    /// Whether runner `name` still answers on its control channel.
    async fn runner_answers(&self, name: &str) -> bool;
    /// Asks runner `name` for its status over its control channel: `Ok` only when it answered
    /// with one, otherwise why it could not be asked.
    async fn runner_channel(&self, _name: &str) -> Result<(), String> {
        Err("its control channel cannot be opened here".into())
    }
    /// Stops the hub; `false` when it does not run.
    async fn stop_hub(&self) -> Result<bool, String>;
    /// Asks the dashboard of this user to stop; `false` when none runs.
    async fn stop_dashboard(&self) -> bool {
        false
    }
    /// Whether the dashboard of this user runs now.
    async fn dashboard_running(&self) -> bool {
        false
    }
    /// Starts the dashboard of this user in the background from binary `exe`; the link it
    /// prints, or why it did not start.
    async fn start_dashboard(&self, _exe: &Path) -> Result<String, String> {
        Err("this installation cannot start a dashboard".into())
    }
    /// Stops the broker as [`stop_broker`] does.
    async fn stop_broker(&self) -> Result<Option<Vec<String>>, String>;
    /// Whether the broker runs under the OS service manager.
    fn broker_is_service(&self) -> bool;
    /// The definition of the installed broker service, when it can be read.
    fn broker_service_definition(&self) -> Option<String>;
    /// The text of configuration file `name` of the installed broker service.
    fn broker_service_file(&self, name: &str) -> std::io::Result<String> {
        std::fs::read_to_string(crate::paths::service_root().join(name))
    }
    /// Prints an error line of the report of `down`.
    fn say_err(&self, line: &str) {
        eprintln!("{line}");
    }
    /// What is known of the broker service when its admin channel could not be reached.
    async fn broker_service_state(&self) -> ServiceState {
        ServiceState::NotInstalled
    }
    /// Every runner the brokers list now, this installation's included; empty when that is not
    /// known (the hub may still be starting).
    async fn pool_after_restart(&self) -> Vec<super::upgrade_pool::PoolRunner> {
        Vec::new()
    }
    /// The unmanaged runners registered in the broker of this machine; `hub`: the hub runs and
    /// can be asked.
    async fn unmanaged_runners(&self, _hub: bool) -> super::upgrade_hooks::Registrations {
        super::upgrade_hooks::Registrations::Known(Vec::new())
    }
    /// Sets up the helper that freezes the unmanaged runners `found`, for the binary `installed`;
    /// the lines for the report.
    fn freeze_helper(
        &self,
        _installed: &Path,
        _found: &super::upgrade_hooks::Registrations,
    ) -> Vec<(crate::render::Level, String)> {
        Vec::new()
    }
    /// Raises the open-file limit of the autostart entries of this installation without restarting
    /// anything, see [`crate::os_service::autostart::raise_entries`]; the lines for the report.
    fn raise_autostart_entries(&self) -> Vec<(crate::render::Level, String)> {
        Vec::new()
    }
    /// The localrunner binaries of other installations that the job hooks of this machine call,
    /// looked up without any rights; `hub`: the hub runs and can be asked.
    async fn other_copies(
        &self,
        _binaries: &super::upgrade_copies::Binaries,
        _hub: bool,
    ) -> super::upgrade_copies::Found {
        super::upgrade_copies::Found::nothing()
    }
    /// Updates what [`Roles::other_copies`] found, with the rights the user agreed to in
    /// [`Roles::agree_rights`] (`rights`), and names what is left; `registrations` are those
    /// known now.
    async fn finish_copies(
        &self,
        _binaries: &super::upgrade_copies::Binaries,
        _found: &super::upgrade_copies::Found,
        registrations: super::upgrade_hooks::Registrations,
        _rights: bool,
    ) -> super::upgrade_copies::Finished {
        super::upgrade_copies::Finished::untouched(registrations)
    }

    /// Starts the process that will run `steps` with administrator rights, from the binary `exe`,
    /// after the one prompt of the OS; see [`super::rights_helper::start`]. `None`: each step gets
    /// its rights itself.
    async fn start_helper(
        &self,
        _exe: &Path,
        _steps: &super::rights_helper::Steps,
    ) -> Result<Option<super::rights_helper::Helper>, String> {
        Ok(None)
    }
    /// The environment variable `name` of the shell this command runs in.
    fn env(&self, name: &str) -> Option<String>;
    /// What the control channel of runner `name` says of its link to the broker.
    async fn runner_link(&self, _name: &str) -> LinkAnswer {
        LinkAnswer::Silent
    }
    /// The OS service of runner `name` when one is installed: whether it runs (`None`: the
    /// service manager did not say); `None` without a service.
    async fn runner_service(&self, _name: &str) -> Option<Option<bool>> {
        None
    }
    /// Why it could not be told whether runner `name` is an OS service, when the service manager
    /// failed to answer that.
    async fn runner_service_doubt(&self, _name: &str) -> Option<String> {
        None
    }
    /// The pid the service manager reports for the process of the OS service of runner `name`;
    /// `None` when it reports none or the service manager does not restart a service that left.
    async fn runner_service_pid(&self, _name: &str) -> Option<u32> {
        None
    }
    /// Whether the systemd unit of runner `name` starts it again after it left on its own
    /// (`Restart=always`).
    async fn runner_restarts_always(&self, _name: &str) -> bool {
        false
    }
    /// The broker service of this machine, whichever installation it belongs to: `None` when
    /// there is none, otherwise the version of its binary when that can be read.
    fn machine_broker_service(&self) -> Option<Option<String>> {
        None
    }
    /// Starts the OS services of runners `names` again with the rights the user agreed to in
    /// [`Roles::agree_rights`]; the names that were started. The default starts none.
    async fn start_runner_services(&self, _names: &[String], _exe: &Path) -> Vec<String> {
        Vec::new()
    }
    /// [`Roles::start_runner_services`] as `restart` asks for it.
    async fn start_runner_services_again(&self, names: &[String], exe: &Path) -> Vec<String> {
        self.start_runner_services(names, exe).await
    }
    /// Whether runner `name`, started again, is connected to its broker within `within`.
    async fn runner_reported(&self, name: &str, within: Duration) -> bool {
        let until = tokio::time::Instant::now() + within;
        loop {
            let asked = tokio::time::timeout_at(until, async {
                matches!(
                    self.runner_link(name).await,
                    LinkAnswer::Link {
                        connected: true,
                        ..
                    }
                ) || self
                    .pool_after_restart()
                    .await
                    .iter()
                    .any(|r| r.online && super::upgrade_pool::is_own(r, name))
            })
            .await;
            if asked == Ok(true) {
                return true;
            }
            if tokio::time::Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(POLL).await;
        }
    }
    /// The program the OS service of runner `name` starts; `None` when it cannot be read.
    async fn runner_service_program(&self, _name: &str) -> Option<PathBuf> {
        None
    }
    /// Whether `path`, a binary `upgrade` would copy, is there.
    fn binary_source_exists(&self, path: &Path) -> bool {
        path.is_file()
    }
    /// Whether the broker OS service is on another version than this binary.
    fn broker_service_is_old(&self) -> bool {
        false
    }
    /// Whether the broker OS service on this version still needs `broker update-service`.
    fn broker_service_needs_repair(&self) -> bool {
        false
    }
    /// Whether the OS service of runner `name` gives its jobs a lower open-file limit than
    /// `runner restart-service` sets.
    fn runner_service_needs_limit(&self, _name: &str) -> bool {
        false
    }
    /// Asks once, before anything stops, whether `upgrade` may run all of `steps` with
    /// administrator rights.
    fn agree_rights(
        &self,
        _steps: &[super::rights::Need<'_>],
        _yes: bool,
        _console: &mut Console<'_>,
    ) -> bool {
        false
    }
    /// Replaces the binary of the broker OS service with this one and restarts the service,
    /// asking the OS for administrator rights; why the service was not updated as an error.
    async fn update_broker_service(&self, _exe: &Path) -> Result<(), String> {
        Ok(())
    }
    /// The roles of `layout` that answer now.
    async fn answering_roles(&self, layout: &Layout) -> super::up_cmd::RunningRoles {
        super::up_cmd::running_roles(layout).await
    }
}

/// The broker service as seen without administrator rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// It runs: it answers on the normal IPC or the service manager says so.
    Answers,
    /// It is installed and does not run.
    InstalledNotAnswering,
    /// It is installed and neither its IPC nor the service manager told whether it runs.
    InstalledStateUnknown,
    /// No service is installed.
    NotInstalled,
}

/// A runner that runs as an OS service and was asked to stop, with the pid its process had before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRunner {
    /// The runner.
    pub name: String,
    /// The pid of its process before the stop, when the service manager reports one.
    pub pid: Option<u32>,
}

/// The runners of `names` that run as OS services and answer on their control channel now, so
/// `down` can drain them.
pub async fn reached_services(
    layout: &Layout,
    names: Vec<String>,
    roles: &dyn Roles,
) -> Vec<ServiceRunner> {
    let mut out = Vec::new();
    for target in down_targets(layout, &normalized(names)) {
        let Target::Runner(name) = target else {
            continue;
        };
        if let Some(service) = service_runner(roles, &name).await {
            if roles.runner_channel(&name).await.is_ok() {
                out.push(service);
            }
        }
    }
    out
}

async fn service_runner(roles: &dyn Roles, name: &str) -> Option<ServiceRunner> {
    roles.runner_service(name).await?;
    Some(ServiceRunner {
        name: name.to_string(),
        pid: roles.runner_service_pid(name).await,
    })
}

async fn started_again(roles: &dyn Roles, service: &ServiceRunner) -> bool {
    let Some(before) = service.pid else {
        return false;
    };
    roles
        .runner_service_pid(&service.name)
        .await
        .is_some_and(|pid| pid != before)
}

/// The roles as `down` of the command line reaches them.
pub fn down_roles(layout: &Layout, principal: String) -> IpcRoles<'_> {
    IpcRoles {
        layout,
        principal,
        no_elevate: false,
        elevated_child: false,
        services: true,
        command: "down",
    }
}

/// The state of the broker service from what could be learned without administrator rights:
/// whether its normal IPC answered, what the service manager said (`None`: it could not be
/// asked) and whether the service is installed.
pub fn service_state(ipc_answers: bool, manager: Option<bool>, installed: bool) -> ServiceState {
    match (ipc_answers, manager, installed) {
        (true, _, _) | (_, Some(true), _) => ServiceState::Answers,
        (_, _, false) => ServiceState::NotInstalled,
        (_, Some(false), true) => ServiceState::InstalledNotAnswering,
        (_, None, true) => ServiceState::InstalledStateUnknown,
    }
}

/// What `down broker` says of a broker it could not reach on the admin channel; `None` when
/// nothing is installed and the plain "not running" applies.
pub fn unreachable_broker(state: ServiceState, os: Os) -> Option<String> {
    match state {
        ServiceState::Answers => Some(format!(
            "broker: running as an OS service; its admin channel is open only to an administrator, so down cannot stop it from here. Restart it from an elevated shell: {}",
            restart_command(os)
        )),
        ServiceState::InstalledNotAnswering => Some(
            "broker: installed as an OS service and not running; `down` has nothing to stop"
                .into(),
        ),
        ServiceState::InstalledStateUnknown => Some(format!(
            "broker: installed as an OS service; down cannot tell whether it runs (the service manager did not answer an unprivileged query) and its admin channel is open only to an administrator. Check it from an elevated shell: {}",
            status_command(os)
        )),
        ServiceState::NotInstalled => None,
    }
}

/// The roles of `layout` of OS principal `principal`, over their local channels.
pub struct IpcRoles<'a> {
    /// The installation.
    pub layout: &'a Layout,
    /// The OS principal the runner and hub channels are named after.
    pub principal: String,
    /// `--no-elevate`: never ask for administrator rights.
    pub no_elevate: bool,
    /// This process is the elevated re-run of a command.
    pub elevated_child: bool,
    /// Whether a runner that runs as an OS service under another account is asked and told to
    /// stop too, over the channel of that account; only `upgrade`, which starts it again, does.
    pub services: bool,
    /// The command the stopped roles name in their logs.
    pub command: &'static str,
}

impl IpcRoles<'_> {
    async fn start_services_for(
        &self,
        need: &'static super::rights::Need<'static>,
        names: &[String],
        exe: &Path,
    ) -> Vec<String> {
        let session = super::rights::session(false, self.no_elevate, self.elevated_child);
        let mut args = super::rights::layout_args(self.layout);
        args.extend(["runner".into(), "restart-service".into()]);
        args.extend(names.iter().cloned());
        let names = names.to_vec();
        let by_hand = crate::config_edit::elevated_command_line_as(Os::current(), exe, &args, None);
        let exe = exe.to_path_buf();
        let restarted = names.clone();
        let done = within(SERVICES_WITHIN, move || {
            super::rights::run_with_rights_from(&exe, need, &session, &args, true, || {
                Ok(super::service_cmd::restart_runner_services_on(
                    &crate::os_service::OsSystem,
                    Os::current(),
                    &names,
                    &|line| println!("{line}"),
                ))
            })
        })
        .await;
        match done {
            Some(Ok(0)) => restarted,
            Some(_) => Vec::new(),
            None => {
                eprintln!(
                    "runner services: no answer within {} s from the rights prompt or the service manager; the services of the runners are not started: run as an administrator: {by_hand}",
                    SERVICES_WITHIN.as_secs()
                );
                Vec::new()
            }
        }
    }

    async fn open_runner(&self, name: &str) -> Result<IpcClient, String> {
        let account = async {
            match self.services {
                true => crate::runner_channel::service_account(name).await,
                false => None,
            }
        };
        crate::runner_channel::connect(self.layout, &self.principal, account, name).await
    }
}

#[async_trait]
impl Roles for IpcRoles<'_> {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn is_live(&self) -> bool {
        super::slow::is_live()
    }

    fn live(&self, line: &str) {
        super::slow::show(line);
    }

    fn live_end(&self) {
        super::slow::clear();
    }

    async fn stop_runner(
        &self,
        name: &str,
        mode: DownMode,
        reason: Option<DrainReason>,
    ) -> Result<bool, String> {
        crate::runner_config::check_runner_name(name)?;
        let source = stop_events::source(self.command);
        runner(self.open_runner(name).await, mode, reason, source).await
    }

    async fn running_jobs(&self) -> Option<Vec<String>> {
        let seen = super::upgrade_jobs::activity(self.layout).await;
        seen.note.is_none().then_some(seen.running)
    }

    async fn running_job_list(&self) -> Option<Vec<super::upgrade_jobs::RunningJob>> {
        let seen = super::upgrade_jobs::activity(self.layout).await;
        seen.listing.then_some(seen.running_jobs)
    }

    async fn unreadable_brokers(&self) -> Vec<String> {
        super::upgrade_jobs::activity(self.layout).await.unreadable
    }

    async fn idle_runners(&self, names: &[String]) -> Vec<String> {
        super::upgrade_jobs::activity(self.layout).await.idle(names)
    }

    async fn hub_orders(&self) -> Option<usize> {
        let seen = super::upgrade_jobs::activity(self.layout).await;
        seen.note
            .is_none()
            .then_some(seen.running.len() + seen.queued.len())
    }

    async fn job_outcome(&self, job: &str) -> Option<String> {
        let client = super::jobs::hub(self.layout).await.ok()?;
        let found =
            super::view::find_job(&client, &lr_core::JobId(job.to_string()), None, None).await;
        client.close().await;
        Some(outcome_text(&found.ok()?.2?.summary))
    }

    async fn runner_answers(&self, name: &str) -> bool {
        match self.open_runner(name).await {
            Ok(c) => {
                c.close().await;
                true
            }
            Err(_) => false,
        }
    }

    async fn runner_channel(&self, name: &str) -> Result<(), String> {
        crate::runner_channel::asked(self.open_runner(name).await).await
    }

    async fn stop_hub(&self) -> Result<bool, String> {
        let source = stop_events::source(self.command);
        hub(self.layout, &self.principal, source).await
    }

    async fn stop_dashboard(&self) -> bool {
        crate::dashboard_channel::stop_running(self.layout).await
    }

    async fn dashboard_running(&self) -> bool {
        match crate::dashboard_channel::find_running(self.layout).await {
            Some(client) => {
                client.close().await;
                true
            }
            None => false,
        }
    }

    async fn start_dashboard(&self, exe: &Path) -> Result<String, String> {
        crate::dashboard::background_link_from(self.layout, exe).await
    }

    async fn runner_link(&self, name: &str) -> LinkAnswer {
        link_of(self.open_runner(name).await).await
    }

    async fn stop_broker(&self) -> Result<Option<Vec<String>>, String> {
        stop_broker(self.layout, self.command).await
    }

    fn broker_is_service(&self) -> bool {
        self.layout.broker_is_service()
    }

    fn broker_service_definition(&self) -> Option<String> {
        crate::os_service::broker_service_definition(crate::os_service::Os::current())
    }

    async fn joined_runners(&self) -> Vec<String> {
        let Ok(mut link) = crate::broker_local::open(self.layout).await else {
            return Vec::new();
        };
        let read = link.read(lr_proto::ReadRequest::Runners).await;
        link.close().await;
        let Ok(lr_proto::ReadReply::Runners { runners, .. }) = read else {
            return Vec::new();
        };
        let policy =
            std::fs::read_to_string(self.layout.config_file("policy.toml")).unwrap_or_default();
        super::upgrade_pool::joined_runners(&runners, &policy, &self.layout.runner_names())
    }

    async fn pool_after_restart(&self) -> Vec<super::upgrade_pool::PoolRunner> {
        super::upgrade_pool::all_runners(self.layout).await
    }

    async fn unmanaged_runners(&self, hub: bool) -> super::upgrade_hooks::Registrations {
        super::upgrade_hooks::registrations(self.layout, hub).await
    }

    fn freeze_helper(
        &self,
        installed: &Path,
        found: &super::upgrade_hooks::Registrations,
    ) -> Vec<(crate::render::Level, String)> {
        use crate::actions_runner::helper_control::{after_upgrade, OsHelper};
        after_upgrade(&OsHelper, self.layout, installed, found)
    }

    fn raise_autostart_entries(&self) -> Vec<(crate::render::Level, String)> {
        use crate::init::NodeRole;
        let entries: Vec<_> = [NodeRole::Hub, NodeRole::Runner]
            .into_iter()
            .flat_map(|role| super::service_cmd::entries(self.layout, role))
            .filter_map(|entry| super::service_cmd::autostart_inputs(self.layout, entry).ok())
            .collect();
        crate::os_service::autostart::raise_entries(&crate::os_service::OsSystem, &entries)
    }

    async fn other_copies(
        &self,
        binaries: &super::upgrade_copies::Binaries,
        hub: bool,
    ) -> super::upgrade_copies::Found {
        super::upgrade_copies::look(
            &super::upgrade_copies::OsMachine::default(),
            Os::current(),
            binaries,
            super::upgrade_hooks::registrations(self.layout, hub).await,
            self.layout.broker_is_service(),
        )
    }

    async fn finish_copies(
        &self,
        binaries: &super::upgrade_copies::Binaries,
        found: &super::upgrade_copies::Found,
        registrations: super::upgrade_hooks::Registrations,
        rights: bool,
    ) -> super::upgrade_copies::Finished {
        use super::upgrade_copies::{finish, OsMachine};
        let machine = OsMachine::default();
        if !rights {
            return finish(&machine, binaries, found, registrations, false);
        }
        let stop = machine.clone();
        finish_within(machine, move || stop.stop(), binaries, found, registrations).await
    }

    async fn start_helper(
        &self,
        exe: &Path,
        steps: &super::rights_helper::Steps,
    ) -> Result<Option<super::rights_helper::Helper>, String> {
        let session = super::rights::session(false, self.no_elevate, self.elevated_child);
        if !super::rights::asks_the_os(&session) {
            return Ok(None);
        }
        super::rights_helper::start(
            std::sync::Arc::new(crate::config_edit::OsElevator),
            std::sync::Arc::new(lr_exec::SystemClock),
            &self.layout.root,
            exe,
            steps,
        )
        .await
    }

    async fn runner_service(&self, name: &str) -> Option<Option<bool>> {
        let os = Os::current();
        let name = name.to_string();
        let settled = self.services;
        ask_manager(Some(None), move || {
            use crate::os_service::runner_service::{registered, running, settled_state};
            match (registered(os, &name), settled) {
                (Ok(true), true) => Some(settled_state(os, &name)),
                (Ok(true), false) => Some(running(os, &name)),
                (Err(_), true) => Some(None),
                _ => None,
            }
        })
        .await
    }

    async fn runner_service_program(&self, name: &str) -> Option<PathBuf> {
        let name = name.to_string();
        ask_manager(None, move || {
            use crate::os_service::runner_service::{
                defined_program, definition_path, service_config,
            };
            let os = Os::current();
            let definition = match os {
                Os::Windows => service_config(os, &name)??.command,
                _ => std::fs::read_to_string(definition_path(os, &name)?).ok()?,
            };
            defined_program(os, &definition)
        })
        .await
    }

    async fn runner_service_doubt(&self, name: &str) -> Option<String> {
        let name = name.to_string();
        ask_manager(
            Some("the service manager did not answer".into()),
            move || crate::os_service::runner_service::registered(Os::current(), &name).err(),
        )
        .await
    }

    async fn runner_service_pid(&self, name: &str) -> Option<u32> {
        use crate::os_service::launch::{LaunchMode, ServiceProbe, SystemProbe};
        if Os::current() != Os::Linux {
            return None;
        }
        let service = crate::os_service::runner_service::service_name(Os::Linux, name);
        let unit = LaunchMode::SystemUnit(format!("{service}.service"));
        ask_manager(None, move || SystemProbe.main_pid(&unit)).await
    }

    async fn runner_restarts_always(&self, name: &str) -> bool {
        if Os::current() != Os::Linux {
            return false;
        }
        let service = crate::os_service::runner_service::service_name(Os::Linux, name);
        ask_manager(false, move || {
            crate::os_service::state::restarts_always(&format!("{service}.service"))
        })
        .await
    }

    async fn start_runner_services(&self, names: &[String], exe: &Path) -> Vec<String> {
        self.start_services_for(&RESTART_SERVICES, names, exe).await
    }

    async fn start_runner_services_again(&self, names: &[String], exe: &Path) -> Vec<String> {
        self.start_services_for(&RESTART_SERVICE_AGAIN, names, exe)
            .await
    }

    fn broker_service_is_old(&self) -> bool {
        let os = Os::current();
        let asking = super::slow::step("reading the version of the broker service");
        let current = super::service_cmd::service_version(&service_binary(os))
            .is_some_and(|v| v == env!("CARGO_PKG_VERSION"));
        drop(asking);
        !current
    }

    fn machine_broker_service(&self) -> Option<Option<String>> {
        let os = Os::current();
        service_installed(os).then(|| {
            let _asking = super::slow::step("reading the version of the broker service");
            super::service_cmd::service_version(&service_binary(os))
        })
    }

    fn broker_service_needs_repair(&self) -> bool {
        let os = Os::current();
        if os == Os::Windows {
            return false;
        }
        let low = crate::os_service::broker_service_definition(os)
            .is_some_and(|d| crate::os_service::plans::with_open_files(os, &d).is_some());
        low || crate::os_service::trust::service_binary_problem(&service_binary(os), 2).is_some()
            || (os == Os::MacOs
                && crate::os_service::state::launchd_loaded(crate::os_service::service_name(os))
                    == Some(false))
    }

    fn runner_service_needs_limit(&self, name: &str) -> bool {
        let os = Os::current();
        crate::os_service::runner_service::definition_path(os, name)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .is_some_and(|d| crate::os_service::plans::with_open_files(os, &d).is_some())
    }

    fn agree_rights(
        &self,
        steps: &[super::rights::Need<'_>],
        yes: bool,
        console: &mut Console<'_>,
    ) -> bool {
        let session = super::rights::session(false, self.no_elevate, self.elevated_child);
        super::rights::agree(steps, &session, Os::current(), yes, console)
    }

    async fn update_broker_service(&self, exe: &Path) -> Result<(), String> {
        let exe = exe.to_path_buf();
        let session = super::rights::session(false, self.no_elevate, self.elevated_child);
        let layout = self.layout.clone();
        update_service_within(&lr_exec::SystemClock, &self.layout.root, move |window| {
            let args = update_service_args(&layout, window);
            super::rights::run_with_rights_from(
                &exe,
                &UPDATE_SERVICE,
                &session,
                &args,
                true,
                || super::service_cmd::update_service(false, Some(window)),
            )
        })
        .await
    }

    async fn broker_service_state(&self) -> ServiceState {
        if !self.layout.broker_is_service() {
            return ServiceState::NotInstalled;
        }
        let os = Os::current();
        let ipc = super::admin_cmd::service_running(self.layout).await;
        let (running, installed) = ask_manager((None, true), move || {
            (service_running(os), service_installed(os))
        })
        .await;
        service_state(ipc, running, installed)
    }
}

/// `down [names] [--drain | --cancel]`; the exit code is 1 when a named role does not run, a
/// role refused to stop or the wait for draining runners was interrupted.
pub async fn down(layout: &Layout, names: Vec<String>, cancel: bool) -> Result<i32, String> {
    down_as(layout, names, cancel, "down").await
}

/// [`down`] for `command`, which the stopped roles name in their logs.
pub async fn down_as(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    command: &'static str,
) -> Result<i32, String> {
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let roles = IpcRoles {
        layout,
        principal,
        no_elevate: false,
        elevated_child: false,
        services: false,
        command,
    };
    down_with(layout, names, cancel, &roles, ctrl_c()).await
}

/// `down` as the command line runs it: `--cancel` asks first (see [`down_asked`]).
pub async fn down_cli(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    yes: bool,
    wait: Option<Option<Duration>>,
) -> Result<i32, String> {
    down_cli_reaching(layout, names, cancel, yes, wait, true).await
}

pub(crate) async fn down_cli_reaching(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    yes: bool,
    wait: Option<Option<Duration>>,
    services: bool,
) -> Result<i32, String> {
    let names = normalized(names);
    let wait = wait.map(exit_limit);
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let roles = IpcRoles {
        services,
        ..down_roles(layout, principal)
    };
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    if !cancel_confirmed(cancel, yes, &mut console)? {
        return Ok(1);
    }
    let hub_named = names.is_empty() || normalized(names.clone()).iter().any(|n| n == "hub");
    if let (Some(within), false, true) = (wait, cancel, hub_named) {
        match limited(within) {
            true => eprintln!(
                "waiting for the hub to finish its orders (up to {} s)",
                within.as_secs()
            ),
            false => eprintln!("waiting for the hub to finish its orders"),
        }
        let left = wait_for_hub_orders(&roles, within).await;
        if left > 0 {
            eprintln!(
                "{left} order(s) still on the hub after {} s; nothing was stopped (raise --wait-timeout or use --cancel)",
                within.as_secs()
            );
            return Ok(1);
        }
    }
    let reached = match wait.is_some() && services {
        true => reached_services(layout, names.clone(), &roles).await,
        false => Vec::new(),
    };
    let code = down_with(layout, names.clone(), cancel, &roles, ctrl_c()).await?;
    match wait {
        Some(within) => Ok(wait_for_exit(layout, names, &reached, code, within, &roles).await),
        None => Ok(code),
    }
}

/// [`down_with`] that, with `cancel`, first asks (`yes` answers it) because running jobs are
/// killed; a refusal or a "no" ends with code 1 before any role is told to stop. Without
/// `cancel` it never asks.
pub async fn down_asked(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    yes: bool,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
    console: &mut Console<'_>,
) -> Result<i32, String> {
    if !cancel_confirmed(cancel, yes, console)? {
        return Ok(1);
    }
    down_with(layout, names, cancel, roles, interrupt).await
}

/// Whether `down` may go on: always without `cancel`; with it the user (or `yes`) confirms
/// that the running jobs are killed.
fn cancel_confirmed(cancel: bool, yes: bool, console: &mut Console<'_>) -> Result<bool, String> {
    if !cancel {
        return Ok(true);
    }
    proceed(
        "down --cancel kills the running jobs",
        "cancel the running jobs and stop the roles? The jobs are lost.",
        Strength::Destructive,
        yes,
        console,
    )
}

/// `down` of the roles `roles` reaches; `interrupt` (Ctrl+C) ends the wait for the runners.
/// Before the broker stops, the runners told to stop are waited for: when they drain (so their
/// results still reach the broker) and after `--cancel` at most 30 s, also when the broker is
/// an OS service that stays (spec 10.5). A runner still answering ends `down` with code 1 and
/// leaves the broker running.
pub async fn down_with(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
) -> Result<i32, String> {
    down_for(layout, names, cancel, None, roles, interrupt).await
}

/// The names as `down` takes them: a runner printed as `local:<name>` by `runners` is `<name>`,
/// and `all` (as in `up all`) is every running role, the same as no name.
pub(crate) fn normalized(names: Vec<String>) -> Vec<String> {
    if names.iter().any(|n| n == "all") {
        return Vec::new();
    }
    names
        .into_iter()
        .map(|n| match n.strip_prefix("local:") {
            Some(rest) if !rest.is_empty() => rest.to_string(),
            _ => n,
        })
        .collect()
}

/// How long `down --wait` waits for the stopped runners to exit when `--wait-timeout` is not given.
pub const DEFAULT_EXIT_WAIT: Duration = Duration::from_secs(60);

/// How long `down --wait` waits: the `--wait-timeout` when one is given, otherwise without a
/// limit, because a runner drains for as long as its job runs.
pub fn exit_limit(wait_timeout: Option<Duration>) -> Duration {
    wait_timeout.unwrap_or(Duration::from_secs(u64::MAX / 4))
}

fn limited(within: Duration) -> bool {
    within < exit_limit(None)
}

/// `down hub --drain --wait`: polls until the hub holds no order, at most `within`; the number
/// of orders left (0 when none, or when they are not known).
pub async fn wait_for_hub_orders(roles: &dyn Roles, within: Duration) -> usize {
    let _step = roles.step(Ticker::new("waiting for the hub to finish its orders"));
    let start = tokio::time::Instant::now();
    loop {
        let left = roles.hub_orders().await.unwrap_or(0);
        if left == 0 || start.elapsed() >= within {
            return left;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Polls until none of the runners `names` answers on its control channel any more; the runners
/// that still answered when `within` had passed (empty when all have exited).
pub async fn runners_still_answering(
    roles: &dyn Roles,
    names: &[String],
    within: Duration,
) -> Vec<String> {
    exits(roles, names, &[], within).await.0
}

pub(crate) async fn exits(
    roles: &dyn Roles,
    names: &[String],
    services: &[ServiceRunner],
    within: Duration,
) -> (Vec<String>, Vec<String>) {
    if names.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let _step = roles.step(Ticker::new(format!(
        "waiting for {} to exit",
        names.join(", ")
    )));
    let start = tokio::time::Instant::now();
    let mut again = Vec::new();
    loop {
        let mut left = Vec::new();
        for n in names {
            if again.contains(n) {
                continue;
            }
            let service = services.iter().find(|s| &s.name == n);
            if let Some(service) = service {
                if started_again(roles, service).await {
                    again.push(n.clone());
                    continue;
                }
            }
            let mut there = roles.runner_answers(n).await;
            if !there && service.is_some() {
                there = matches!(roles.runner_service(n).await, Some(s) if s != Some(false));
            }
            if there {
                left.push(n.clone());
            }
        }
        if left.is_empty() || start.elapsed() >= within {
            return (left, again);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// `down --wait`: after [`down_asked`], waits up to `within` until the runners it stopped have
/// exited, those of `services` also until the service manager says so, and names the ones that
/// did not or were started again (exit code 1). The hub and the broker are already waited for
/// by `down` itself.
pub async fn wait_for_exit(
    layout: &Layout,
    names: Vec<String>,
    services: &[ServiceRunner],
    code: i32,
    within: Duration,
    roles: &dyn Roles,
) -> i32 {
    let runners: Vec<String> = down_targets(layout, &normalized(names))
        .into_iter()
        .filter_map(|t| match t {
            Target::Runner(n) => Some(n),
            _ => None,
        })
        .collect();
    let (left, again) = exits(roles, &runners, services, within).await;
    for name in &again {
        roles.say_err(&crate::os_service::runner_service::started_again_line(
            Os::current(),
            name,
        ));
    }
    let code = if again.is_empty() { code } else { 1 };
    if left.is_empty() {
        return code;
    }
    say_still_there(roles, &left, within).await;
    1
}

/// Names the runners `left` that did not exit within `within`, with the jobs they hold.
pub(crate) async fn say_still_there(roles: &dyn Roles, left: &[String], within: Duration) {
    roles.say_err(&format!(
        "did not exit within {} s: {}",
        within.as_secs(),
        left.join(", ")
    ));
    let jobs = roles.running_jobs().await.unwrap_or_default();
    for name in left {
        let on = format!(" on {name} (");
        let local = format!(" on local:{name} (");
        for line in jobs
            .iter()
            .filter(|l| l.contains(&on) || l.contains(&local))
        {
            roles.say_err(&format!("{name} still holds {line}"));
        }
    }
    roles.say_err(
        "the runners are draining their jobs: raise --wait-timeout to wait longer, or use --cancel to cancel the jobs",
    );
}

/// [`down_with`] whose drain tells the runners why (`upgrade` says [`DrainReason::Upgrade`]).
pub async fn down_for(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    reason: Option<DrainReason>,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
) -> Result<i32, String> {
    down_checked(layout, names, cancel, reason, roles, interrupt, false).await
}

/// The drain of `restart`: what `down` says of a service that stays stopped is left out,
/// because `restart` starts it again.
pub(crate) async fn drain_to_restart(
    layout: &Layout,
    names: Vec<String>,
    roles: &dyn Roles,
) -> Result<i32, String> {
    down_checked(layout, names, false, None, roles, ctrl_c(), true).await
}

async fn down_checked(
    layout: &Layout,
    names: Vec<String>,
    cancel: bool,
    reason: Option<DrainReason>,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
    come_back: bool,
) -> Result<i32, String> {
    let names = normalized(names);
    let explicit = !names.is_empty();
    let known = layout.runner_names();
    let unknown: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| !matches!(*n, "hub" | "broker" | "runner") && !known.contains(&n.to_string()))
        .collect();
    if !unknown.is_empty() {
        let available = if known.is_empty() {
            "none".to_string()
        } else {
            known.join(", ")
        };
        let hint = if unknown.iter().any(|n| n.contains(':')) {
            "; `down` stops the runners of this machine by their own name (`runners` prints `local:<name>`, the prefix is the broker's)"
        } else {
            ""
        };
        return Err(format!(
            "no runner with this name: {}; available: {available}{hint}",
            unknown.join(", ")
        ));
    }
    let targets = down_targets(layout, &names);
    if targets.is_empty() {
        return Err("nothing to stop".into());
    }
    stop_marked(
        targets, explicit, cancel, reason, roles, interrupt, come_back,
    )
    .await
}

/// Stops exactly `target`, typed, so a runner named `runner`, `hub` or `broker` is that runner
/// and not a group, and waits up to `within` until a stopped runner has exited. The exit code
/// is 1 when the role does not run, refused to stop or did not exit in time.
pub async fn stop_one(layout: &Layout, target: Target, within: Duration) -> Result<i32, String> {
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let roles = IpcRoles {
        layout,
        principal,
        no_elevate: false,
        elevated_child: false,
        services: false,
        command: "down",
    };
    stop_one_with(target, within, &roles).await
}

/// [`stop_one`] through `roles`.
pub async fn stop_one_with(
    target: Target,
    within: Duration,
    roles: &dyn Roles,
) -> Result<i32, String> {
    let code = stop_targets(vec![target.clone()], true, false, None, roles, ctrl_c()).await?;
    if let (0, Target::Runner(name)) = (code, &target) {
        let left = runners_still_answering(roles, std::slice::from_ref(name), within).await;
        if !left.is_empty() {
            roles.say_err(&format!(
                "did not exit within {} s: {name}",
                within.as_secs()
            ));
            return Ok(1);
        }
    }
    Ok(code)
}

async fn say_service_stop(roles: &dyn Roles, name: &str, mode: DownMode) {
    use crate::os_service::runner_service::{draining_line, restart_always_line};
    if roles.runner_restarts_always(name).await {
        roles.say_err(&restart_always_line(Os::current(), name));
    } else if mode == DownMode::Drain {
        roles.say(&draining_line(Os::current(), name));
    }
}

/// Stops `targets` as `down` does; `explicit` makes a role that does not run an error.
pub async fn stop_targets(
    targets: Vec<Target>,
    explicit: bool,
    cancel: bool,
    reason: Option<DrainReason>,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
) -> Result<i32, String> {
    stop_marked(targets, explicit, cancel, reason, roles, interrupt, false).await
}

async fn stop_marked(
    targets: Vec<Target>,
    explicit: bool,
    cancel: bool,
    reason: Option<DrainReason>,
    roles: &dyn Roles,
    interrupt: impl Future<Output = ()>,
    come_back: bool,
) -> Result<i32, String> {
    let mode = down_mode(cancel);
    let service = targets.contains(&Target::Broker) && roles.broker_is_service();
    let mut interrupt = Some(interrupt);
    let mut code = 0;
    let report = |line: &str, code: &mut i32| {
        if explicit {
            roles.say_err(line);
            *code = 1;
        } else {
            roles.say(line);
        }
    };
    let not_running = |what: &str, code: &mut i32| report(&format!("{what}: not running"), code);
    let mut stopping = Vec::new();
    let mut stopping_services = Vec::new();
    let mut waited_for_runners = false;
    for t in &targets {
        let _step = roles.step(Ticker::new(match t {
            Target::Runner(name) => format!("stopping {name}"),
            Target::Hub => "stopping the hub".into(),
            Target::Broker => "stopping the broker".into(),
        }));
        match t {
            Target::Runner(name) => {
                let service_before = match reason {
                    None if !come_back => service_runner(roles, name).await,
                    _ => None,
                };
                match roles.stop_runner(name, mode, reason).await {
                    Ok(true) => {
                        println!("{name}: stopping ({mode:?})");
                        stopping.push(name.clone());
                        if let Some(service) = service_before {
                            say_service_stop(roles, name, mode).await;
                            stopping_services.push(service);
                        }
                    }
                    Ok(false) => match roles.runner_service(name).await {
                        Some(running) => {
                            let line = crate::os_service::runner_service::unreachable_line(
                                Os::current(),
                                name,
                                running,
                                "down",
                            );
                            if running == Some(false) {
                                report(&line, &mut code);
                            } else {
                                roles.say_err(&line);
                                code = 1;
                            }
                        }
                        None => not_running(name, &mut code),
                    },
                    Err(e) => {
                        eprintln!("{name}: {e}");
                        code = 1;
                    }
                }
            }
            Target::Hub => {
                match roles.stop_hub().await {
                    Ok(true) => println!("hub: stopped"),
                    Ok(false) => not_running("hub", &mut code),
                    Err(e) => {
                        eprintln!("hub: {e}");
                        code = 1;
                    }
                }
                if roles.stop_dashboard().await {
                    println!("dashboard: stopped");
                }
            }
            Target::Broker => {
                if !stopping.is_empty() && (cancel || !service) {
                    eprintln!(
                        "waiting for {} to {} before the broker stops (Ctrl+C stops waiting)",
                        stopping.join(", "),
                        if cancel { "exit" } else { "finish" }
                    );
                    waited_for_runners = true;
                    let _step = roles.step(match cancel {
                        true => Ticker::new(format!("waiting for {} to exit", stopping.join(", "))),
                        false => {
                            Ticker::new(format!("waiting for {} to finish", stopping.join(", ")))
                        }
                    });
                    let names = &stopping;
                    let services = &stopping_services;
                    let any_answers = move || async move {
                        for n in names {
                            if let Some(service) = services.iter().find(|s| &s.name == n) {
                                if started_again(roles, service).await {
                                    continue;
                                }
                            }
                            if roles.runner_answers(n).await {
                                return true;
                            }
                        }
                        false
                    };
                    let waited = match interrupt.take() {
                        Some(i) => wait_for_runners(any_answers, cancel, None, i).await,
                        None => {
                            let never = std::future::pending::<()>();
                            wait_for_runners(any_answers, cancel, None, never).await
                        }
                    };
                    if waited != Waited::Gone {
                        let why = match waited {
                            Waited::TimedOut => format!(
                                "{} did not exit within {} s after the cancel",
                                stopping.join(", "),
                                CANCELLED_EXIT_WITHIN.as_secs()
                            ),
                            _ => {
                                format!("stopped waiting: {} keep running", stopping.join(", "))
                            }
                        };
                        eprintln!(
                            "{why}; the broker keeps running: run `localrunner down broker` later"
                        );
                        return Ok(1);
                    }
                }
                match roles.stop_broker().await {
                    Ok(Some(warnings)) if warnings.is_empty() => println!("broker: stopped"),
                    Ok(Some(warnings)) => {
                        for w in warnings {
                            println!("broker: {w}");
                        }
                    }
                    Ok(None) => {
                        let state = roles.broker_service_state().await;
                        match unreachable_broker(state, Os::current()) {
                            Some(line) => report(&line, &mut code),
                            None => not_running("broker", &mut code),
                        }
                    }
                    Err(e) => {
                        eprintln!("broker: {e}");
                        code = 1;
                    }
                }
            }
        }
    }
    if !waited_for_runners && !stopping.is_empty() {
        report_stopped(roles, &stopping).await;
    }
    Ok(code)
}

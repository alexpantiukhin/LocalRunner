use crate::background::{background, recover};
use crate::cache::{CacheLayout, Caches};
use crate::connect::{give_up, or_stop, session, stop_due, End, STOP_BOUND};
use crate::diag::Diag;
use crate::outbox::Outbox;
use crate::service_book::Book;
use crate::services::Services;
use crate::settings::{RunnerSettings, MAX_LOST_KILL_S};
use crate::source::WorkspaceLayout;
use lr_abstractions::{
    CacheKey, Clock, CoreBench, Dialer, DiskSpace, Files, HostLoad, KeepAwake, Level, LoadSample,
    LogSink, Meter, ProcessInspector, ProcessRunner, RunnerStore, SecretSource, Stop, StopHandle,
    TransportError, BENCH_VERSION,
};
use lr_core::{JobId, Timestamp};
use lr_proto::{
    DrainReason, ProtocolError, ProtocolErrorCode, ReasonCode, WireCapabilities, WireServiceStatus,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const CONTROL_QUEUE: usize = 8;
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(3600);
pub(crate) const FORGET_AFTER_MS: u64 = 24 * 3_600_000;

pub(crate) fn after(t: Timestamp, d: Duration) -> Timestamp {
    Timestamp(t.0.saturating_add(u64::try_from(d.as_millis()).unwrap_or(u64::MAX)))
}

/// Where the broker this runner joined listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerAddress {
    /// `host:port`, or the local IPC name.
    pub address: String,
    /// Pinned certificate fingerprint from the join code; `None` for local IPC.
    pub fingerprint: Option<String>,
}

/// The settings of a runner as a snapshot that can be replaced while the runner runs: a reader
/// takes an `Arc` and keeps it for as long as it needs one value to stay the same.
pub struct SettingsCell(RwLock<Arc<RunnerSettings>>);

impl SettingsCell {
    /// A cell holding `settings`.
    pub fn new(settings: RunnerSettings) -> SettingsCell {
        SettingsCell(RwLock::new(Arc::new(settings)))
    }

    /// The current snapshot.
    pub fn get(&self) -> Arc<RunnerSettings> {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Replaces the snapshot; readers that hold the old one keep it.
    pub fn swap(&self, next: RunnerSettings) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(next);
    }
}

/// Tells whether an `upgrade` that asked this runner to drain still runs; the assembly passes a
/// check of `upgrade.lock`.
pub type UpgradeLive = Arc<dyn Fn() -> bool + Send + Sync>;

/// Everything a runner agent works with; the assembly passes real implementations, tests the
/// fakes of `lr-abstractions`.
pub struct RunnerDeps {
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Opens the connection to the broker.
    pub dialer: Arc<dyn Dialer>,
    /// The broker.
    pub broker: BrokerAddress,
    /// `runner.db`.
    pub store: Arc<dyn RunnerStore>,
    /// Runs jobs and kills process trees.
    pub process: Arc<dyn ProcessRunner>,
    /// Checks processes by pid and start fingerprint (orphan search).
    pub inspector: Arc<dyn ProcessInspector>,
    /// Secret values by name.
    pub secrets: Arc<dyn SecretSource>,
    /// The state directory.
    pub files: Arc<dyn Files>,
    /// Diagnostic events.
    pub log: Arc<dyn LogSink>,
    /// Metrics of spec 12.2.
    pub meter: Arc<dyn Meter>,
    /// Settings of this runner.
    pub settings: SettingsCell,
    /// Whether an upgrade runs. A runner that drains for an upgrade (or because one ran when it
    /// started) and finds none left when it would leave resumes instead: the upgrade ended
    /// without replacing it. `None`: the runner always leaves.
    pub upgrade_live: Option<UpgradeLive>,
    /// Free space of volumes (`disk_mb`).
    pub disk: Arc<dyn DiskSpace>,
    /// Keeps the machine awake while a job runs.
    pub awake: Arc<dyn KeepAwake>,
    /// Reads the load of this machine for the heartbeat; `None` sends none.
    pub load: Option<Arc<dyn HostLoad>>,
    /// Measures one core of this machine, once, before the runner registers.
    pub bench: Arc<dyn CoreBench>,
}

/// How [`RunnerAgent::run`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentExit {
    /// Stopped by [`AgentControl`] after `Bye`.
    Stopped,
    /// The broker refused authorization (key unknown or revoked): the job tree was killed and
    /// the outbox dropped.
    Refused(ProtocolError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    Drain(DrainReason),
    CancelAndStop(DrainReason),
}

/// Local control of a running agent (`down`, spec 3.9).
#[derive(Clone)]
pub struct AgentControl {
    tx: mpsc::Sender<Control>,
    shared: Arc<Shared>,
}

impl AgentControl {
    /// `down --drain`: take no new orders, finish the current job, then `Bye`; the broker is
    /// told why.
    pub async fn drain(&self, reason: DrainReason) {
        let _ = self.tx.send(Control::Drain(reason)).await;
    }

    /// `down --cancel` (or `upgrade --cancel`, by `reason`): cancel the current job with
    /// `runner_stopped` and the detail `stopped by <reason>`, then `Bye`.
    pub async fn cancel_and_stop(&self, reason: DrainReason) {
        let _ = self.tx.send(Control::CancelAndStop(reason)).await;
    }

    /// Notes that the process of the runner was asked to stop, by a signal or its service
    /// manager, so that the next start can say why a job that was running did not end.
    pub async fn note_stop_request(&self) {
        let shared = &self.shared;
        let Some(job) = shared.state().job.as_ref().map(|c| c.job.clone()) else {
            return;
        };
        let text = crate::background::stop_note_text(&job, shared.now());
        if let Err(e) = shared.deps.files.write(&shared.stop_note(), &text).await {
            shared.diag.event(
                Level::Error,
                "stop request not noted",
                &[("job", &job.0), ("error", &e.to_string())],
            );
        }
    }

    /// Replaces the settings of the runner (`reload`): jobs that run keep the settings they
    /// started with, the next job and the capabilities the broker sees follow the new ones. What
    /// identifies the runner and its processes (name, state directory, own process, disk ledger,
    /// services) stays as it is: changing it needs a restart.
    pub fn apply_settings(&self, mut next: RunnerSettings) {
        let old = self.shared.deps.settings.get();
        next.name = old.name.clone();
        next.state_dir = old.state_dir.clone();
        next.job_root = old.job_root.clone();
        next.process = old.process.clone();
        next.disk_ledger = old.disk_ledger.clone();
        next.services = old.services.clone();
        self.shared.deps.settings.swap(next);
        self.shared.state().caps_dirty = true;
        self.shared.wake.notify_one();
    }

    /// `runner outbox drop`: closes the pending outbox entries of `job` and returns how many it
    /// closed. Refused while the runner runs that job.
    pub async fn drop_outbox(&self, job: &JobId) -> Result<u64, String> {
        if self
            .shared
            .state()
            .job
            .as_ref()
            .is_some_and(|c| &c.job == job)
        {
            return Err("job is still running".into());
        }
        let closed = self
            .shared
            .deps
            .store
            .discard_outbox(job)
            .await
            .map_err(|e| e.to_string())?;
        self.shared.outbox.forget_tail();
        self.shared.wake.notify_one();
        Ok(closed as u64)
    }

    /// `runner cache clean`: removes the named caches unused for longer than `older_than_days`
    /// (all of them without it) that no running job uses; with `dry_run` only counts them.
    /// Gives how many entries and bytes.
    pub async fn clean_cache(
        &self,
        older_than_days: Option<u64>,
        dry_run: bool,
    ) -> Result<(u64, u64), String> {
        let _serial = self.shared.sweep_lock.lock().await;
        let in_use = self.shared.state().in_use.clone();
        self.shared
            .caches()
            .clean(self.shared.now(), older_than_days, dry_run, &in_use)
            .await
    }

    /// Whether the runner has a welcomed session and, when not, since when it has had none
    /// (its start while it never had one).
    pub fn link(&self) -> (bool, Option<Timestamp>) {
        let since = self.shared.state().lost_since;
        (since.is_none(), since)
    }

    /// The job the runner runs now, if any.
    pub fn running_job(&self) -> Option<JobId> {
        self.shared.state().job.as_ref().map(|c| c.job.clone())
    }

    /// The job the runner runs now with what it knows of it, if any.
    pub fn running(&self) -> Option<RunningInfo> {
        self.shared.state().job.as_ref().map(|c| RunningInfo {
            job: c.job.clone(),
            profile: c.profile.clone(),
            client_label: c.client_label.clone(),
            since: c.since,
        })
    }
}

/// The job a runner runs now, as its status reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningInfo {
    /// The job.
    pub job: JobId,
    /// Its profile, when the broker named it.
    pub profile: Option<String>,
    /// The label of its client key, when the broker named it.
    pub client_label: Option<String>,
    /// When the runner took it, on the runner clock.
    pub since: Timestamp,
}

pub(crate) struct Current {
    pub(crate) job: JobId,
    pub(crate) profile: Option<String>,
    pub(crate) client_label: Option<String>,
    pub(crate) since: Timestamp,
    pub(crate) settings: Arc<RunnerSettings>,
    pub(crate) stop: StopHandle,
    pub(crate) reason: Option<ReasonCode>,
    pub(crate) detail: Option<String>,
    pub(crate) lost_killed: bool,
}

pub(crate) struct State {
    pub(crate) job: Option<Current>,
    pub(crate) broker_lost_kill_s: Option<u64>,
    pub(crate) draining: bool,
    pub(crate) drain_reason: Option<DrainReason>,
    pub(crate) stop_by: Option<Timestamp>,
    pub(crate) caps_dirty: bool,
    pub(crate) advertised_floor: Option<u64>,
    pub(crate) last_sample: Option<LoadSample>,
    pub(crate) lost_since: Option<Timestamp>,
    pub(crate) in_use: Vec<CacheKey>,
    pub(crate) next_outbox_sample: Timestamp,
    pub(crate) services: Book,
    pub(crate) services_down: Option<bool>,
    pub(crate) measuring: bool,
    pub(crate) attempt: Option<u64>,
    pub(crate) measured: Option<(u64, Option<u64>)>,
}

pub(crate) struct Shared {
    pub(crate) deps: RunnerDeps,
    pub(crate) fixed: Arc<RunnerSettings>,
    pub(crate) diag: Arc<Diag>,
    pub(crate) outbox: Outbox,
    pub(crate) wake: Arc<Notify>,
    pub(crate) status: Notify,
    pub(crate) services_changed: Notify,
    pub(crate) sweep_lock: tokio::sync::Mutex<()>,
    pub(crate) state: Mutex<State>,
}

impl Shared {
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.deps.clock.now()
    }

    /// The settings of the job that runs, as they were when it started; the current ones when
    /// none runs. Never called while the state lock is held.
    pub(crate) fn job_settings(&self) -> Arc<RunnerSettings> {
        let held = self.state().job.as_ref().map(|c| c.settings.clone());
        held.unwrap_or_else(|| self.deps.settings.get())
    }

    /// A drain for an upgrade whose upgrade is gone: the runner takes work again instead of
    /// leaving.
    pub(crate) fn upgrade_ended(&self) -> bool {
        let Some(live) = &self.deps.upgrade_live else {
            return false;
        };
        let reason = self.state().drain_reason;
        matches!(reason, Some(DrainReason::Upgrade | DrainReason::Lock)) && !live()
    }

    /// Whether the runner drains for an upgrade that no longer runs, job or not. The check reads
    /// a file and the process list, so it runs off the async threads.
    pub(crate) async fn upgrade_gone(&self) -> bool {
        let Some(live) = self.deps.upgrade_live.clone() else {
            return false;
        };
        let for_upgrade = {
            let st = self.state();
            st.draining
                && matches!(
                    st.drain_reason,
                    Some(DrainReason::Upgrade | DrainReason::Lock)
                )
        };
        for_upgrade
            && !tokio::task::spawn_blocking(move || live())
                .await
                .unwrap_or(true)
    }

    pub(crate) fn resume_after_upgrade(&self) {
        {
            let mut st = self.state();
            st.draining = false;
            st.drain_reason = None;
            st.stop_by = None;
        }
        self.diag.event(
            Level::Info,
            "the upgrade ended without replacing this runner, resuming",
            &[],
        );
    }

    pub(crate) fn marker(&self) -> PathBuf {
        self.fixed.state_dir.join("active-job")
    }

    pub(crate) fn stop_note(&self) -> PathBuf {
        self.fixed.state_dir.join("stop-requested")
    }

    pub(crate) fn workspace(&self) -> WorkspaceLayout {
        WorkspaceLayout::new(self.fixed.job_root.clone())
    }

    pub(crate) fn caches(&self) -> Caches<'_> {
        let live = self.deps.settings.get();
        Caches {
            store: self.deps.store.as_ref(),
            files: self.deps.files.as_ref(),
            diag: &self.diag,
            meter: self.deps.meter.as_ref(),
            runner: &self.fixed.name,
            layout: CacheLayout::new(self.fixed.job_root.clone()),
            cache: live.cache,
            disk: self.deps.disk.as_ref(),
            min_free_mb: live.cache_min_free_mb(),
        }
    }

    pub(crate) fn services(&self) -> Services<'_> {
        Services {
            store: self.deps.store.as_ref(),
            process: self.deps.process.as_ref(),
            inspector: self.deps.inspector.as_ref(),
            diag: &self.diag,
        }
    }

    fn cache_volume_is_separate(&self) -> bool {
        let cache = self.fixed.job_root.join("cache");
        self.deps.disk.same_volume(&self.fixed.job_root, &cache) == Some(false)
    }

    pub(crate) fn disk_floor(&self) -> Option<u64> {
        let live = self.deps.settings.get();
        if !self.cache_volume_is_separate() {
            live.disk_floor_mb()
        } else if self.caches().short_free_mb().is_some() {
            live.cache_min_free_mb()
        } else {
            live.accept_min_free_disk_mb
        }
    }

    /// Measures one core in its own task, once at a time; the session sends the score with the
    /// attempt it answers. A newer attempt asked meanwhile is measured again.
    pub(crate) fn measure_detached(self: &Arc<Self>, attempt: Option<u64>) {
        {
            let mut st = self.state();
            st.attempt = attempt;
            if std::mem::replace(&mut st.measuring, true) {
                return;
            }
        }
        let shared = self.clone();
        tokio::spawn(async move {
            let mut asked = attempt;
            loop {
                let score = shared.deps.bench.score().await;
                let mut st = shared.state();
                if st.attempt == asked {
                    st.measuring = false;
                    st.measured = Some((score, asked));
                    break;
                }
                asked = st.attempt;
            }
            shared.wake.notify_one();
        });
    }

    pub(crate) fn follow_disk_floor(&self) {
        if self.disk_floor() != self.state().advertised_floor {
            self.state().caps_dirty = true;
        }
    }

    pub(crate) async fn capabilities(&self) -> WireCapabilities {
        let used = self.caches().used_mb().await;
        let mut caps = self.deps.settings.get().capabilities(used);
        caps.bench = Some(BENCH_VERSION);
        caps.disk_mb = self.free_disk_mb().await;
        caps.cache_free_mb = self.caches().free_mb();
        caps.accept_min_free_disk_mb = self.disk_floor();
        self.state().advertised_floor = caps.accept_min_free_disk_mb;
        for name in &self.state().services.unavailable {
            caps.services
                .insert(name.clone(), WireServiceStatus::Unavailable);
        }
        caps
    }

    pub(crate) fn set_lost(&self, since: Option<Timestamp>) {
        self.state().lost_since = since;
        self.status.notify_one();
    }

    pub(crate) fn set_broker_lost_kill(&self, seconds: Option<u64>) {
        self.state().broker_lost_kill_s = seconds.map(|s| s.min(MAX_LOST_KILL_S));
        self.status.notify_one();
    }

    pub(crate) async fn claim(&self, keys: Vec<CacheKey>) {
        let _serial = self.sweep_lock.lock().await;
        self.state().in_use = keys;
    }

    pub(crate) async fn sweep(&self) {
        let _serial = self.sweep_lock.lock().await;
        let in_use = self.state().in_use.clone();
        self.caches().sweep(self.now(), &in_use).await;
    }

    pub(crate) async fn sweep_after_disk_failure(&self) {
        let _serial = self.sweep_lock.lock().await;
        self.state().in_use.clear();
        let live = self.deps.settings.get();
        let floor = if self.cache_volume_is_separate() {
            live.cache_min_free_mb()
        } else {
            live.disk_floor_mb()
        };
        let caches = Caches {
            min_free_mb: floor,
            ..self.caches()
        };
        caches.sweep(self.now(), &[]).await;
    }

    pub(crate) fn stop_job(&self, stop: Stop, reason: ReasonCode, text: &str) {
        if let Some(cur) = self.state().job.as_mut() {
            cur.reason.get_or_insert(reason);
            cur.stop.stop_with_reason(stop, text);
        }
    }

    pub(crate) fn stop_for(&self, reason: DrainReason) {
        let actor = actor_of(reason);
        if let Some(cur) = self.state().job.as_mut() {
            if cur.reason.is_none() {
                cur.reason = Some(ReasonCode::RunnerStopped);
                cur.detail = Some(format!("stopped by {actor}"));
            }
            cur.stop
                .stop_with_reason(Stop::Cancel, &format!("runner stopped by {actor}"));
        }
    }

    pub(crate) async fn forget_finished(&self) {
        let before = Timestamp(self.now().0.saturating_sub(FORGET_AFTER_MS));
        if let Err(e) = self.deps.store.forget_finished(before).await {
            self.diag.event(
                Level::Error,
                "finished jobs not forgotten",
                &[("error", &e.to_string())],
            );
        }
    }
}

#[derive(Default)]
pub(crate) struct JobSlot(Option<JoinHandle<()>>);

impl JobSlot {
    pub(crate) fn spawn(&mut self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        self.0 = Some(tokio::spawn(task));
    }

    pub(crate) async fn wait(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = h.await;
        }
    }
}

impl Drop for JobSlot {
    fn drop(&mut self) {
        if let Some(h) = &self.0 {
            h.abort();
        }
    }
}

/// A runner: connects to its broker (it has no listening port), runs one job at a time and
/// delivers output and results through its outbox (spec 3.3, 3.9).
pub struct RunnerAgent {
    shared: Arc<Shared>,
    control_tx: mpsc::Sender<Control>,
    control_rx: mpsc::Receiver<Control>,
}

impl RunnerAgent {
    /// An agent over `deps`; nothing happens before [`RunnerAgent::run`].
    pub fn new(deps: RunnerDeps) -> RunnerAgent {
        let fixed = deps.settings.get();
        let diag = Arc::new(Diag {
            log: deps.log.clone(),
            clock: deps.clock.clone(),
        });
        let wake = Arc::new(Notify::new());
        let outbox = Outbox {
            store: deps.store.clone(),
            clock: deps.clock.clone(),
            diag: diag.clone(),
            wake: wake.clone(),
            tail: Default::default(),
            refused: Default::default(),
        };
        let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
        let lost_since = Some(deps.clock.now());
        RunnerAgent {
            shared: Arc::new(Shared {
                deps,
                fixed,
                diag,
                outbox,
                wake,
                status: Notify::new(),
                services_changed: Notify::new(),
                sweep_lock: tokio::sync::Mutex::new(()),
                state: Mutex::new(State {
                    job: None,
                    broker_lost_kill_s: None,
                    draining: false,
                    drain_reason: None,
                    stop_by: None,
                    caps_dirty: false,
                    advertised_floor: None,
                    last_sample: None,
                    lost_since,
                    in_use: Vec::new(),
                    next_outbox_sample: Timestamp(0),
                    services: Book::default(),
                    services_down: None,
                    measuring: false,
                    attempt: None,
                    measured: None,
                }),
            }),
            control_tx,
            control_rx,
        }
    }

    /// The local control handle.
    pub fn control(&self) -> AgentControl {
        AgentControl {
            tx: self.control_tx.clone(),
            shared: self.shared.clone(),
        }
    }

    /// Recovers from the previous run, then keeps a session with the broker, reconnecting with
    /// a backoff from 1 to 30 seconds, until stopped or refused. While the broker is
    /// unreachable the running job is killed once the grace has passed since the session was
    /// lost, however long a dial or a welcome takes.
    pub async fn run(mut self) -> AgentExit {
        let shared = self.shared.clone();
        shared.diag.event(Level::Info, "runner started", &[]);
        recover(&shared).await;
        let mut slot = JobSlot::default();
        let mut backoff = MIN_BACKOFF;
        let mut next_sweep = after(shared.now(), SWEEP_EVERY);
        loop {
            let end = tokio::select! {
                end = connect_once(&shared, &mut slot, &mut self.control_rx) => end,
                never = background(&shared, &mut next_sweep) => never,
            };
            match end {
                Some(End::Refused(e)) => return AgentExit::Refused(e),
                Some(End::Stopped) => {
                    shared.stop_all_services().await;
                    return AgentExit::Stopped;
                }
                Some(End::Lost { welcomed: true }) => {
                    backoff = MIN_BACKOFF;
                    shared.set_lost(Some(shared.now()));
                }
                Some(End::Lost { welcomed: false }) | None => {}
            }
            let stop = tokio::select! {
                stop = self.wait_offline(&shared, backoff) => stop,
                never = background::<bool>(&shared, &mut next_sweep) => never,
            };
            if stop {
                shared.stop_all_services().await;
                return AgentExit::Stopped;
            }
            backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
        }
    }

    /// Waits for the next dial; `true` when the runner was told to stop while the broker is
    /// unreachable and has nothing left to deliver, or has run no job for [`STOP_BOUND`], so it
    /// exits instead of waiting for the broker.
    async fn wait_offline(&mut self, shared: &Shared, backoff: Duration) -> bool {
        let retry_at = after(shared.now(), backoff);
        loop {
            tokio::select! {
                biased;
                () = stop_due(shared) => return true,
                _ = shared.deps.clock.sleep_until(retry_at) => return false,
                cmd = self.control_rx.recv() => {
                    if let Some(cmd) = cmd {
                        apply_control(shared, cmd);
                        if crate::connect::idle_and_stopping(shared).await {
                            return true;
                        }
                    }
                }
            }
        }
    }
}

async fn connect_once(
    shared: &Arc<Shared>,
    slot: &mut JobSlot,
    control: &mut mpsc::Receiver<Control>,
) -> Option<End> {
    let b = &shared.deps.broker;
    let dial = shared
        .deps
        .dialer
        .dial(&b.address, b.fingerprint.as_deref());
    let Some(dialed) = or_stop(shared, control, dial).await else {
        return Some(End::Stopped);
    };
    match dialed {
        Ok(t) => Some(session(shared, Arc::from(t), slot, control).await),
        Err(e) => {
            if let Some(refusal) = handshake_refusal(&e) {
                give_up(shared, slot, &refusal).await;
                return Some(End::Refused(refusal));
            }
            shared.diag.event(
                Level::Warn,
                "broker unreachable",
                &[("address", &b.address), ("error", &e.to_string())],
            );
            None
        }
    }
}

fn handshake_refusal(e: &TransportError) -> Option<ProtocolError> {
    let TransportError::Refused(text) = e else {
        return None;
    };
    let (code, message) = text.split_once(':')?;
    let code: ProtocolErrorCode =
        serde_json::from_value(serde_json::Value::String(code.trim().to_string())).ok()?;
    code.kills_running_jobs().then(|| ProtocolError {
        code,
        message: message.trim().to_string(),
        supported: None,
    })
}

fn actor_of(reason: DrainReason) -> &'static str {
    match reason {
        DrainReason::Down => "down",
        DrainReason::Upgrade => "upgrade",
        DrainReason::Lock => "lock",
    }
}

pub(crate) fn apply_control(shared: &Shared, cmd: Control) {
    let reason = match cmd {
        Control::Drain(reason) | Control::CancelAndStop(reason) => reason,
    };
    let stop_by = after(shared.now(), STOP_BOUND);
    let repeat = {
        let mut st = shared.state();
        let repeat = st.draining && st.drain_reason == Some(reason);
        st.draining = true;
        st.drain_reason = Some(reason);
        if st.job.is_none() && reason != DrainReason::Lock {
            st.stop_by.get_or_insert(stop_by);
        }
        repeat
    };
    shared.diag.event(
        if repeat { Level::Debug } else { Level::Info },
        "drain requested",
        &[("reason", &format!("{reason:?}").to_lowercase())],
    );
    if let Control::CancelAndStop(reason) = cmd {
        shared.stop_for(reason);
    }
    shared.wake.notify_one();
}

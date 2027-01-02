use crate::client::{self, Pending, Target};
use crate::deps::HubDeps;
use crate::ledger::Ledger;
use crate::limits::{Overflow, Overflows};
use crate::moves::Moves;
use crate::orders::JobIds;
use crate::policy::HubPolicy;
use crate::rank::{BrokerRanker, PolicyRanker};
use crate::reaper::{Reaper, Timing, Watched};
use crate::select::{Attempt, MoveLook};
use crate::track::{Finished, Link, Stage, Track};
use crate::turns::{Turn, Turns};
use lr_abstractions::{
    Clock, Dialer, Files, Frame, HubStore, Level, LogSink, Meter, OutboxKind, ProcessInspector,
    Record, Role,
};
use lr_core::{JobId, Timestamp, Zone};
use lr_proto::{
    BrokerToHub, CliReply, CliRequest, DashboardEvent, HubToBroker, OrderSpec, ProtocolError,
    ProtocolErrorCode, ReasonCode, RejectReason,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Notify};

/// Name under which the broker of this machine (reached over local IPC) is listed.
pub const LOCAL_BROKER: &str = "local";

/// Rereads the diagnostics configuration of the hub (`logging reload`); `Err` says why the
/// new configuration was refused.
pub type ReloadLogging = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Reads `hub-policy.toml` again (`reload`); `Err` says why the file was refused.
pub type ReloadPolicy = Arc<dyn Fn() -> Result<HubPolicy, String> + Send + Sync>;

const EVENT_QUEUE: usize = 1024;
pub(crate) const MOVE_CHECK_S: u64 = 15;
pub(crate) const MOVE_PAUSE_S: u64 = 60;
/// How often the hub asks the same broker to give a waiting order back before it stops: a
/// broker that keeps the order after that is not going to give it.
pub(crate) const MAX_ASKED_BACK: u32 = 2;
/// How long a broker that refused an order at intake is not offered that order again: the cause
/// (a policy, a runner) can be fixed meanwhile.
pub(crate) const EXCLUDE_S: u64 = 300;
const RELEASE_WAIT: Duration = Duration::from_secs(5);

pub(crate) struct Shared {
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) store: Arc<dyn HubStore>,
    pub(crate) dialer: Arc<dyn Dialer>,
    pub(crate) inspector: Arc<dyn ProcessInspector>,
    pub(crate) files: Arc<dyn Files>,
    pub(crate) profiles_dir: std::path::PathBuf,
    pub(crate) log: Arc<dyn LogSink>,
    pub(crate) meter: Arc<dyn Meter>,
    pub(crate) name: String,
    pub(crate) speeds_file: std::path::PathBuf,
    scores: Mutex<std::collections::BTreeMap<String, (u64, u16)>>,
    pub(crate) reload_logging: Option<ReloadLogging>,
    pub(crate) reload_policy: Option<ReloadPolicy>,
    pub(crate) ranker: Arc<dyn BrokerRanker>,
    pub(crate) pending: Pending,
    pub(crate) ledger: Mutex<Ledger>,
    pub(crate) bus: broadcast::Sender<DashboardEvent>,
    next_req: AtomicU64,
    pub(crate) overflows: Overflows,
    _released: oneshot::Sender<()>,
}

impl Shared {
    pub(crate) fn next_req(&self) -> u64 {
        self.next_req
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    pub(crate) fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn diag(&self, level: Level, message: &str, fields: &[(&str, &str)]) {
        let mut r = Record::new(self.clock.now(), level, Role::Hub, "hub", message);
        for (k, v) in fields {
            r = r.field(k, v);
        }
        self.log.write(&r);
    }

    /// Gives every runner of a relayed list its speed; the file is read each time, so a value
    /// set by hand counts at once.
    pub(crate) async fn fill_speeds(&self, broker: &str, reply: &mut lr_proto::ReadReply) {
        let lr_proto::ReadReply::Runners { runners, .. } = reply else {
            return;
        };
        let speeds = self.speeds().await;
        crate::speeds::fill(runners, broker, &speeds);
    }

    /// Takes the scores a broker measured into the speeds file. Only the broker of this machine
    /// gives the unit; runners measured before it is known wait in memory.
    pub(crate) async fn take_scores(&self, broker: &str, scores: lr_proto::SpeedScores) {
        let bytes = match self.files.read(&self.speeds_file).await {
            Ok(bytes) => bytes.unwrap_or_default(),
            Err(e) => return self.speeds_lost(&e.to_string()),
        };
        let mut speeds = match String::from_utf8(bytes)
            .map_err(|e| e.to_string())
            .and_then(|text| crate::speeds::parse_speeds(&text))
        {
            Ok(speeds) => speeds,
            Err(why) => return self.speeds_lost(&why),
        };
        let before = speeds.clone();
        let known = {
            let mut known = self.scores.lock().unwrap_or_else(|e| e.into_inner());
            for s in scores.scores {
                match s.runner {
                    Some(runner) => {
                        let key = format!("{broker}:{}", crate::speeds::bare(&runner));
                        known.insert(key, (s.score, s.bench));
                    }
                    None if broker == crate::LOCAL_BROKER => {
                        speeds.unit = Some(crate::speeds::Unit {
                            score: s.score,
                            bench: s.bench,
                        });
                    }
                    None => {}
                }
            }
            known.clone()
        };
        speeds.absorb(&known);
        if speeds == before {
            return;
        }
        let written = self
            .files
            .write(&self.speeds_file, speeds.render().as_bytes())
            .await;
        if let Err(e) = written {
            self.speeds_lost(&e.to_string());
        }
    }

    fn speeds_lost(&self, why: &str) {
        let path = self.speeds_file.display().to_string();
        self.diag(
            Level::Warn,
            "measured speeds are not stored",
            &[("path", &path), ("error", why)],
        );
    }

    /// Gives the formulas of requirements asked about `broker` what the hub knows.
    pub(crate) async fn aim_needs(
        &self,
        needs: &mut lr_core::Requirements,
        broker: &str,
        knows_formulas: bool,
    ) {
        if needs.scaling.is_none() {
            return;
        }
        let speeds = self.speeds().await;
        crate::speeds::aim(needs, broker, &speeds, knows_formulas);
    }

    /// The speeds of runners as they are now.
    pub(crate) async fn speeds(&self) -> crate::speeds::Speeds {
        match self.files.read(&self.speeds_file).await {
            Ok(None) => Ok(Default::default()),
            Ok(Some(bytes)) => String::from_utf8(bytes)
                .map_err(|e| e.to_string())
                .and_then(|text| crate::speeds::parse_speeds(&text)),
            Err(e) => Err(e.to_string()),
        }
        .unwrap_or_else(|why| {
            let path = self.speeds_file.display().to_string();
            self.diag(
                Level::Warn,
                "speeds of runners are not used: the file cannot be read",
                &[("path", &path), ("error", &why)],
            );
            Default::default()
        })
    }
}

pub(crate) fn refusal(code: ProtocolErrorCode, message: impl Into<String>) -> ProtocolError {
    ProtocolError {
        code,
        message: message.into(),
        supported: None,
    }
}

pub(crate) type ConnId = u64;

pub(crate) struct CliEvent {
    pub(crate) conn: ConnId,
    pub(crate) os_user: String,
    pub(crate) req: CliRequest,
    pub(crate) reply: mpsc::Sender<CliReply>,
    pub(crate) hangup: Arc<Notify>,
}

pub(crate) enum BrokerEvent {
    Connected {
        zone: Option<Zone>,
        version: Option<String>,
        exclusive_dir: bool,
        variant_programs: bool,
        speed_formulas: bool,
        out: mpsc::Sender<Frame>,
        kill: Arc<Notify>,
    },
    Disconnected,
    Refused(ProtocolError),
    Message(Box<BrokerToHub>),
}

/// What an order does when its turn to ask the brokers comes.
pub(crate) enum Due {
    Choice { job: JobId, gen: u64, attempt: u32 },
    Move { job: JobId },
}

pub(crate) enum Event {
    Cli(Box<CliEvent>),
    CliClosed(ConnId),
    Broker(String, BrokerEvent),
    Turn {
        due: Due,
        turn: Turn,
    },
    Selected {
        job: JobId,
        gen: u64,
        attempt: u32,
        outcome: Option<Attempt>,
        turn: Turn,
    },
    MoveTarget {
        job: JobId,
        gen: u64,
        from: String,
        found: MoveLook,
        turn: Turn,
    },
    OrderElsewhere {
        job: JobId,
        gen: u64,
        from: String,
        found: Option<crate::elsewhere::Found>,
    },
    Tick,
    Shutdown,
}

pub(crate) struct Engine {
    pub(crate) s: Arc<Shared>,
    pub(crate) policy: HubPolicy,
    pub(crate) links: BTreeMap<String, Link>,
    pub(crate) tracks: BTreeMap<JobId, Track>,
    pub(crate) recent: VecDeque<(JobId, Finished)>,
    pub(crate) submitted: BTreeMap<ConnId, BTreeSet<JobId>>,
    pub(crate) watching: BTreeSet<ConnId>,
    pub(crate) ids: JobIds,
    pub(crate) reaper: Reaper,
    pub(crate) tx: mpsc::Sender<Event>,
    pub(crate) clients: Vec<(String, tokio::task::JoinHandle<()>)>,
    pub(crate) next_outbox_sample: Timestamp,
    pub(crate) next_move_check: Timestamp,
    pub(crate) turns: Turns,
    pub(crate) moves: Moves,
    /// The order whose turn it is to ask the brokers; dropping the sender stops its questions.
    pub(crate) asking: Option<(JobId, oneshot::Sender<()>)>,
    /// The orders detached in memory whose write to the store failed; repeated at every tick.
    detach_unstored: BTreeSet<JobId>,
}

/// The hub role.
pub struct Hub {
    deps: HubDeps,
    reload_logging: Option<ReloadLogging>,
    reload_policy: Option<ReloadPolicy>,
    timing: Timing,
    ranker: Arc<dyn BrokerRanker>,
    stop_asked: Arc<AtomicBool>,
}

impl Hub {
    /// A hub over `deps`.
    pub fn new(deps: HubDeps) -> Hub {
        Hub {
            deps,
            reload_logging: None,
            reload_policy: None,
            timing: Timing::default(),
            ranker: Arc::new(PolicyRanker),
            stop_asked: Default::default(),
        }
    }

    /// Ranks brokers with `ranker` instead of [`PolicyRanker`].
    pub fn with_ranker(mut self, ranker: Arc<dyn BrokerRanker>) -> Hub {
        self.ranker = ranker;
        self
    }

    /// Runs the dead-submitter rule on the given schedule instead of the production one.
    pub fn with_reaper_timing(mut self, timing: Timing) -> Hub {
        self.timing = timing;
        self
    }

    /// Sets `asked` when the hub stops because a command asked it to, and not by itself.
    pub fn with_stop_flag(mut self, asked: Arc<AtomicBool>) -> Hub {
        self.stop_asked = asked;
        self
    }

    /// The hub answers `reload` on its CLI channel by taking the policy `reload` returns; an
    /// error keeps the policy the hub works with. Without it the command is refused.
    pub fn with_policy_reload(mut self, reload: ReloadPolicy) -> Hub {
        self.reload_policy = Some(reload);
        self
    }

    /// The hub answers `logging reload` on its CLI channel with `reload`; without it the
    /// command is refused.
    pub fn with_logging_reload(mut self, reload: ReloadLogging) -> Hub {
        self.reload_logging = Some(reload);
        self
    }

    /// Serves until the IPC listener closes or its owner asks it to stop (`down`).
    pub async fn run(self) {
        let d = self.deps;
        let (released_tx, released_rx) = oneshot::channel::<()>();
        let reload_logging = self.reload_logging;
        let reload_policy = self.reload_policy;
        let timing = self.timing;
        let stop_asked = self.stop_asked;
        let ranker = self.ranker;
        let shared = Arc::new(Shared {
            speeds_file: d.speeds_file,
            scores: Default::default(),
            reload_logging,
            reload_policy,
            ranker,
            clock: d.clock.clone(),
            store: d.store,
            dialer: d.dialer,
            inspector: d.inspector,
            files: d.files,
            profiles_dir: d.profiles_dir,
            log: d.log,
            meter: d.meter,
            name: d.name,
            pending: Pending::new(d.log_read_bytes),
            ledger: Mutex::default(),
            bus: crate::bus::new_bus(),
            next_req: AtomicU64::new(0),
            overflows: Overflows::default(),
            _released: released_tx,
        });
        let (tx, mut rx) = mpsc::channel(EVENT_QUEUE);
        let mut engine = Engine {
            s: shared.clone(),
            policy: d.policy,
            links: BTreeMap::new(),
            tracks: BTreeMap::new(),
            recent: VecDeque::new(),
            submitted: BTreeMap::new(),
            watching: BTreeSet::new(),
            ids: JobIds::default(),
            reaper: Reaper::with_timing(d.clock.now(), timing),
            tx: tx.clone(),
            clients: Vec::new(),
            next_outbox_sample: d.clock.now(),
            next_move_check: d.clock.now(),
            turns: Turns::default(),
            moves: Moves::default(),
            asking: None,
            detach_unstored: BTreeSet::new(),
        };
        let targets = engine.targets(d.local_broker).await;
        engine.restore().await;
        if d.upgrade_live.is_some_and(|live| live()) {
            engine.detach_restored().await;
        }
        engine.sample_outbox().await;
        let started = d.clock.now();
        for t in targets {
            engine.links.entry(t.name.clone()).or_default().since = Some(started);
            let name = t.name.clone();
            engine
                .clients
                .push((name, client::spawn(t, shared.clone(), tx.clone())));
        }
        let (ipc_tx, ipc_shared) = (tx.clone(), shared.clone());
        let ipc =
            tokio::spawn(async move { crate::ipc_server::serve(d.ipc, ipc_shared, ipc_tx).await });
        let tick_tx = tx.clone();
        let clock = d.clock;
        let ticks = tokio::spawn(async move {
            loop {
                clock.sleep(timing.tick).await;
                if tick_tx.send(Event::Tick).await.is_err() {
                    return;
                }
            }
        });
        engine.reap().await;
        let waiting: Vec<JobId> = engine
            .tracks
            .iter()
            .filter(|(_, t)| t.stage == Stage::Selecting && t.spec.is_some())
            .map(|(j, _)| j.clone())
            .collect();
        for job in waiting {
            engine.start_selection(&job);
        }
        while let Some(ev) = rx.recv().await {
            if matches!(&ev, Event::Cli(e) if matches!(e.req, CliRequest::Shutdown { .. })) {
                stop_asked.store(true, Ordering::SeqCst);
            }
            if !engine.handle(ev).await {
                break;
            }
        }
        ipc.abort();
        ticks.abort();
        let clients = std::mem::take(&mut engine.clients);
        for (_, c) in &clients {
            c.abort();
        }
        for (_, c) in clients {
            let _ = c.await;
        }
        drop(engine);
        drop(shared);
        tokio::select! {
            _ = released_rx => {}
            _ = tokio::time::sleep(RELEASE_WAIT) => {}
        }
    }
}

fn spec_of(payload: &str) -> Option<OrderSpec> {
    match serde_json::from_str::<HubToBroker>(payload).ok()? {
        HubToBroker::Order(o) => Some(*o.spec),
        _ => None,
    }
}

impl Engine {
    pub(crate) fn now(&self) -> Timestamp {
        self.s.clock.now()
    }

    pub(crate) fn store_failed(&self, what: &str, job: &JobId, e: &lr_abstractions::StoreError) {
        self.s.diag(
            Level::Error,
            what,
            &[("job", &job.0), ("error", &e.to_string())],
        );
    }

    async fn targets(&mut self, local: Option<String>) -> Vec<Target> {
        let mut targets = Vec::new();
        if let Some(address) = local {
            targets.push(Target {
                name: LOCAL_BROKER.into(),
                address,
                fingerprint: None,
            });
        }
        match self.s.store.brokers().await {
            Ok(list) => {
                for b in list.into_iter().filter(|b| b.name != LOCAL_BROKER) {
                    self.links.insert(
                        b.name.clone(),
                        Link {
                            zone: b.last_zone,
                            ..Link::default()
                        },
                    );
                    targets.push(Target {
                        name: b.name,
                        address: b.address,
                        fingerprint: Some(b.fingerprint),
                    });
                }
            }
            Err(e) => self.s.diag(
                Level::Error,
                "broker list unreadable",
                &[("error", &e.to_string())],
            ),
        }
        targets
    }

    /// Connects the brokers the store lists and no client serves yet: the ones `hub join` added
    /// while the hub runs. Returns their names.
    pub(crate) async fn connect_new_brokers(&mut self) -> Vec<String> {
        let list = match self.s.store.brokers().await {
            Ok(list) => list,
            Err(e) => {
                self.s.diag(
                    Level::Error,
                    "broker list unreadable",
                    &[("error", &e.to_string())],
                );
                return Vec::new();
            }
        };
        let now = self.now();
        let mut added = Vec::new();
        for b in list {
            if b.name == LOCAL_BROKER || self.clients.iter().any(|(n, _)| *n == b.name) {
                continue;
            }
            let link = self.links.entry(b.name.clone()).or_default();
            link.zone = b.last_zone;
            link.since = Some(now);
            let target = Target {
                name: b.name.clone(),
                address: b.address,
                fingerprint: Some(b.fingerprint),
            };
            self.s.diag(
                Level::Info,
                "broker joined while the hub runs, connecting",
                &[("broker", &b.name)],
            );
            let handle = client::spawn(target, self.s.clone(), self.tx.clone());
            self.clients.push((b.name.clone(), handle));
            added.push(b.name);
        }
        added
    }

    async fn restore(&mut self) {
        let orders = match self.s.store.active_orders().await {
            Ok(o) => o,
            Err(e) => {
                self.s.diag(
                    Level::Error,
                    "active orders unreadable",
                    &[("error", &e.to_string())],
                );
                return;
            }
        };
        let pending = match self.s.store.pending_outbox().await {
            Ok(p) => p,
            Err(e) => {
                self.s.diag(
                    Level::Error,
                    "outbox unreadable",
                    &[("error", &e.to_string())],
                );
                Vec::new()
            }
        };
        let floor = match self.s.store.job_id_floor().await {
            Ok(f) => f,
            Err(e) => {
                self.s.diag(
                    Level::Error,
                    "job-id floor unreadable",
                    &[("error", &e.to_string())],
                );
                0
            }
        };
        let restored = orders.iter().filter_map(|o| JobIds::time_of(&o.job)).max();
        self.ids = JobIds::above(floor.max(restored.unwrap_or(0)));
        let mut broken = Vec::new();
        for o in orders {
            let mine: Vec<_> = pending.iter().filter(|e| e.job == o.job).collect();
            let entry = mine.iter().find(|e| e.kind == OutboxKind::Order);
            let stored = o
                .spec_json
                .as_deref()
                .and_then(|j| serde_json::from_str::<OrderSpec>(j).ok());
            let spec = stored.or_else(|| entry.and_then(|e| spec_of(&e.payload)));
            let unreadable = mine
                .iter()
                .any(|e| serde_json::from_str::<HubToBroker>(&e.payload).is_err());
            let stage = match (&o.broker, entry) {
                (None, _) => Stage::Selecting,
                (Some(_), Some(_)) => Stage::Sent,
                (Some(_), None) if o.last_seq > 0 => Stage::Started,
                (Some(_), None) => Stage::Accepted,
            };
            if unreadable || (o.broker.is_none() && spec.is_none()) {
                broken.push(o.job.clone());
            }
            let mut track = Track::new(o, spec, stage);
            track.cancelled = mine.iter().any(|e| e.kind == OutboxKind::Cancel);
            if let Some(broker) = &track.order.broker {
                self.s
                    .ledger()
                    .hold(track.order.job.clone(), track.gen, broker.clone());
            }
            self.tracks.insert(track.order.job.clone(), track);
        }
        for job in broken {
            self.unreadable(&job).await;
        }
    }

    /// Detaches every restored order that is not cancelled, before the first round of the
    /// reaper: an upgrade stopped the hub, which ended each `run` and `submit --wait`, so their
    /// submitters are gone or about to go, and no job is to be cancelled for that.
    async fn detach_restored(&mut self) {
        let kept: Vec<JobId> = self
            .tracks
            .iter_mut()
            .filter(|(_, t)| !t.order.detached && !t.cancelled)
            .map(|(job, t)| {
                t.order.detached = true;
                job.clone()
            })
            .collect();
        for job in kept {
            self.s.diag(
                Level::Info,
                "an upgrade restarted the hub: the job is kept as detached",
                &[("job", &job.0)],
            );
            if let Err(e) = self.s.store.detach(&job).await {
                self.store_failed(
                    "storage failed: detached order not stored, retrying",
                    &job,
                    &e,
                );
                self.detach_unstored.insert(job);
            }
        }
    }

    /// Repeats the failed writes of [`Engine::detach_restored`]; an order that ended meanwhile
    /// needs none.
    async fn store_detached(&mut self) {
        for job in std::mem::take(&mut self.detach_unstored) {
            if !self.tracks.contains_key(&job) {
                continue;
            }
            match self.s.store.detach(&job).await {
                Ok(()) => self.s.diag(
                    Level::Info,
                    "detached order stored after a failed write",
                    &[("job", &job.0)],
                ),
                Err(_) => {
                    self.detach_unstored.insert(job);
                }
            }
        }
    }

    pub(crate) async fn unreadable(&mut self, job: &JobId) {
        self.s.diag(
            Level::Error,
            "order or outbox entry in hub.db unreadable: the job is ended",
            &[("job", &job.0)],
        );
        let code = ReasonCode::Rejected(RejectReason::Other("rejected_order_unreadable".into()));
        let detail = "the order record in hub.db cannot be read".to_string();
        self.final_reject(job, code, detail).await;
    }

    async fn handle(&mut self, ev: Event) -> bool {
        match ev {
            Event::Cli(e) if matches!(e.req, CliRequest::Shutdown { .. }) => {
                if let CliRequest::Shutdown { source } = &e.req {
                    let line = lr_proto::stopped_by(source.as_ref(), None);
                    self.s.diag(Level::Info, &line, &[]);
                }
                let _ = e.reply.try_send(CliReply::Stopping);
                return false;
            }
            Event::Cli(e) => self.on_cli(*e).await,
            Event::CliClosed(conn) => {
                self.submitted.remove(&conn);
                self.watching.remove(&conn);
                for t in self.tracks.values_mut() {
                    t.watchers.retain(|(c, _, _)| *c != conn);
                }
            }
            Event::Broker(name, ev) => self.on_broker(&name, ev).await,
            Event::Turn { due, turn } => self.on_turn(due, turn).await,
            Event::Selected {
                job,
                gen,
                attempt,
                outcome,
                turn,
            } => {
                self.on_selected(&job, gen, attempt, outcome).await;
                drop(turn);
            }
            Event::MoveTarget {
                job,
                gen,
                from,
                found,
                turn,
            } => {
                self.on_move_target(&job, gen, &from, found);
                drop(turn);
            }
            Event::OrderElsewhere {
                job,
                gen,
                from,
                found,
            } => self.on_order_elsewhere(&job, gen, &from, found).await,
            Event::Tick => self.on_tick().await,
            Event::Shutdown => {
                self.s
                    .diag(Level::Info, "stopped: the IPC listener closed", &[]);
                return false;
            }
        }
        true
    }

    async fn on_tick(&mut self) {
        self.store_detached().await;
        self.reap().await;
        self.expire().await;
        self.sample_outbox().await;
        let now = self.now();
        let due: Vec<JobId> = self
            .tracks
            .iter()
            .filter(|(_, t)| {
                t.stage == Stage::Waiting
                    && t.spec.is_some()
                    && t.next_select.is_some_and(|at| at <= now)
            })
            .map(|(j, _)| j.clone())
            .collect();
        for job in due {
            self.start_selection(&job);
        }
        let answered: Vec<JobId> = self
            .tracks
            .iter()
            .filter(|(_, t)| {
                t.intake
                    .as_ref()
                    .is_some_and(|i| i.until <= now || t.stage.accepted())
            })
            .map(|(j, _)| j.clone())
            .collect();
        for job in answered {
            self.release_intake(&job, None);
        }
        if self.next_move_check <= now {
            self.next_move_check = now.plus_secs(MOVE_CHECK_S);
            self.check_moves(now);
        }
        let names: Vec<String> = self.links.keys().cloned().collect();
        for name in names {
            let Some(link) = self.links.get_mut(&name) else {
                continue;
            };
            if link.resend_at.is_some_and(|at| at <= now) {
                link.resend_at = None;
                link.sent.clear();
                link.flush_later = true;
            }
            let resume = link.resume_at.take_if(|at| *at <= now).is_some();
            if link.flush_later {
                self.flush(&name).await;
            }
            if resume {
                self.send_resume(&name);
            }
        }
    }

    async fn reap(&mut self) {
        let watched: Vec<Watched> = self
            .tracks
            .values()
            .filter(|t| !t.order.detached && !t.cancelled)
            .map(|t| Watched {
                job: t.order.job.clone(),
                pid: t.order.submitter_pid,
                start: t.order.submitter_start,
            })
            .collect();
        let now = self.now();
        let sweep = self.reaper.tick(now, &watched, self.s.inspector.as_ref());
        for job in &sweep.unknown {
            self.s.diag(
                Level::Warn,
                "submitter start time unknown: its liveness cannot be checked and the job is kept",
                &[("job", &job.0)],
            );
        }
        for job in sweep.dead {
            self.s.diag(
                Level::Info,
                "submitter is gone: its job is cancelled",
                &[("job", &job.0)],
            );
            let by = match self.tracks.get(&job) {
                Some(t) => t.owner(),
                None => continue,
            };
            let cancel = crate::cli::CancelBy {
                by: &by,
                name: "hub",
                force: false,
                code: ReasonCode::SenderGone,
                reason: Some("the sender ended"),
            };
            self.cancel_job(&job, cancel).await;
        }
    }

    /// Sends the answer a `submit` waits for: the refusal when the broker refused the order,
    /// else `Submitted`. Does nothing once the answer is sent or when none was held back.
    pub(crate) fn release_intake(&mut self, job: &JobId, refusal: Option<CliReply>) {
        let Some(intake) = self.tracks.get_mut(job).and_then(|t| t.intake.take()) else {
            return;
        };
        let answer = refusal.unwrap_or(CliReply::Submitted {
            job: job.clone(),
            warnings: intake.warnings,
        });
        if intake.reply.try_send(answer).is_err() {
            self.s
                .diag(Level::Warn, "CLI reply dropped: client not reading", &[]);
        }
    }

    pub(crate) fn notify(&mut self, job: &JobId, reply: &CliReply) {
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        let before = track.watchers.len();
        track.watchers.retain(|(_, tx, hangup)| {
            let kept = tx.try_send(reply.clone()).is_ok();
            if !kept {
                hangup.notify_one();
            }
            kept
        });
        if track.watchers.len() < before {
            self.s.overflow(
                Overflow::Watcher,
                Level::Warn,
                "slow or closed watcher dropped; the log copy holds the full output",
                &[("job", &job.0)],
            );
        }
    }

    pub(crate) async fn log_copy(&self, job: &JobId, text: &str) {
        let Some(path) = self.tracks.get(job).and_then(|t| t.log.clone()) else {
            return;
        };
        if let Err(e) = self.s.store.append_log_copy(&path, text.as_bytes()).await {
            self.store_failed("log copy not written", job, &e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::order_payload;
    use crate::select::Decision;
    use lr_abstractions::fakes::{
        FakeNetwork, FakeProcessInspector, ManualClock, MemoryFiles, MemoryHubStore, MemoryLogSink,
        MemoryMeter,
    };
    use lr_abstractions::{ActiveOrder, Peer, PeerAccess};
    use lr_core::{Endpoint, Identity, Requirements, Source};
    use lr_proto::{decode, CapabilitiesReply, RunnerCaps, WireCapabilities, WireCode};

    const BROKERS: [&str; 2] = ["lan-a", "lan-b"];

    fn order() -> OrderSpec {
        OrderSpec {
            profile: "unit".into(),
            requirements: Requirements {
                platform: None,
                timeout_s: 600,
                mem_mb: 1,
                cpu: 1,
                disk_mb: 0,
                programs: Vec::new(),
                tags: Default::default(),
                exclusive: Default::default(),
                services: Vec::new(),
                secrets: Default::default(),
                env: Default::default(),
                cache: Vec::new(),
                zones: None,
                commands: Default::default(),
                variant_gate: Default::default(),
                variant_programs: Vec::new(),
                exclusive_dir: None,
                hub_values: Vec::new(),
                scaling: None,
            },
            steps: Vec::new(),
            zone_steps: Default::default(),
            variants: Vec::new(),
            enqueued_at: Timestamp(1),
            identity: Identity {
                label: "agent".into(),
                note: None,
                os_user: "alex".into(),
                host: "laptop".into(),
                sender_pid: 1,
                sender_start: None,
                cwd: Default::default(),
                worktree_root: None,
                repo_root: None,
                project: "acme/app".into(),
                source: Source::Session,
            },
            code: WireCode::Own,
            wanted_priority: None,
            overrides: Default::default(),
            args: Vec::new(),
            bound_args: Vec::new(),
            labels: Vec::new(),
            zones_default: true,
            disk_retry: None,
            runner_stages: Vec::new(),
        }
    }

    fn runner() -> RunnerCaps {
        RunnerCaps {
            name: "r1".into(),
            online: true,
            zone: Zone::Lan,
            caps: WireCapabilities {
                bench: None,
                platforms: Default::default(),
                mem_mb: 8192,
                cpu: 8,
                disk_mb: 100_000,
                programs: Default::default(),
                program_versions: Default::default(),
                tags: Default::default(),
                max_job_timeout_s: None,
                services: Default::default(),
                machine: None,
                accept_min_mem_mb: None,
                accept_min_free_disk_mb: None,
                cache_max_mb: None,
                cache_used_mb: None,
                cache_free_mb: None,
                service_mem_mb: Default::default(),
                commands: Default::default(),
                enforcement: None,
                version: None,
                enforce_limit: false,
                programs_missing: Default::default(),
                environment: None,
                os: None,
                secrets: Default::default(),
                job_env: Default::default(),
            },
        }
    }

    struct Bench {
        engine: Engine,
        events: mpsc::Receiver<Event>,
        brokers: Vec<mpsc::Receiver<Frame>>,
        job: JobId,
    }

    impl Bench {
        async fn new() -> Bench {
            let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp(1)));
            let dialer = FakeNetwork::new(clock.clone()).dialer(Peer {
                endpoint: Endpoint::Ipc {
                    os_user: "alex".into(),
                },
                key: None,
                access: PeerAccess::Local,
            });
            let shared = Arc::new(Shared {
                clock: clock.clone(),
                store: Arc::new(MemoryHubStore::new()),
                dialer: Arc::new(dialer),
                inspector: Arc::new(FakeProcessInspector::new()),
                files: Arc::new(MemoryFiles::new()),
                profiles_dir: Default::default(),
                log: Arc::new(MemoryLogSink::new()),
                meter: Arc::new(MemoryMeter::new()),
                name: "laptop".into(),
                speeds_file: Default::default(),
                scores: Default::default(),
                reload_logging: None,
                reload_policy: None,
                ranker: Arc::new(PolicyRanker),
                pending: Pending::new(client::LOG_READ_BYTES),
                ledger: Mutex::default(),
                bus: crate::bus::new_bus(),
                next_req: AtomicU64::new(0),
                overflows: Overflows::default(),
                _released: oneshot::channel().0,
            });
            let (tx, events) = mpsc::channel(EVENT_QUEUE);
            let mut engine = Engine {
                s: shared,
                policy: HubPolicy::default(),
                links: BTreeMap::new(),
                tracks: BTreeMap::new(),
                recent: VecDeque::new(),
                submitted: BTreeMap::new(),
                watching: BTreeSet::new(),
                ids: JobIds::default(),
                reaper: Reaper::with_timing(clock.now(), Timing::default()),
                tx,
                clients: Vec::new(),
                next_outbox_sample: clock.now(),
                next_move_check: clock.now(),
                turns: Turns::default(),
                moves: Moves::default(),
                asking: None,
                detach_unstored: BTreeSet::new(),
            };
            let mut brokers = Vec::new();
            for name in BROKERS {
                let (out, sent) = mpsc::channel(16);
                let link = Link {
                    zone: Some(Zone::Lan),
                    out: Some(out),
                    ..Link::default()
                };
                engine.links.insert(name.into(), link);
                brokers.push(sent);
            }
            let job = JobId("j1-0".into());
            let active = ActiveOrder::new(job.clone(), "agent", "alex", 1, None);
            let payload = serde_json::to_string(&order_payload(&job, &order())).unwrap();
            engine
                .s
                .store
                .enqueue(active.clone(), OutboxKind::Order, payload, clock.now())
                .await
                .unwrap();
            let track = Track::new(active, Some(order()), Stage::Selecting);
            engine.tracks.insert(job.clone(), track);
            Bench {
                engine,
                events,
                brokers,
                job,
            }
        }

        async fn asked(&mut self) -> Vec<u64> {
            let event = self.events.recv().await.unwrap();
            assert!(matches!(event, Event::Turn { .. }), "expected a turn");
            self.engine.handle(event).await;
            self.queries().await
        }

        fn answer(&self, asked: &[u64], broker: &str, zone: Zone) {
            for (name, req) in BROKERS.into_iter().zip(asked) {
                let reply = CapabilitiesReply {
                    req: *req,
                    zone: Zone::Lan,
                    runners: vec![RunnerCaps { zone, ..runner() }],
                    start_now: Some(name == broker),
                    refusal: None,
                    load: None,
                    more_loads: Vec::new(),
                    leftover: None,
                    wait: None,
                };
                let pending = &self.engine.s.pending;
                pending.deliver(name, *req, BrokerToHub::CapabilitiesReply(reply));
            }
        }

        async fn queries(&mut self) -> Vec<u64> {
            let mut asked = Vec::new();
            for sent in &mut self.brokers {
                let frame = sent.recv().await.unwrap();
                match decode::<HubToBroker>(frame.as_bytes()).unwrap() {
                    HubToBroker::CapabilitiesQuery(q) => asked.push(q.req),
                    other => panic!("expected a query, got {other:?}"),
                }
            }
            asked
        }

        async fn choose(&mut self, asked: &[u64], broker: &str) -> Event {
            self.answer(asked, broker, Zone::Lan);
            let event = self.events.recv().await.unwrap();
            let Event::Selected { outcome, .. } = &event else {
                panic!("expected a decision");
            };
            let chosen = Attempt::Decided(Decision::Chosen {
                broker: broker.into(),
                in_directory: false,
            });
            assert_eq!(*outcome, Some(chosen));
            event
        }

        fn counted(&self) -> [u32; 2] {
            BROKERS.map(|b| self.engine.s.ledger().unreported(b, &[]))
        }
    }

    #[tokio::test]
    async fn a_late_choice_of_an_old_generation_does_not_touch_the_claim_of_the_new_one() {
        let mut bench = Bench::new().await;
        let job = bench.job.clone();
        bench.engine.start_selection(&job);
        let old = bench.asked().await;
        bench.engine.start_selection(&job);
        let stale = bench.choose(&old, "lan-a").await;
        assert_eq!(bench.counted(), [0, 0], "the late choice claims nothing");
        bench.engine.handle(stale).await;
        assert_eq!(bench.engine.tracks[&job].order.broker, None);
        let new = bench.asked().await;
        let current = bench.choose(&new, "lan-b").await;
        assert_eq!(bench.counted(), [0, 1]);
        bench.engine.handle(current).await;
        assert_eq!(bench.counted(), [0, 1]);
        let placed = bench.engine.tracks[&job].order.broker.as_deref();
        assert_eq!(placed, Some("lan-b"));
    }

    #[tokio::test]
    async fn the_directory_warning_follows_the_answer_of_the_order_not_a_later_poll() {
        for (own, later, expected) in [
            (Zone::Shared, Zone::Lan, true),
            (Zone::Lan, Zone::Shared, false),
        ] {
            let mut bench = Bench::new().await;
            let job = bench.job.clone();
            let (reply, _held) = mpsc::channel(1);
            let track = bench.engine.tracks.get_mut(&job).unwrap();
            let spec = track.spec.as_mut().unwrap();
            spec.requirements.exclusive_dir = Some("/work/repo".into());
            let spec = spec.clone();
            track.intake = Some(crate::track::Intake {
                reply,
                warnings: Vec::new(),
                until: Timestamp(u64::MAX),
            });
            bench.engine.start_selection(&job);
            let asked = bench.asked().await;
            bench.answer(&asked, "lan-a", own);
            let decided = bench.events.recv().await.unwrap();

            let id = JobId(String::new());
            let poll = bench
                .engine
                .choice(id, None, spec.clone(), &Default::default());
            let poll = tokio::spawn(async move { poll.survey(&spec).await });
            let asked = bench.queries().await;
            bench.answer(&asked, "lan-a", later);
            poll.await.unwrap();

            bench.engine.handle(decided).await;
            let track = &bench.engine.tracks[&job];
            assert_eq!(track.order.broker.as_deref(), Some("lan-a"));
            let warnings = &track.intake.as_ref().unwrap().warnings;
            assert_eq!(warnings.len(), usize::from(expected), "{own}: {warnings:?}");
        }
    }

    #[tokio::test]
    async fn a_choice_is_stopped_when_its_order_ends_and_claims_nothing() {
        let mut bench = Bench::new().await;
        let job = bench.job.clone();
        bench.engine.start_selection(&job);
        bench.asked().await;
        bench
            .engine
            .final_reject(&job, ReasonCode::CancelledByUser, String::new())
            .await;
        let event = bench.events.recv().await.unwrap();
        assert!(matches!(event, Event::Selected { outcome: None, .. }));
        assert_eq!(bench.counted(), [0, 0]);
    }
}

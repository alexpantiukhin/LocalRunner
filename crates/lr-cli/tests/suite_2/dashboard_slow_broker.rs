use crate::common::TempDir;
use crate::dashboard_source::needs_of_a_job;
use lr_abstractions::fakes::{channel_pair, ChannelTransport, ManualClock};
use lr_abstractions::{
    DataError, DataSource, EventStream, Frame, HistorySearch, HistoryWindow, LoadQuery, Peer,
    PeerAccess, Transport, TransportError, Verdicts,
};
use lr_cli::dashboard::{detail_of, FitRow, HubDial, HubSource, ANSWER_WITHIN};
use lr_cli::ipc_client::IpcClient;
use lr_cli::paths::Layout;
use lr_core::{Endpoint, JobId, JobState, SeenProject, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliReply, CliRequest, DashboardEvent, DashboardList, DashboardSnapshot,
    HistoryFilter, HubOrder, IpcChannel, IpcOpenReply, JobSummary, LoadReport, LoadView, PoolLoad,
    ProtocolError, ProtocolErrorCode, QueueEvent, ReadReply, ReadRequest, RunLoad, RunnerFit,
    RunnerLiveness, RunnerLoad, RunningView, StatusView, PROTOCOL_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

struct FakeHub {
    brokers: Vec<&'static str>,
    held: Mutex<BTreeMap<String, watch::Receiver<bool>>>,
    refusing: Mutex<BTreeSet<String>>,
    down: Mutex<BTreeSet<String>>,
    hiding_cards: Mutex<BTreeSet<String>>,
    asked: Mutex<Vec<(String, ReadRequest)>>,
    runs: Mutex<BTreeMap<String, u64>>,
    recorded_under: Mutex<Option<String>>,
    orders: Mutex<Vec<HubOrder>>,
    projects: Mutex<Vec<SeenProject>>,
    open: watch::Sender<usize>,
    events: broadcast::Sender<DashboardEvent>,
}

impl FakeHub {
    fn new(brokers: &[&'static str]) -> Arc<FakeHub> {
        Arc::new(FakeHub {
            brokers: brokers.to_vec(),
            held: Mutex::default(),
            refusing: Mutex::default(),
            down: Mutex::default(),
            hiding_cards: Mutex::default(),
            asked: Mutex::default(),
            runs: Mutex::default(),
            recorded_under: Mutex::default(),
            orders: Mutex::default(),
            projects: Mutex::default(),
            open: watch::channel(0).0,
            events: broadcast::channel(16).0,
        })
    }

    fn hold(&self, broker: &str) -> watch::Sender<bool> {
        let (open, gate) = watch::channel(false);
        self.held.lock().unwrap().insert(broker.into(), gate);
        open
    }

    fn asked_of(&self, broker: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|(b, _)| b == broker).count()
    }

    async fn reply(&self, req: CliRequest) -> CliReply {
        let read = match req {
            CliRequest::Brokers => {
                return CliReply::Brokers {
                    brokers: self
                        .brokers
                        .iter()
                        .map(|b| BrokerStatus {
                            available: !self.down.lock().unwrap().contains(*b),
                            ..broker(b)
                        })
                        .collect(),
                }
            }
            CliRequest::Orders => {
                return CliReply::Orders {
                    orders: self.orders.lock().unwrap().clone(),
                    truncated: false,
                }
            }
            CliRequest::Events => return CliReply::Watching,
            CliRequest::Projects => {
                return CliReply::Projects {
                    projects: self.projects.lock().unwrap().clone(),
                }
            }
            CliRequest::Read(read) => read,
            other => panic!("unexpected request {other:?}"),
        };
        let name = read.broker.unwrap();
        self.asked
            .lock()
            .unwrap()
            .push((name.clone(), read.request.clone()));
        let platform = match &read.request {
            ReadRequest::Fits { needs } => needs.requirements.platform.as_deref(),
            _ => None,
        };
        let on_platform = format!("{name}/{}", platform.unwrap_or_default());
        let gate = {
            let held = self.held.lock().unwrap();
            held.get(&name).or_else(|| held.get(&on_platform)).cloned()
        };
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|open| *open).await;
        }
        let no_card = matches!(read.request, ReadRequest::HistoryShow { .. })
            && self.hiding_cards.lock().unwrap().contains(&name);
        let refuses = |key: &String| self.refusing.lock().unwrap().contains(key);
        if no_card || refuses(&name) || refuses(&on_platform) {
            return CliReply::Error(ProtocolError {
                code: ProtocolErrorCode::Unavailable,
                message: format!("broker {name} did not answer"),
                supported: None,
            });
        }
        let runs = self.runs.lock().unwrap().get(&name).copied();
        let mut reply = match (&read.request, runs) {
            (ReadRequest::HistoryDetails(filter), Some(runs)) => long_history(&name, runs, filter),
            _ => answer(&name, &read.request),
        };
        if let (
            ReadRequest::HistoryDetails(filter),
            ReadReply::Details {
                jobs,
                total,
                selected,
                ..
            },
        ) = (&read.request, &mut reply)
        {
            if filter.search.is_some() || filter.jobs.is_some() {
                let search = filter.search.as_ref();
                jobs.retain(|d| search.is_none_or(|s| s.matches(&d.into())));
                let listed = filter.jobs.as_ref();
                jobs.retain(|d| listed.is_none_or(|ids| ids.contains(&d.summary.job)));
                *total = Some(jobs.len() as u64);
                *selected = true;
            }
        }
        if let (
            Some(recorded),
            ReadRequest::HistoryDetails(filter),
            ReadReply::Details { jobs, total, .. },
        ) = (
            self.recorded_under.lock().unwrap().clone(),
            &read.request,
            &mut reply,
        ) {
            jobs.iter_mut()
                .for_each(|d| d.summary.project = Some(recorded.clone()));
            jobs.retain(|_| filter.project.as_ref() == Some(&recorded));
            *total = Some(jobs.len() as u64);
        }
        CliReply::Read {
            broker: name,
            reply,
        }
    }
}

struct HangsUp(ChannelTransport);

#[async_trait::async_trait]
impl Transport for HangsUp {
    fn peer(&self) -> &Peer {
        self.0.peer()
    }

    async fn send(&self, frame: Frame) -> Result<(), TransportError> {
        self.0.send(frame).await
    }

    async fn recv(&self) -> Result<Frame, TransportError> {
        self.0.recv().await
    }

    async fn close(&self) {
        self.0.close().await;
    }
}

impl Drop for HangsUp {
    fn drop(&mut self) {
        self.0.faults().disconnect();
    }
}

struct Dial(Arc<FakeHub>);

#[async_trait::async_trait]
impl HubDial for Dial {
    async fn open(&self) -> Result<IpcClient, String> {
        let peer = || Peer {
            endpoint: Endpoint::Ipc {
                os_user: "alex".into(),
            },
            key: None,
            access: PeerAccess::Local,
        };
        let clock = Arc::new(ManualClock::new(Timestamp(0)));
        let (cli, server) = channel_pair(clock, peer(), peer());
        let (hub, server) = (self.0.clone(), Arc::new(server));
        hub.open.send_modify(|open| *open += 1);
        tokio::spawn(async move {
            let _hello = server.recv().await.expect("hello");
            let ready = IpcOpenReply::Ready {
                version: PROTOCOL_VERSION,
            };
            server.send(Frame::json(&ready).unwrap()).await.unwrap();
            while let Ok(frame) = server.recv().await {
                let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
                let watching = matches!(req, CliRequest::Events);
                let mut events = hub.events.subscribe();
                let (hub, server) = (hub.clone(), server.clone());
                tokio::spawn(async move {
                    let reply = hub.reply(req).await;
                    let _ = server.send(Frame::json(&reply).unwrap()).await;
                    if !watching {
                        return;
                    }
                    while let Ok(event) = events.recv().await {
                        let _ = server
                            .send(Frame::json(&CliReply::Event(event)).unwrap())
                            .await;
                    }
                });
            }
            hub.open.send_modify(|open| *open -= 1);
        });
        IpcClient::open(Box::new(HangsUp(cli)), IpcChannel::Cli).await
    }
}

fn broker(name: &str) -> BrokerStatus {
    BrokerStatus {
        name: name.into(),
        zone: Some(Zone::Lan),
        available: true,
        outbox: 0,
        since: None,
        version: None,
    }
}

fn summary(job: String, state: JobState) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job),
        client_label: "laptop".into(),
        state,
        platform: None,
        runner: None,
        queued_at: Timestamp(1_700_000_000_000),
        started_at: None,
        finished_at: state.is_final().then_some(Timestamp(1_700_000_001_000)),
        exit_code: None,
        reason: None,
        project: Some("acme/app".into()),
        label: Some("agent".into()),
        profile: Some("unit".into()),
        source: None,
        note: None,
        cwd: None,
        timeout_s: None,
        github_run_url: None,
        peak_mem_mb: None,
        peak_disk_mb: None,
        cpu_held: None,
        labels: Vec::new(),
        cancelled_by: None,
    }
}

fn long_history(name: &str, runs: u64, filter: &HistoryFilter) -> ReadReply {
    let from = filter.offset.unwrap_or(0);
    let to = runs.min(from + filter.limit.unwrap_or(runs));
    let run = |i: u64| {
        let mut run = summary(format!("done-{name}-{i:02}"), JobState::Passed);
        run.finished_at = Some(Timestamp(1_700_000_900_000 - i * 1_000));
        detail_of(run, Vec::new(), None)
    };
    ReadReply::Details {
        jobs: (from..to).map(run).collect(),
        next: None,
        total: Some(runs),
        moved: Some(0),
        selected: false,
    }
}

fn answer(name: &str, request: &ReadRequest) -> ReadReply {
    match request {
        ReadRequest::Status(_) => ReadReply::Status(Box::new(StatusView {
            slots: Vec::new(),
            waiting_slots: Vec::new(),
            running: vec![RunningView {
                summary: summary(format!("run-{name}"), JobState::Running),
                steps: Vec::new(),
                last_lines: Vec::new(),
                last_output_ago_ms: None,
                requested: None,
                needs: None,
            }],
            queue: Vec::new(),
            recent: Vec::new(),
            pool: PoolLoad {
                used_mem_mb: 512,
                total_mem_mb: 4096,
                used_cpu: 1,
                total_cpu: 4,
            },
            next: None,
            queue_total: Some(0),
        })),
        ReadRequest::Runners => ReadReply::Runners {
            runners: vec![serde_json::from_value(serde_json::json!({
                "name": format!("r-{name}"), "online": true, "last_seen": null,
                "caps": {"platforms": ["linux"], "mem_mb": 2048, "cpu": 2, "disk_mb": 1024,
                    "programs": [], "tags": [], "services": {}},
                "free_mem_mb": 1024, "free_cpu": 1, "held_tags": [], "services": [], "unmet": []
            }))
            .unwrap()],
            pools: vec![],
        },
        ReadRequest::HistoryDetails(_) => ReadReply::Details {
            jobs: vec![detail_of(
                summary(format!("done-{name}"), JobState::Passed),
                Vec::new(),
                None,
            )],
            next: None,
            total: Some(1),
            moved: Some(0),
            selected: false,
        },
        ReadRequest::History(_) => ReadReply::History {
            jobs: Vec::new(),
            next: None,
            total: Some(0),
            moved: Some(0),
            selected: false,
        },
        ReadRequest::Load(_) => ReadReply::Load(Box::new(LoadView {
            own_only: None,
            others: None,
            now: Timestamp(11_000),
            since: Timestamp(1_000),
            truncated: false,
            all: RunLoad::default(),
            runners: vec![RunnerLoad {
                runner: format!("r-{name}"),
                mem_mb: 2048,
                cpu: 2,
                load: RunLoad::default(),
                fits: None,
            }],
            clients: Vec::new(),
            rejected: None,
            pool: None,
        })),
        ReadRequest::Explain { job, .. } if job.0 == format!("run-{name}") => ReadReply::Explain {
            job: job.clone(),
            text: "runs".into(),
            detail: None,
            fits: Some(vec![RunnerFit {
                runner: format!("r-{name}"),
                fits: true,
                reasons: Vec::new(),
                state: RunnerLiveness::Online,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            }]),
            wait: None,
        },
        ReadRequest::HistoryShow { job, .. } if job.0 == format!("run-{name}") => {
            let mut detail = detail_of(summary(job.0.clone(), JobState::Running), Vec::new(), None);
            detail.needs = Some(needs_of_a_job());
            ReadReply::Job(Box::new(detail))
        }
        ReadRequest::Fits { needs } => {
            let apple = |p: &&String| ["ios", "macos"].contains(&p.as_str());
            let platform = needs.requirements.platform.as_ref().filter(apple);
            let reasons = platform.map_or_else(Vec::new, |p| {
                vec!["the runner is small".into(), format!("no {p} here")]
            });
            ReadReply::Fits {
                fits: vec![RunnerFit {
                    runner: format!("r-{name}"),
                    fits: reasons.is_empty(),
                    reasons,
                    state: RunnerLiveness::Online,
                    unmanaged: false,
                    speed_milli: None,
                    timeout_s: None,
                    cpu: None,
                }],
            }
        }
        _ => ReadReply::NotFound {
            what: "nothing".into(),
        },
    }
}

fn source(hub: &Arc<FakeHub>, dir: &TempDir) -> HubSource {
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    HubSource::with_dial(layout, Arc::new(Dial(hub.clone())))
}

async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("{what} waited for the broker that does not answer"))
}

fn page(search: HistorySearch) -> HistoryWindow {
    HistoryWindow {
        offset: 0,
        limit: Some(20),
        search,
    }
}

async fn snap(source: &HubSource, search: HistorySearch) -> (DashboardSnapshot, Duration) {
    let start = Instant::now();
    let snap = within("the snapshot", source.snapshot_page(page(search)))
        .await
        .expect("a snapshot");
    (snap, start.elapsed())
}

async fn report(source: &HubSource) -> (LoadReport, Duration) {
    let start = Instant::now();
    let query = LoadQuery {
        period_s: 3600,
        ..LoadQuery::default()
    };
    let report = within("the statistics", source.load(query))
        .await
        .expect("a report");
    (serde_json::from_value(report).unwrap(), start.elapsed())
}

fn ids(snap: &DashboardSnapshot, history: bool) -> Vec<(String, bool)> {
    let mut ids: Vec<(String, bool)> = snap
        .jobs
        .iter()
        .filter(|j| (j.list == DashboardList::History) == history)
        .map(|j| (j.detail.summary.job.0.clone(), j.stale))
        .collect();
    ids.sort();
    ids
}

fn fresh(ids: &[&str]) -> Vec<(String, bool)> {
    ids.iter().map(|id| (id.to_string(), false)).collect()
}

fn awaited(list: &[lr_proto::SilentBroker]) -> Vec<(&str, bool)> {
    list.iter()
        .map(|s| (s.broker.as_str(), s.pending))
        .collect()
}

async fn late(events: &mut Box<dyn EventStream<DashboardEvent>>) -> String {
    let event = within("the event stream", events.next())
        .await
        .expect("an event");
    assert_eq!(event.event, QueueEvent::Unknown);
    event.broker
}

fn text(text: &str) -> HistorySearch {
    HistorySearch {
        text: Some(text.into()),
        ..HistorySearch::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_view_shows_the_brokers_that_answered_and_names_the_silent_one() {
    let dir = TempDir::new("slow-broker");
    let hub = FakeHub::new(&["office", "home", "vps"]);
    let source = source(&hub, &dir);
    let _office = hub.hold("office");
    let _vps = hub.hold("vps");

    let (first, took) = snap(&source, HistorySearch::default()).await;
    assert_eq!(took, ANSWER_WITHIN, "two silent brokers cost one wait");
    assert_eq!(ids(&first, false), fresh(&["run-home"]));
    assert_eq!(ids(&first, true), fresh(&["done-home"]));
    let silent = [("office", true), ("vps", true)];
    assert_eq!(awaited(&first.queue_silent), silent);
    assert_eq!(awaited(&first.history_silent), silent);
    let paging = first.history_page.expect("the page of those that answered");
    assert_eq!((paging.total, paging.partial), (1, true));
    let machine = |name: &str| first.runners.iter().find(|r| r.broker == name).unwrap();
    assert_eq!(
        (machine("home").stale, machine("home").pending),
        (false, false)
    );
    assert_eq!(
        (machine("office").stale, machine("office").pending),
        (true, true)
    );

    for search in [text("done"), text("office"), HistorySearch::default()] {
        let (next, took) = snap(&source, search).await;
        assert_eq!(
            took,
            Duration::ZERO,
            "a broker known to be silent is not awaited"
        );
        assert_eq!(awaited(&next.history_silent), silent);
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_is_announced_once_and_the_next_view_carries_it() {
    let dir = TempDir::new("slow-broker-late");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    snap(&source, text("done")).await;

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    assert_eq!(
        late(&mut events).await,
        "office",
        "its queue and its history"
    );
    let asked = hub.asked_of("office");
    let (next, took) = snap(&source, text("done")).await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(ids(&next, false), fresh(&["run-home", "run-office"]));
    assert_eq!(ids(&next, true), fresh(&["done-home", "done-office"]));
    assert!(next.queue_silent.is_empty() && next.history_silent.is_empty());
    let paging = next.history_page.unwrap();
    assert_eq!((paging.total, paging.partial), (2, false));
    assert_eq!(
        hub.asked_of("office"),
        asked,
        "the answer that came late is shown, not asked for again"
    );
    let quiet = tokio::time::timeout(Duration::from_secs(60), events.next()).await;
    assert!(quiet.is_err(), "no more events: {quiet:?}");
}

#[tokio::test(start_paused = true)]
async fn an_answer_counts_as_current_for_ten_seconds_and_is_marked_old_after_them() {
    let dir = TempDir::new("slow-broker-old");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let start = Instant::now();
    let (first, took) = snap(&source, HistorySearch::default()).await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(ids(&first, false), fresh(&["run-home", "run-office"]));

    let _office = hub.hold("office");
    for passed in [ANSWER_WITHIN, Duration::from_secs(9)] {
        let (next, _) = snap(&source, HistorySearch::default()).await;
        assert_eq!(start.elapsed(), passed);
        assert_eq!(ids(&next, false), fresh(&["run-home", "run-office"]));
        assert_eq!(ids(&next, true), fresh(&["done-home", "done-office"]));
        let paging = next.history_page.unwrap();
        assert_eq!((paging.total, paging.partial), (2, false));
        assert!(next.queue_silent.is_empty() && next.history_silent.is_empty());
        let office = next.runners.iter().find(|r| r.broker == "office").unwrap();
        assert!(!office.stale && !office.pending && !office.runners.is_empty());
        tokio::time::advance(Duration::from_secs(9) - start.elapsed()).await;
    }

    tokio::time::advance(Duration::from_secs(1)).await;
    let (next, _) = snap(&source, HistorySearch::default()).await;
    let old = |id: &str| (id.to_string(), true);
    let now = |id: &str| (id.to_string(), false);
    assert_eq!(ids(&next, false), [now("run-home"), old("run-office")]);
    assert_eq!(ids(&next, true), [now("done-home"), old("done-office")]);
    let paging = next.history_page.unwrap();
    assert_eq!((paging.total, paging.partial), (1, true));
    assert_eq!(awaited(&next.queue_silent), [("office", true)]);
    assert_eq!(awaited(&next.history_silent), [("office", true)]);
    let office = next.runners.iter().find(|r| r.broker == "office").unwrap();
    assert!(office.stale && office.pending && !office.runners.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_order_newer_than_the_answer_that_still_counts_is_shown_from_the_hub() {
    let dir = TempDir::new("slow-broker-newer-order");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    snap(&source, HistorySearch::default()).await;
    let _office = hub.hold("office");
    hub.orders.lock().unwrap().extend(
        [
            ("run-office", JobState::Running, "office"),
            ("new-office", JobState::Queued, "office"),
            ("gone-home", JobState::Queued, "home"),
        ]
        .map(|(job, state, broker)| HubOrder {
            summary: summary(job.into(), state),
            broker: Some(broker.into()),
            outbox: false,
            log: None,
        }),
    );
    let (next, _) = snap(&source, HistorySearch::default()).await;
    assert_eq!(
        ids(&next, false),
        fresh(&["new-office", "run-home", "run-office"]),
        "home answered this view, so its answer is the newer one"
    );
}

#[tokio::test(start_paused = true)]
async fn statistics_and_verdicts_of_a_recent_answer_are_not_awaited() {
    let dir = TempDir::new("slow-broker-recent");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    report(&source).await;
    verdicts(&source, "run-home").await;
    let _office = hub.hold("office");
    let (load, _) = report(&source).await;
    assert_eq!(load.brokers.len(), 2);
    assert!(load.pending.is_empty(), "{:?}", load.pending);
    assert!(load.stale.is_empty(), "{:?}", load.stale);
    let (told, _) = verdicts(&source, "run-home").await;
    assert_eq!(judges(&told).unwrap().len(), 2);
    assert!(told.pending.is_empty(), "{:?}", told.pending);

    tokio::time::advance(Duration::from_secs(10)).await;
    let (old, _) = report(&source).await;
    assert_eq!(old.pending, ["office"]);
    assert_eq!(old.stale, ["office"]);
    assert_eq!(
        (old.brokers, old.runners),
        (load.brokers, load.runners),
        "the figures of the older answer stay"
    );
    assert!(old.without_load.is_empty(), "{:?}", old.without_load);
    assert_eq!(verdicts(&source, "run-home").await.0.pending, ["office"]);
}

#[tokio::test(start_paused = true)]
async fn the_figures_of_a_broker_that_fails_or_goes_away_stay_as_old_ones() {
    let dir = TempDir::new("slow-broker-gone");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let (load, _) = report(&source).await;
    let same = |old: LoadReport, why: &str| {
        assert_eq!(
            (old.stale, old.without_load, old.pending),
            (vec!["office".into()], vec!["office".into()], Vec::new()),
            "{why}"
        );
        assert_eq!(old.brokers, load.brokers, "{why}");
        assert_eq!(old.runners, load.runners, "{why}");
    };
    hub.refusing.lock().unwrap().insert("office".into());
    same(report(&source).await.0, "its request fails");
    same(report(&source).await.0, "and fails again");
    hub.down.lock().unwrap().insert("office".into());
    let asked = hub.asked_of("office");
    same(report(&source).await.0, "the hub has no connection to it");
    assert_eq!(hub.asked_of("office"), asked, "it is not asked");

    hub.down.lock().unwrap().clear();
    hub.refusing.lock().unwrap().clear();
    let (back, _) = report(&source).await;
    assert!(back.stale.is_empty() && back.without_load.is_empty());

    hub.down.lock().unwrap().insert("home".into());
    let other = LoadQuery {
        period_s: 60,
        ..LoadQuery::default()
    };
    let unseen = within("the statistics", source.load(other)).await.unwrap();
    let unseen: LoadReport = serde_json::from_value(unseen).unwrap();
    assert_eq!(unseen.without_load, ["home"]);
    assert!(unseen.stale.is_empty(), "nothing is known of this period");
    assert_eq!(unseen.brokers.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_history_that_an_event_outdated_stands_while_it_is_read_again() {
    let dir = TempDir::new("slow-broker-outdated");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    let (first, _) = snap(&source, text("done")).await;
    assert_eq!(awaited(&first.history_silent), [("office", true)]);
    let changed = DashboardEvent {
        broker: "office".into(),
        event: QueueEvent::RunnerOnline { name: "r".into() },
    };
    hub.events.send(changed.clone()).unwrap();
    assert_eq!(within("the event", events.next()).await, Some(changed));

    office.send(true).unwrap();
    late(&mut events).await;
    late(&mut events).await;
    let _office = hub.hold("office");
    for _ in 0..2 {
        let (next, _) = snap(&source, text("done")).await;
        assert_eq!(ids(&next, true), fresh(&["done-home", "done-office"]));
        assert!(next.history_silent.is_empty(), "{:?}", next.history_silent);
        let paging = next.history_page.unwrap();
        assert_eq!((paging.total, paging.partial), (2, false));
    }
}

#[tokio::test(start_paused = true)]
async fn a_search_is_never_answered_with_the_answer_to_another() {
    let dir = TempDir::new("slow-broker-searches");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let (first, _) = snap(&source, text("done-office")).await;
    assert_eq!(ids(&first, true), fresh(&["done-office"]));
    let _gates = (hub.hold("office"), hub.hold("home"));
    let (other, _) = snap(&source, text("done-home")).await;
    assert!(ids(&other, true).is_empty(), "{:?}", ids(&other, true));
    assert_eq!(
        awaited(&other.history_silent),
        [("office", true), ("home", true)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_broker_that_fails_late_is_named_with_the_reason_and_not_asked_in_a_loop() {
    let dir = TempDir::new("slow-broker-fails");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    hub.refusing.lock().unwrap().insert("office".into());
    snap(&source, HistorySearch::default()).await;
    office.send(true).unwrap();
    late(&mut events).await;
    late(&mut events).await;

    let asked = hub.asked_of("office");
    let (next, took) = snap(&source, HistorySearch::default()).await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(awaited(&next.history_silent), [("office", false)]);
    assert!(next.history_silent[0].note.contains("did not answer"));
    assert_eq!(
        hub.asked_of("office"),
        asked,
        "the failure is told, not retried"
    );

    hub.refusing.lock().unwrap().clear();
    let changed = DashboardEvent {
        broker: "office".into(),
        event: QueueEvent::RunnerOnline { name: "r".into() },
    };
    hub.events.send(changed.clone()).unwrap();
    assert_eq!(within("the event", events.next()).await, Some(changed));
    snap(&source, HistorySearch::default()).await;
    late(&mut events).await;
    late(&mut events).await;
    let (last, _) = snap(&source, HistorySearch::default()).await;
    assert!(last.queue_silent.is_empty() && last.history_silent.is_empty());
    assert_eq!(ids(&last, false), fresh(&["run-home", "run-office"]));
}

#[tokio::test(start_paused = true)]
async fn the_statistics_leave_out_and_name_a_broker_that_has_not_answered() {
    let dir = TempDir::new("slow-broker-load");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    let names =
        |r: &LoadReport| -> Vec<String> { r.brokers.iter().map(|b| b.name.clone()).collect() };
    let (first, took) = report(&source).await;
    assert_eq!(took, ANSWER_WITHIN);
    assert_eq!(names(&first), ["home"]);
    assert_eq!(first.pending, ["office"]);
    assert!(first.without_load.is_empty(), "{:?}", first.without_load);
    assert!(first.stale.is_empty(), "{:?}", first.stale);

    let (_, took) = report(&source).await;
    assert_eq!(took, Duration::ZERO);
    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    let (last, _) = report(&source).await;
    assert_eq!(names(&last), ["office", "home"]);
    let runners: Vec<&str> = last.runners.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(runners, ["r-office", "r-home"]);
    assert!(last.pending.is_empty());
}

async fn verdicts(source: &HubSource, job: &str) -> (Verdicts<FitRow>, Duration) {
    let start = Instant::now();
    let told = within("the verdicts", source.explain(&JobId(job.into())))
        .await
        .expect("the job is known");
    (told, start.elapsed())
}

fn judges(told: &Verdicts<FitRow>) -> Option<Vec<(&str, &str)>> {
    let rows = told.fits.as_ref()?.iter();
    Some(
        rows.map(|r| (r.broker.as_str(), r.fit.runner.as_str()))
            .collect(),
    )
}

#[tokio::test(start_paused = true)]
async fn the_verdicts_on_a_job_name_an_awaited_broker_and_take_its_late_answer() {
    let dir = TempDir::new("slow-broker-explain");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    let (first, took) = verdicts(&source, "run-home").await;
    assert_eq!(took, ANSWER_WITHIN);
    assert_eq!(judges(&first), Some(vec![("home", "r-home")]));
    assert_eq!(first.pending, ["office"]);

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    let (last, took) = verdicts(&source, "run-home").await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(
        judges(&last),
        Some(vec![("office", "r-office"), ("home", "r-home")])
    );
    assert!(last.pending.is_empty() && last.unanswered.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_verdicts_wait_for_the_broker_that_has_the_job_without_holding_the_card() {
    let dir = TempDir::new("slow-broker-holder");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    let (first, took) = verdicts(&source, "run-office").await;
    assert_eq!(took, ANSWER_WITHIN);
    assert_eq!(judges(&first), None);
    assert_eq!(first.pending, ["office"]);

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    let (last, _) = verdicts(&source, "run-office").await;
    assert_eq!(
        judges(&last),
        Some(vec![("office", "r-office"), ("home", "r-home")])
    );
    assert!(last.pending.is_empty());
    let unknown = source.explain(&JobId("nowhere".into())).await;
    assert_eq!(unknown, Err(DataError::NotFound));
}

#[tokio::test(start_paused = true)]
async fn the_verdicts_name_a_broker_that_gave_no_answer() {
    let dir = TempDir::new("slow-broker-verdict-fails");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    hub.refusing.lock().unwrap().insert("office".into());
    let (told, _) = verdicts(&source, "run-home").await;
    assert_eq!(judges(&told), Some(vec![("home", "r-home")]));
    assert_eq!(told.unanswered, ["office"]);
    assert!(told.pending.is_empty());
}

const PROFILES: &str = r#"
[profile.unit]
zones = ["local", "lan"]
command = "cargo test {ref}"
timeout_s = 60

[profile.unit.args.ref]

[profile.apple]
zones = ["local"]
platforms = ["ios", "macos"]
command = "xcodebuild"
timeout_s = 60
mem_mb = 64
cpu = 1

[profile.multi]
zones = ["local"]
platforms = ["linux", "macos"]
command = "make"
timeout_s = 60
mem_mb = 64
cpu = 1
"#;

/// The project `o/r` with [`PROFILES`], which the hub has seen.
fn seen_project(hub: &FakeHub, dir: &TempDir) {
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join(".localrunner")).unwrap();
    std::fs::write(root.join(".localrunner").join("profiles.toml"), PROFILES).unwrap();
    hub.projects.lock().unwrap().push(SeenProject {
        project: "o/r".into(),
        root: root.display().to_string(),
        seen_at: Timestamp(1),
    });
}

async fn of_profile(source: &HubSource, profile: &str) -> (Verdicts<FitRow>, Duration) {
    let start = Instant::now();
    let told = within("the verdicts", source.profile_fits("o/r", profile))
        .await
        .expect("the profile is known");
    (told, start.elapsed())
}

#[tokio::test(start_paused = true)]
async fn the_page_of_the_profiles_asks_no_broker() {
    let dir = TempDir::new("slow-broker-profiles");
    let hub = FakeHub::new(&["office"]);
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    let _office = hub.hold("office");
    let page = within("the page", source.profiles(None))
        .await
        .expect("a page");
    let unit = &page["rows"][2];
    assert_eq!(unit["name"], "unit", "{page}");
    assert_eq!(unit["commands"][0]["variant"], "common", "{page}");
    assert_eq!(
        unit["commands"][0]["steps"][0]["command"], "cargo test {ref}",
        "{page}"
    );
    assert_eq!(unit["args"][0]["name"], "ref", "{page}");
    let asked: Vec<&str> = unit["requested"]
        .as_array()
        .unwrap_or_else(|| panic!("no requested: {page}"))
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert_eq!(asked, ["timeout_s", "mem_mb", "cpu", "zones"], "{page}");
    assert_eq!(unit["requested"][0]["value"], "60 (repository)");
    assert_eq!(unit["requested"][1]["value"], "given by the run (--mem)");
    assert!(unit.get("fits").is_none(), "{page}");
    assert_eq!(hub.asked_of("office"), 0);
}

#[tokio::test(start_paused = true)]
async fn the_verdicts_on_a_profile_need_no_argument_and_take_a_late_answer() {
    let dir = TempDir::new("slow-broker-profile-fits");
    let hub = FakeHub::new(&["office", "vps", "home", "gone"]);
    hub.down.lock().unwrap().insert("gone".into());
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let (office, vps) = (hub.hold("office"), hub.hold("vps"));
    let (first, took) = of_profile(&source, "unit").await;
    assert_eq!(took, ANSWER_WITHIN, "the brokers are asked at once");
    assert_eq!(judges(&first), Some(vec![("home", "r-home")]));
    assert_eq!(first.pending, ["office", "vps"]);
    assert_eq!(first.unanswered, ["gone"]);
    let note = first.note.expect("the run brings values");
    assert!(note.contains("--mem") && note.contains("--cpu"), "{note}");
    assert!(!note.contains("--timeout"), "{note}");

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    vps.send(true).unwrap();
    assert_eq!(late(&mut events).await, "vps");
    let (last, took) = of_profile(&source, "unit").await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(
        judges(&last),
        Some(vec![
            ("office", "r-office"),
            ("vps", "r-vps"),
            ("home", "r-home")
        ])
    );
    assert!(last.pending.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_profile_of_several_platforms_is_judged_for_each_of_them() {
    let dir = TempDir::new("slow-broker-profile-platforms");
    let hub = FakeHub::new(&["home"]);
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    let (told, _) = of_profile(&source, "multi").await;
    assert_eq!(judges(&told), Some(vec![("home", "r-home")]));
    assert_eq!(told.note, None);
    let fit = &told.fits.as_ref().unwrap()[0].fit;
    assert!(fit.fits && fit.reasons.is_empty(), "{fit:?}");
    let (told, _) = of_profile(&source, "apple").await;
    let fit = &told.fits.as_ref().unwrap()[0].fit;
    assert!(!fit.fits);
    assert_eq!(
        fit.reasons,
        [
            "the runner is small",
            "on ios: no ios here",
            "on macos: no macos here"
        ]
    );
    let asked = hub.asked.lock().unwrap();
    let mut platforms: Vec<_> = asked
        .iter()
        .filter_map(|(_, r)| match r {
            ReadRequest::Fits { needs } => needs.requirements.platform.clone(),
            _ => None,
        })
        .collect();
    platforms.sort();
    assert_eq!(platforms, ["ios", "linux", "macos", "macos"]);
}

#[tokio::test(start_paused = true)]
async fn the_answers_of_a_broker_are_shown_while_one_platform_is_awaited() {
    let dir = TempDir::new("slow-broker-platform-late");
    let hub = FakeHub::new(&["home"]);
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let macos = hub.hold("home/macos");
    let (told, _) = of_profile(&source, "multi").await;
    assert_eq!(judges(&told), Some(vec![("home", "r-home")]));
    assert!(told.fits.as_ref().unwrap()[0].fit.fits, "linux is enough");
    assert_eq!(told.pending, ["home"]);

    let (told, _) = of_profile(&source, "apple").await;
    let fit = &told.fits.as_ref().unwrap()[0].fit;
    assert!(!fit.fits);
    assert_eq!(
        fit.reasons,
        [
            "on ios: the runner is small",
            "on ios: no ios here",
            "on macos: no answer yet"
        ]
    );
    assert_eq!(told.pending, ["home"]);

    macos.send(true).unwrap();
    assert_eq!(late(&mut events).await, "home");
    assert_eq!(late(&mut events).await, "home");
    let (told, _) = of_profile(&source, "apple").await;
    let fit = &told.fits.as_ref().unwrap()[0].fit;
    assert_eq!(
        fit.reasons,
        [
            "the runner is small",
            "on ios: no ios here",
            "on macos: no macos here"
        ]
    );
    assert!(told.pending.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failed_platform_hides_neither_the_answers_nor_the_awaited_one() {
    let dir = TempDir::new("slow-broker-platform-fails");
    let hub = FakeHub::new(&["home"]);
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    hub.refusing.lock().unwrap().insert("home/ios".into());
    let (told, _) = of_profile(&source, "apple").await;
    let fit = &told.fits.as_ref().unwrap()[0].fit;
    assert!(!fit.fits);
    assert_eq!(
        fit.reasons,
        [
            "on macos: the runner is small",
            "on macos: no macos here",
            "on ios: the broker did not answer"
        ]
    );
    assert_eq!(told.unanswered, ["home"]);

    let _macos = hub.hold("home/macos");
    let source = self::source(&hub, &dir);
    let (told, _) = of_profile(&source, "apple").await;
    assert_eq!(told.fits, None);
    assert_eq!(told.pending, ["home"], "the answer is still awaited");
    assert!(told.unanswered.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unknown_profile_has_no_verdicts() {
    let dir = TempDir::new("slow-broker-profile-unknown");
    let hub = FakeHub::new(&["home"]);
    seen_project(&hub, &dir);
    let source = source(&hub, &dir);
    let told = source.profile_fits("o/r", "nothing").await;
    assert_eq!(told, Err(DataError::NotFound));
    let told = source.profile_fits("o/other", "unit").await;
    assert_eq!(told, Err(DataError::NotFound));
    assert_eq!(hub.asked_of("home"), 0);
}

async fn runs_of(source: &HubSource, project: &str) -> DashboardSnapshot {
    let runs = source.profile_runs(project, "unit", 0, Some(20));
    within("the runs of the profile", runs)
        .await
        .expect("the runs")
}

#[tokio::test(start_paused = true)]
async fn the_runs_of_a_profile_take_a_late_broker_and_ask_for_nothing_else() {
    let dir = TempDir::new("slow-broker-profile-runs");
    let hub = FakeHub::new(&["office", "home", "gone"]);
    hub.down.lock().unwrap().insert("gone".into());
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let office = hub.hold("office");
    let first = runs_of(&source, "acme/app").await;
    assert_eq!(ids(&first, true), fresh(&["done-home"]));
    assert!(ids(&first, false).is_empty(), "no live job is carried");
    assert_eq!(
        awaited(&first.history_silent),
        [("gone", false), ("office", true)]
    );
    assert!(first.history_page.expect("paging").partial);

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    let last = runs_of(&source, "acme/app").await;
    assert_eq!(ids(&last, true), fresh(&["done-home", "done-office"]));
    assert_eq!(awaited(&last.history_silent), [("gone", false)]);
    let asked = hub.asked.lock().unwrap();
    for (broker, request) in asked.iter() {
        assert!(
            matches!(request, ReadRequest::HistoryDetails(_)),
            "{broker}: {request:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_runs_of_a_project_without_origin_are_asked_by_the_name_of_its_folder() {
    let dir = TempDir::new("slow-broker-profile-folder");
    let hub = FakeHub::new(&["home"]);
    *hub.recorded_under.lock().unwrap() = Some("tool".into());
    let source = source(&hub, &dir);
    let folder = dir.path().join("tool").display().to_string();
    let other = runs_of(&source, "acme/app").await;
    assert!(ids(&other, true).is_empty());
    let found = runs_of(&source, &folder).await;
    assert_eq!(ids(&found, true), fresh(&["done-home"]));
    let asked = hub.asked.lock().unwrap();
    let names: Vec<_> = asked
        .iter()
        .filter_map(|(_, request)| match request {
            ReadRequest::HistoryDetails(f) if f.jobs.is_none() => {
                Some((f.project.as_deref()?, f.profile.as_deref()?))
            }
            _ => None,
        })
        .collect();
    assert_eq!(names, [("acme/app", "unit"), ("tool", "unit")]);
}

#[tokio::test(start_paused = true)]
async fn older_rows_of_a_failing_broker_take_no_place_on_a_page() {
    let dir = TempDir::new("slow-broker-paging");
    let hub = FakeHub::new(&["office", "home"]);
    for name in ["office", "home"] {
        hub.runs.lock().unwrap().insert(name.into(), 30);
    }
    let source = source(&hub, &dir);
    let mut pages = Vec::new();
    for (failing, offset) in [(false, 0), (true, 0), (true, 20)] {
        if failing {
            hub.refusing.lock().unwrap().insert("office".into());
        }
        let window = HistoryWindow {
            offset,
            ..page(HistorySearch::default())
        };
        let snap = within("the page", source.snapshot_page(window))
            .await
            .expect("a snapshot");
        let paging = snap.history_page.unwrap();
        let rows = ids(&snap, true);
        let of = |stale: bool| rows.iter().filter(|(_, s)| *s == stale).count();
        pages.push((paging.total, paging.partial, of(false), of(true)));
        if failing {
            assert!(
                rows.iter()
                    .all(|(id, stale)| *stale == id.contains("office")),
                "{rows:?}"
            );
        }
    }
    assert_eq!(
        pages,
        [(60, false, 20, 0), (30, true, 20, 20), (30, true, 10, 0),]
    );
}

#[tokio::test(start_paused = true)]
async fn questions_a_silent_broker_leaves_open_are_bounded_and_the_newest_is_kept() {
    let dir = TempDir::new("slow-broker-questions");
    let hub = FakeHub::new(&["office"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let kept_open = *hub.open.borrow();
    let office = hub.hold("office");
    let ask = |hours: u64| LoadQuery {
        period_s: hours * 3600,
        ..LoadQuery::default()
    };
    for hours in 1..=20 {
        let report = within("the statistics", source.load(ask(hours)))
            .await
            .expect("a report");
        assert_eq!(report["pending"][0], "office");
    }
    let mut open = hub.open.subscribe();
    within(
        "a superseded question",
        open.wait_for(|open| *open <= kept_open + 8),
    )
    .await
    .expect("the hub");

    office.send(true).unwrap();
    assert_eq!(late(&mut events).await, "office");
    let asked = hub.asked_of("office");
    let newest = source.load(ask(20)).await.expect("a report");
    assert_eq!(newest["brokers"][0]["name"], "office", "{newest}");
    assert_eq!(
        hub.asked_of("office"),
        asked,
        "the newest question was kept"
    );
}

#[tokio::test(start_paused = true)]
async fn the_verdicts_of_the_broker_that_has_the_job_stay_when_its_card_fails() {
    let dir = TempDir::new("slow-broker-no-card");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    hub.hiding_cards.lock().unwrap().insert("home".into());
    let (told, _) = verdicts(&source, "run-home").await;
    assert_eq!(judges(&told), Some(vec![("home", "r-home")]));
}

fn hours(hours: u64) -> LoadQuery {
    LoadQuery {
        period_s: hours * 3600,
        ..LoadQuery::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_question_stopped_after_its_view_was_shown_is_announced_with_the_one_that_stopped_it() {
    let dir = TempDir::new("slow-broker-stopped");
    let hub = FakeHub::new(&["office"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let _office = hub.hold("office");
    for asked in 1..=8 {
        let report = source.load(hours(asked)).await.expect("a report");
        assert_eq!(report["pending"][0], "office");
    }
    hub.held.lock().unwrap().clear();
    let newest = source.load(hours(9)).await.expect("a report");
    assert_eq!(newest["brokers"][0]["name"], "office", "{newest}");

    assert_eq!(late(&mut events).await, "office");
    let again = source.load(hours(1)).await.expect("a report");
    assert_eq!(again["brokers"][0]["name"], "office", "{again}");
}

#[tokio::test(start_paused = true)]
async fn a_view_that_waits_for_a_stopped_question_is_told_when_to_ask_again() {
    let dir = TempDir::new("slow-broker-stopped-wait");
    let hub = FakeHub::new(&["office"]);
    let source = source(&hub, &dir);
    let mut events = source.subscribe().await.expect("the event stream");
    let _office = hub.hold("office");
    let start = Instant::now();
    let first = async {
        let report = source.load(hours(1)).await.expect("a report");
        (report, start.elapsed())
    };
    let others = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        futures_util::future::join_all((2..=8).map(|asked| source.load(hours(asked)))).await;
    };
    let newest = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        hub.held.lock().unwrap().clear();
        source.load(hours(9)).await.expect("a report")
    };
    let ((stopped, took), (), newest) = tokio::join!(first, others, newest);
    assert!(took < ANSWER_WITHIN, "it is not held to the end: {took:?}");
    assert_eq!(stopped["pending"][0], "office", "{stopped}");
    assert_eq!(newest["brokers"][0]["name"], "office", "{newest}");

    assert_eq!(late(&mut events).await, "office");
    let again = source.load(hours(1)).await.expect("a report");
    assert_eq!(again["brokers"][0]["name"], "office", "{again}");
}

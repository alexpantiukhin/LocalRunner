use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{
    DataSource, EventStream, Frame, HistorySearch, HistoryWindow, LoadQuery, Peer, PeerAccess,
    Transport,
};
use lr_cli::dashboard::{detail_of, HubDial, HubSource, ANSWER_WITHIN};
use lr_cli::ipc_client::IpcClient;
use lr_cli::paths::Layout;
use lr_core::{Endpoint, JobId, JobState, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliReply, CliRequest, DashboardEvent, DashboardList, DashboardSnapshot,
    IpcChannel, IpcOpenReply, JobSummary, LoadReport, LoadView, PoolLoad, ProtocolError,
    ProtocolErrorCode, QueueEvent, ReadReply, ReadRequest, RunLoad, RunnerFit, RunnerLiveness,
    RunnerLoad, RunningView, StatusView, PROTOCOL_VERSION,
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
    asked: Mutex<Vec<(String, ReadRequest)>>,
    events: broadcast::Sender<DashboardEvent>,
}

impl FakeHub {
    fn new(brokers: &[&'static str]) -> Arc<FakeHub> {
        Arc::new(FakeHub {
            brokers: brokers.to_vec(),
            held: Mutex::default(),
            refusing: Mutex::default(),
            asked: Mutex::default(),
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
                    brokers: self.brokers.iter().map(|b| broker(b)).collect(),
                }
            }
            CliRequest::Orders => {
                return CliReply::Orders {
                    orders: Vec::new(),
                    truncated: false,
                }
            }
            CliRequest::Events => return CliReply::Watching,
            CliRequest::Read(read) => read,
            other => panic!("unexpected request {other:?}"),
        };
        let name = read.broker.unwrap();
        self.asked
            .lock()
            .unwrap()
            .push((name.clone(), read.request.clone()));
        let gate = self.held.lock().unwrap().get(&name).cloned();
        if let Some(mut gate) = gate {
            let _ = gate.wait_for(|open| *open).await;
        }
        if self.refusing.lock().unwrap().contains(&name) {
            return CliReply::Error(ProtocolError {
                code: ProtocolErrorCode::Unavailable,
                message: format!("broker {name} did not answer"),
                supported: None,
            });
        }
        let reply = answer(&name, &read.request);
        CliReply::Read {
            broker: name,
            reply,
        }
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
                    while watching {
                        let Ok(event) = events.recv().await else {
                            return;
                        };
                        let _ = server
                            .send(Frame::json(&CliReply::Event(event)).unwrap())
                            .await;
                    }
                });
            }
        });
        IpcClient::open(Box::new(cli), IpcChannel::Cli).await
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
        labels: Vec::new(),
        cancelled_by: None,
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
        },
        ReadRequest::History(_) => ReadReply::History {
            jobs: Vec::new(),
            next: None,
            total: Some(0),
            moved: Some(0),
        },
        ReadRequest::Load(_) => ReadReply::Load(Box::new(LoadView {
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
            }]),
            wait: None,
        },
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
    tokio::time::timeout(Duration::from_secs(120), wait)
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
async fn a_broker_that_falls_silent_keeps_its_last_rows_marked_until_it_answers() {
    let dir = TempDir::new("slow-broker-old");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let (first, took) = snap(&source, HistorySearch::default()).await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(ids(&first, false), fresh(&["run-home", "run-office"]));

    let _office = hub.hold("office");
    let (next, _) = snap(&source, HistorySearch::default()).await;
    let old = |id: &str| (id.to_string(), true);
    let now = |id: &str| (id.to_string(), false);
    assert_eq!(ids(&next, false), [now("run-home"), old("run-office")]);
    assert_eq!(ids(&next, true), [now("done-home"), old("done-office")]);
    assert_eq!(awaited(&next.queue_silent), [("office", true)]);
    let office = next.runners.iter().find(|r| r.broker == "office").unwrap();
    assert!(office.stale && office.pending && !office.runners.is_empty());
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

#[tokio::test(start_paused = true)]
async fn the_runners_of_a_job_are_told_by_the_brokers_that_answer_first() {
    let dir = TempDir::new("slow-broker-explain");
    let hub = FakeHub::new(&["office", "home"]);
    let source = source(&hub, &dir);
    let _office = hub.hold("office");
    snap(&source, HistorySearch::default()).await;
    let fits = within("the verdicts", source.explain(&JobId("run-home".into())))
        .await
        .expect("the job is known")
        .expect("verdicts");
    assert_eq!(fits.len(), 1);
    assert_eq!(fits[0].broker, "home");
}

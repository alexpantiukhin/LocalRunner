use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{DataSource, Frame, LoadQuery, Peer, PeerAccess, Transport};
use lr_cli::dashboard::{HubDial, HubSource};
use lr_cli::ipc_client::IpcClient;
use lr_cli::load_model::load_report;
use lr_cli::paths::Layout;
use lr_core::{Dist, Endpoint, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliReply, CliRequest, ClientLoad, FitCount, IpcChannel, IpcOpenReply, LoadFilter,
    LoadReport, LoadView, PoolCapacity, ReadReply, ReadRequest, RejectedCount, RunLoad, RunnerLoad,
    PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};

type Answer = Box<dyn Fn(&CliRequest) -> CliReply + Send + Sync>;

type Seen = Arc<Mutex<Vec<CliRequest>>>;

struct FakeHub {
    answer: Arc<Answer>,
    seen: Seen,
}

#[async_trait::async_trait]
impl HubDial for FakeHub {
    async fn open(&self) -> Result<IpcClient, String> {
        let peer = |user: &str| Peer {
            endpoint: Endpoint::Ipc {
                os_user: user.into(),
            },
            key: None,
            access: PeerAccess::Local,
        };
        let clock = Arc::new(ManualClock::new(Timestamp(0)));
        let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
        let (answer, log) = (self.answer.clone(), self.seen.clone());
        tokio::spawn(async move {
            let _hello = hub.recv().await.expect("hello");
            let ready = IpcOpenReply::Ready {
                version: PROTOCOL_VERSION,
            };
            hub.send(Frame::json(&ready).unwrap()).await.unwrap();
            while let Ok(frame) = hub.recv().await {
                let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
                let reply = answer(&req);
                log.lock().unwrap().push(req);
                hub.send(Frame::json(&reply).unwrap()).await.unwrap();
            }
        });
        IpcClient::open(Box::new(cli), IpcChannel::Cli).await
    }
}

fn fake_hub(answer: Answer) -> (HubSource, Seen) {
    let seen = Seen::default();
    let hub = FakeHub {
        answer: Arc::new(answer),
        seen: seen.clone(),
    };
    let nowhere = std::env::temp_dir().join("lr-load-model-no-state");
    let layout = Layout::new(nowhere.clone(), nowhere);
    (HubSource::with_dial(layout, Arc::new(hub)), seen)
}

async fn build_load(source: &HubSource, query: &LoadQuery) -> LoadReport {
    let report = source.load(query.clone()).await.expect("a report");
    serde_json::from_value(report).expect("a load report")
}

fn broker(name: &str, available: bool) -> BrokerStatus {
    BrokerStatus {
        name: name.into(),
        zone: Some(Zone::Lan),
        available,
        outbox: 0,
        since: None,
        version: None,
    }
}

fn dist(values: &[u64]) -> Dist {
    let mut d = Dist::default();
    for v in values {
        d.record(*v);
    }
    d
}

fn load(runs: u64, mem_mb_ms: u64, cpu_ms: u64, wait: &[u64]) -> RunLoad {
    RunLoad {
        runs,
        busy_ms: runs * 1000,
        mem_mb_ms,
        cpu_ms,
        wait_ms: dist(wait),
        run_ms: dist(&vec![1000; runs as usize]),
        ..RunLoad::default()
    }
}

fn runner(name: &str, mem_mb: u64, cpu: u32, load: RunLoad) -> RunnerLoad {
    RunnerLoad {
        runner: name.into(),
        mem_mb,
        cpu,
        load,
        fits: None,
    }
}

fn client(key: &str, label: &str, load: RunLoad) -> ClientLoad {
    ClientLoad {
        client: key.into(),
        label: label.into(),
        load,
    }
}

fn view(runners: Vec<RunnerLoad>, clients: Vec<ClientLoad>, all: RunLoad) -> LoadView {
    LoadView {
        own_only: None,
        others: None,
        now: Timestamp(11_000),
        since: Timestamp(1_000),
        truncated: false,
        all,
        runners,
        clients,
        rejected: None,
        pool: None,
    }
}

#[test]
fn two_brokers_merge_into_group_rows_and_one_hub_wait() {
    let a = view(
        vec![runner("r1", 1000, 2, load(3, 0, 0, &[]))],
        vec![client("c1", "laptop", load(3, 0, 0, &[100, 200, 300]))],
        load(3, 0, 0, &[100, 200, 300]),
    );
    let b = view(
        vec![runner("r2", 2000, 4, load(1, 0, 0, &[]))],
        vec![client("c1", "laptop", load(1, 0, 0, &[6000]))],
        load(1, 0, 0, &[6000]),
    );
    let report = load_report(
        vec![("a".into(), a.clone()), ("b".into(), b.clone())],
        Vec::new(),
        Timestamp(11_000),
    );

    assert_eq!(report.brokers.len(), 2);
    assert_eq!(report.brokers[0].name, "a");
    assert_eq!(report.brokers[1].runs, 1);
    assert_eq!(report.runners.len(), 2);
    assert_eq!(report.runners[1].broker.as_deref(), Some("b"));
    assert_eq!(report.clients.len(), 1);
    assert_eq!(report.clients[0].runs, 4);
    assert_eq!(report.clients[0].name, "laptop");

    let from_a = a.all.wait_ms.summary().unwrap();
    let from_b = b.all.wait_ms.summary().unwrap();
    let hub = report.wait_ms.expect("the hub wait");
    assert_eq!(hub.count, 4);
    assert_eq!(hub.min, 100);
    assert_eq!(hub.max, 6000);
    assert_eq!(hub.avg, 1650);
    assert!(from_a.p95 <= hub.p95 && hub.p95 <= from_b.p95);
    assert_eq!(report.clients[0].wait_ms, Some(hub));
}

#[test]
fn a_client_row_carries_its_key_and_shows_its_label_or_the_key_without_one() {
    let a = view(
        Vec::new(),
        vec![
            client("c-alex", "Alex laptop", load(1, 0, 0, &[10])),
            client("key-7", "", load(1, 0, 0, &[20])),
        ],
        load(2, 0, 0, &[10, 20]),
    );
    let report = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    assert_eq!(report.clients[0].name, "Alex laptop");
    assert_eq!(report.clients[0].key.as_deref(), Some("c-alex"));
    assert_eq!(report.clients[1].name, "key-7");
    assert_eq!(report.clients[1].key.as_deref(), Some("key-7"));
    assert!(report.brokers[0].key.is_none());
}

#[test]
fn runner_and_broker_rows_have_no_wait() {
    let a = view(
        vec![runner("r1", 1000, 2, load(2, 0, 0, &[10, 20]))],
        vec![client("c1", "laptop", load(2, 0, 0, &[10, 20]))],
        load(2, 0, 0, &[10, 20]),
    );
    let report = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    assert!(report.brokers[0].wait_ms.is_none());
    assert!(report.runners[0].wait_ms.is_none());
    assert!(report.clients[0].wait_ms.is_some());
    assert!(report.wait_ms.is_some());
    assert_eq!(report.runners[0].run_ms.unwrap().count, 2);
}

#[test]
fn fill_is_requested_time_over_capacity_time_and_is_none_for_a_removed_runner_row() {
    let a = view(
        vec![
            runner("half", 1000, 2, load(1, 5_000_000, 10_000, &[])),
            runner("over", 1000, 2, load(1, 20_000_000, 40_000, &[])),
            runner("gone", 0, 0, load(1, 5_000_000, 10_000, &[])),
        ],
        Vec::new(),
        RunLoad::default(),
    );
    let report = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    let by = |n: &str| report.runners.iter().find(|r| r.name == n).unwrap();
    assert_eq!(by("half").mem_fill_bp, Some(5000));
    assert_eq!(by("half").cpu_fill_bp, Some(5000));
    assert_eq!(by("over").mem_fill_bp, Some(20000));
    assert_eq!(by("over").cpu_fill_bp, Some(20000));
    assert_eq!(by("gone").mem_fill_bp, None);
    assert_eq!(by("gone").cpu_fill_bp, None);
}

#[test]
fn a_removed_runner_adds_neither_requested_time_nor_a_runner_to_its_broker_fill() {
    let a = view(
        vec![
            runner("half", 1000, 2, load(1, 5_000_000, 10_000, &[])),
            runner("over", 1000, 2, load(1, 20_000_000, 40_000, &[])),
            runner("gone", 0, 0, load(1, 5_000_000, 10_000, &[])),
        ],
        Vec::new(),
        RunLoad::default(),
    );
    let report = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    let group = &report.brokers[0];
    assert_eq!(group.runners, 2);
    assert_eq!(group.mem_mb, 2000);
    assert_eq!(group.cpu, 4);
    assert_eq!(group.runs, 3);
    assert_eq!(group.mem_fill_bp, Some(12_500));
    assert_eq!(group.cpu_fill_bp, Some(12_500));
}

#[test]
fn others_and_the_own_only_mark_of_a_broker_are_on_its_row() {
    let others = Some(lr_proto::Others {
        runs: 2,
        busy_ms: 500,
    });
    let mine = LoadView {
        own_only: Some(true),
        others,
        ..view(vec![], vec![], RunLoad::default())
    };
    let older = view(vec![], vec![], RunLoad::default());
    let report = load_report(
        vec![("vps".into(), mine), ("old".into(), older)],
        vec![],
        Timestamp(11_000),
    );
    assert_eq!(
        (report.brokers[0].own_only, report.brokers[0].others),
        (Some(true), others)
    );
    assert_eq!(
        (report.brokers[1].own_only, report.brokers[1].others),
        (None, None)
    );
}

#[test]
fn truncated_is_true_if_any_broker_is() {
    let mut cut = view(Vec::new(), Vec::new(), RunLoad::default());
    cut.truncated = true;
    let whole = view(Vec::new(), Vec::new(), RunLoad::default());
    let report = load_report(
        vec![("a".into(), whole), ("b".into(), cut)],
        Vec::new(),
        Timestamp(11_000),
    );
    assert!(report.truncated);
    assert_eq!(report.since, Timestamp(1_000));
}

fn refusals(list: &[(&str, u64, &str, &[&str])]) -> Option<Vec<RejectedCount>> {
    Some(
        list.iter()
            .map(|(code, orders, example, who)| RejectedCount {
                code: code.to_string(),
                orders: *orders,
                example: example.to_string(),
                clients: who.iter().map(|w| w.to_string()).collect(),
            })
            .collect(),
    )
}

#[test]
fn refusals_of_the_brokers_are_merged_by_reason_and_an_older_broker_adds_none() {
    let mut a = view(Vec::new(), Vec::new(), load(0, 0, 0, &[]));
    a.rejected = refusals(&[("rejected_pool_memory", 2, "needs 9 MB", &["laptop"])]);
    let mut b = view(Vec::new(), Vec::new(), load(0, 0, 0, &[]));
    b.rejected = refusals(&[
        ("rejected_pool_memory", 1, "needs 7 MB", &["ci", "laptop"]),
        ("rejected_no_matching_runner", 4, "no gpu", &["ci"]),
    ]);
    let old = view(Vec::new(), Vec::new(), load(0, 0, 0, &[]));
    let report = load_report(
        vec![
            ("a".into(), a.clone()),
            ("b".into(), b),
            ("old".into(), old.clone()),
        ],
        Vec::new(),
        Timestamp(11_000),
    );
    let rows = report.rejected.expect("two brokers count them");
    let shown: Vec<(&str, u64, &str, Vec<&str>)> = rows
        .iter()
        .map(|r| {
            let who = r.clients.iter().map(String::as_str).collect();
            (r.code.as_str(), r.orders, r.example.as_str(), who)
        })
        .collect();
    assert_eq!(
        shown,
        vec![
            ("rejected_no_matching_runner", 4, "no gpu", vec!["ci"]),
            (
                "rejected_pool_memory",
                3,
                "needs 9 MB",
                vec!["ci", "laptop"]
            ),
        ]
    );
    let none = load_report(vec![("old".into(), old)], Vec::new(), Timestamp(11_000));
    assert_eq!(none.rejected, None);
    let empty = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    assert_eq!(empty.rejected.map(|r| r.len()), Some(1));
}

#[test]
fn runner_rows_carry_the_fit_counts_and_an_older_broker_leaves_them_out() {
    let mut fitted = runner("r1", 1000, 2, load(3, 0, 0, &[]));
    fitted.fits = Some(FitCount {
        only_here: 2,
        any: 1,
    });
    let a = view(vec![fitted], Vec::new(), load(3, 0, 0, &[]));
    let b = view(
        vec![runner("old", 1000, 2, load(1, 0, 0, &[]))],
        vec![client("c1", "laptop", load(1, 0, 0, &[5]))],
        load(1, 0, 0, &[5]),
    );
    let report = load_report(
        vec![("a".into(), a), ("b".into(), b)],
        Vec::new(),
        Timestamp(11_000),
    );
    let rows: Vec<(&str, Option<u64>, Option<u64>)> = report
        .runners
        .iter()
        .map(|r| (r.name.as_str(), r.only_here, r.any))
        .collect();
    assert_eq!(rows, vec![("r1", Some(2), Some(1)), ("old", None, None)]);
    assert!(report
        .brokers
        .iter()
        .all(|b| b.only_here.is_none() && b.any.is_none()));
    assert!(report
        .clients
        .iter()
        .all(|c| c.only_here.is_none() && c.any.is_none()));
}

fn hub_with(views: Vec<(&'static str, ReadReply)>, down: &'static [&'static str]) -> Answer {
    let views = Mutex::new(views);
    Box::new(move |req| match req {
        CliRequest::Brokers => CliReply::Brokers {
            brokers: views
                .lock()
                .unwrap()
                .iter()
                .map(|(n, _)| broker(n, true))
                .chain(down.iter().map(|n| broker(n, false)))
                .collect(),
        },
        CliRequest::Read(r) => {
            let name = r.broker.clone().unwrap();
            let reply = views
                .lock()
                .unwrap()
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
                .expect("a known broker");
            CliReply::Read {
                broker: name,
                reply,
            }
        }
        other => panic!("unexpected request {other:?}"),
    })
}

fn query(period_s: u64) -> LoadQuery {
    LoadQuery {
        period_s,
        ..LoadQuery::default()
    }
}

#[tokio::test]
async fn an_older_broker_goes_to_without_load_and_the_rest_still_show() {
    let answers = vec![
        ("old", ReadReply::Unknown),
        (
            "failing",
            ReadReply::Failed {
                message: "no store".into(),
            },
        ),
        (
            "new",
            ReadReply::Load(Box::new(view(
                vec![runner("r1", 1000, 2, load(1, 0, 0, &[]))],
                Vec::new(),
                RunLoad::default(),
            ))),
        ),
    ];
    let (source, _seen) = fake_hub(hub_with(answers, &[]));
    let report = build_load(&source, &query(3600)).await;
    assert_eq!(
        report.without_load,
        vec!["old".to_string(), "failing".into()]
    );
    assert_eq!(report.brokers.len(), 1);
    assert_eq!(report.brokers[0].name, "new");
}

#[tokio::test]
async fn a_broker_that_is_not_available_goes_to_without_load_unless_the_filter_skips_it() {
    let up = || {
        ReadReply::Load(Box::new(view(
            vec![runner("r1", 1000, 2, load(1, 0, 0, &[]))],
            Vec::new(),
            RunLoad::default(),
        )))
    };
    let (source, _seen) = fake_hub(hub_with(vec![("new", up())], &["down"]));
    let report = build_load(&source, &query(3600)).await;
    assert_eq!(report.without_load, vec!["down".to_string()]);
    assert_eq!(report.brokers.len(), 1);
    let (source, _seen) = fake_hub(hub_with(vec![("new", up())], &["down"]));
    let only = LoadQuery {
        broker: Some("new".into()),
        ..query(3600)
    };
    let report = build_load(&source, &only).await;
    assert!(report.without_load.is_empty(), "{:?}", report.without_load);
}

#[tokio::test]
async fn the_broker_filter_asks_only_that_broker_and_the_client_and_runner_filters_go_to_the_broker(
) {
    let empty = || ReadReply::Load(Box::new(view(Vec::new(), Vec::new(), RunLoad::default())));
    let (source, seen) = fake_hub(hub_with(vec![("a", empty()), ("b", empty())], &[]));
    let asked = LoadQuery {
        period_s: 3600,
        broker: Some("b".into()),
        runner: Some("r1".into()),
        client: Some("c1".into()),
    };
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    build_load(&source, &asked).await;
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let reads: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].broker.as_deref(), Some("b"));
    let ReadRequest::Load(LoadFilter {
        client,
        runner,
        since,
    }) = &reads[0].request
    else {
        panic!("a load request is expected");
    };
    assert_eq!(client.as_deref(), Some("c1"));
    assert_eq!(runner.as_deref(), Some("r1"));
    let since = since.expect("the window start").0;
    assert!(before - 3_600_000 <= since && since <= after - 3_600_000);
}

#[tokio::test]
async fn the_runner_filter_drops_the_rows_of_other_runners() {
    let answers = vec![(
        "a",
        ReadReply::Load(Box::new(view(
            vec![
                runner("r1", 1000, 2, load(1, 0, 0, &[])),
                runner("r2", 1000, 2, RunLoad::default()),
            ],
            Vec::new(),
            RunLoad::default(),
        ))),
    )];
    let (source, _seen) = fake_hub(hub_with(answers, &[]));
    let asked = LoadQuery {
        period_s: 60,
        runner: Some("r1".into()),
        ..LoadQuery::default()
    };
    let report = build_load(&source, &asked).await;
    assert_eq!(report.runners.len(), 1);
    assert_eq!(report.runners[0].name, "r1");
    assert_eq!(report.brokers[0].runners, 1);
}

fn shared_pool_view() -> LoadView {
    let mut v = view(
        vec![
            runner("r1", 8192, 8, load(1, 4096 * 1000, 0, &[])),
            runner("r2", 8192, 8, load(0, 0, 0, &[])),
            runner("slot", 0, 0, load(1, 2048 * 1000, 8 * 500, &[])),
        ],
        Vec::new(),
        RunLoad::default(),
    );
    v.since = Timestamp(10_000);
    v
}

#[test]
fn broker_fill_uses_the_pool_once() {
    let mut a = shared_pool_view();
    a.pool = Some(PoolCapacity {
        mem_mb: 8192,
        cpu: 8,
    });
    let report = load_report(vec![("a".into(), a)], Vec::new(), Timestamp(11_000));
    let group = &report.brokers[0];
    assert_eq!(group.mem_fill_bp, Some(7500));
    assert_eq!(group.cpu_fill_bp, Some(5000));
    assert_eq!(group.mem_mb, 8192);
    assert_eq!(group.cpu, 8);
}

#[test]
fn without_a_pool_figure_fill_sums_runners_as_before() {
    let report = load_report(
        vec![("a".into(), shared_pool_view())],
        Vec::new(),
        Timestamp(11_000),
    );
    assert_eq!(report.brokers[0].mem_fill_bp, Some(2500));
}

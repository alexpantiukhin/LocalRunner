use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, FixedBench, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport, BENCH_VERSION};
use lr_cli::commands::runner_speed_cmd::{cancel_on, measure_on, speed_on};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, IpcChannel, IpcOpenReply, MeasurementState,
    ReadReply, ReadRequest, RunnerInfo, SkippedRunner, PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};

type Asked = Arc<Mutex<Vec<(String, bool, bool, bool)>>>;

async fn hub_with(broker: &str, available: bool) -> IpcClient {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    let name = broker.to_string();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: vec![BrokerStatus {
                        name: name.clone(),
                        zone: Some(Zone::Lan),
                        available,
                        outbox: 0,
                        since: None,
                        version: None,
                    }],
                },
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request: ReadRequest::Runners,
                }) => CliReply::Read {
                    broker: b,
                    reply: ReadReply::Runners {
                        runners: Vec::new(),
                        pools: Vec::new(),
                    },
                },
                other => panic!("runner speed asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

fn stored(dir: &TempDir) -> String {
    std::fs::read_to_string(dir.path().join("runner-speeds.toml")).unwrap_or_default()
}

#[tokio::test]
async fn a_speed_is_set_and_returned_to_the_measured_one() {
    let dir = TempDir::new("runner-speed");
    let client = hub_with("home", true).await;
    let set = speed_on(dir.path(), &client, "home:r1", Some(0.5))
        .await
        .unwrap();
    assert_eq!(set.line, "speed of home:r1 set to 0.5");
    assert_eq!(
        set.warning.as_deref(),
        Some(
            "warning: broker home does not list a runner r1 now: the speed applies when it appears"
        )
    );
    assert!(
        stored(&dir).contains("\"home:r1\" = 0.5"),
        "{}",
        stored(&dir)
    );
    let back = speed_on(dir.path(), &client, "home:r1", None)
        .await
        .unwrap();
    assert_eq!(back.line, "speed of home:r1: the own value is removed");
    assert!(!stored(&dir).contains("home:r1"), "{}", stored(&dir));
}

#[tokio::test]
async fn an_unknown_broker_and_a_value_out_of_range_are_refused() {
    let dir = TempDir::new("runner-speed-refused");
    let client = hub_with("home", true).await;
    for (target, value, why) in [
        ("away:r1", 1.0, "broker away is not known to this hub"),
        ("r1", 1.0, "r1: name the runner as broker:runner"),
        (
            "home:r1",
            200.0,
            "200: a speed is a number from 0.01 to 100",
        ),
    ] {
        let refused = speed_on(dir.path(), &client, target, Some(value)).await;
        assert_eq!(refused.unwrap_err(), why);
    }
    assert_eq!(stored(&dir), "");
}

#[tokio::test]
async fn a_silent_broker_keeps_the_speed_with_a_warning() {
    let dir = TempDir::new("runner-speed-silent");
    let client = hub_with("home", false).await;
    let set = speed_on(dir.path(), &client, "home:r1", Some(2.0))
        .await
        .unwrap();
    assert_eq!(set.line, "speed of home:r1 set to 2.0");
    assert_eq!(
        set.warning.as_deref(),
        Some("warning: broker home does not answer: the speed applies when its runner is listed")
    );
}

#[tokio::test]
async fn this_machine_takes_no_value_of_its_own() {
    let dir = TempDir::new("runner-speed-local");
    let client = hub_with("local", true).await;
    for value in [Some(1.1), None] {
        let refused = speed_on(dir.path(), &client, "local:pc", value).await;
        assert_eq!(
            refused.unwrap_err(),
            "local:pc: this machine is the unit of speed: its runners are always 1.0 and take no value of their own"
        );
    }
    assert_eq!(stored(&dir), "");
}

fn away(name: &str) -> RunnerInfo {
    RunnerInfo {
        other_machine: true,
        ..runner(name)
    }
}

fn runner(name: &str) -> RunnerInfo {
    serde_json::from_value(serde_json::json!({
        "name": name, "online": true, "last_seen": null,
        "caps": {"platforms": ["linux"], "mem_mb": 1024, "cpu": 2, "disk_mb": 1, "programs": [],
                 "tags": [], "services": {}},
        "free_mem_mb": 0, "free_cpu": 0, "held_tags": [], "services": [], "unmet": []
    }))
    .expect("a runner of the wire")
}

fn state(waiting: &[&str], unit: bool, skipped: &[(&str, bool)]) -> ReadReply {
    ReadReply::Measurement(MeasurementState {
        pending: unit || !waiting.is_empty(),
        waiting: waiting.iter().map(|r| r.to_string()).collect(),
        unit_waiting: unit,
        cancelled: false,
        skipped: skipped
            .iter()
            .map(|&(name, older)| SkippedRunner {
                name: name.into(),
                older,
            })
            .collect(),
    })
}

async fn fleet() -> (IpcClient, Asked) {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    let asked = Asked::default();
    let seen = asked.clone();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: ["local", "far", "old", "gone"]
                        .iter()
                        .map(|name| BrokerStatus {
                            name: name.to_string(),
                            zone: Some(Zone::Lan),
                            available: *name != "gone",
                            outbox: 0,
                            since: None,
                            version: None,
                        })
                        .collect(),
                },
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request,
                }) => {
                    let listed = |names: &[&str]| ReadReply::Runners {
                        runners: names.iter().map(|n| runner(n)).collect(),
                        pools: Vec::new(),
                    };
                    let reply = match (b.as_str(), request) {
                        ("local", ReadRequest::Runners) => ReadReply::Runners {
                            runners: vec![runner("local:pc"), away("vm")],
                            pools: Vec::new(),
                        },
                        ("far", ReadRequest::Runners) => listed(&["r1", "r2"]),
                        ("old", ReadRequest::Runners) => listed(&["r9"]),
                        ("old", ReadRequest::Measurement { .. }) => ReadReply::Unknown,
                        (
                            name,
                            ReadRequest::Measurement {
                                queue,
                                unit,
                                cancel,
                            },
                        ) => {
                            seen.lock()
                                .unwrap()
                                .push((name.to_string(), queue, unit, cancel));
                            match (name, cancel) {
                                (_, true) => ReadReply::Measurement(MeasurementState {
                                    cancelled: name == "far",
                                    ..MeasurementState::default()
                                }),
                                ("local", false) => state(&["vm"], true, &[]),
                                _ => state(&["r1"], false, &[("r2", false), ("r3", true)]),
                            }
                        }
                        other => panic!("measure asked {other:?}"),
                    };
                    CliReply::Read { broker: b, reply }
                }
                other => panic!("measure asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel");
    (client, asked)
}

#[tokio::test]
async fn a_measurement_is_queued_at_every_broker_and_the_old_values_stay() {
    let dir = TempDir::new("runner-speed-measure");
    let text = format!(
        "[own]\n\"far:r2\" = 1.1\n\"gone:g2\" = 2.0\n\"local:pc\" = 0.5\n[measured]\n\"far:r1\" = {{ speed = 0.7, bench = {BENCH_VERSION} }}\n\"far:r2\" = {{ speed = 0.7, bench = {BENCH_VERSION} }}\n\"gone:g1\" = {{ speed = 0.8, bench = {BENCH_VERSION} }}\n"
    );
    std::fs::write(dir.path().join("runner-speeds.toml"), &text).unwrap();
    let (client, asked) = fleet().await;
    let bench = FixedBench::new(2000);
    let table = measure_on(dir.path(), &client, &bench).await.unwrap();
    assert_eq!(
        table.lines(),
        [
            "RUNNER    MEASURED               OWN  SPEED",
            "far:r1    0.7, waiting           -    0.7",
            "far:r2    0.7                    1.1  1.1",
            "gone:g1   0.8                    -    0.8",
            "gone:g2   -                      2.0  2.0",
            "local:pc  this machine, waiting  -    1.0",
            "local:vm  waiting                -    1.0",
            "old:r9    -                      -    1.0",
        ]
    );
    assert_eq!(
        table.warnings,
        [
            "warning: runner far:r2 is offline: it gets no measurement",
            "warning: runner far:r3 is older than speed measurement: it gets no measurement; upgrade localrunner on its machine",
            "warning: broker old is older than queued speed measurement: it gets no measurement; upgrade localrunner on its machine",
            "warning: broker gone does not answer: it gets no measurement",
        ]
    );
    assert_eq!(bench.calls(), 0);
    assert_eq!(stored(&dir), text);
    let queued: Vec<_> = asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, queue, ..)| *queue)
        .cloned()
        .collect();
    assert_eq!(
        queued,
        [
            ("local".to_string(), true, true, false),
            ("far".to_string(), true, false, false),
        ]
    );
}

#[tokio::test]
async fn a_cancel_goes_to_every_broker_that_answers() {
    let (client, asked) = fleet().await;
    assert!(cancel_on(&client).await.unwrap());
    let cancelled: Vec<_> = asked
        .lock()
        .unwrap()
        .iter()
        .map(|(name, _, _, cancel)| (name.clone(), *cancel))
        .collect();
    assert_eq!(
        cancelled,
        [("local".to_string(), true), ("far".to_string(), true)]
    );
}

#[tokio::test]
async fn a_hub_without_a_broker_measures_its_machine_itself() {
    let dir = TempDir::new("runner-speed-no-broker");
    let client = hub_with("home", false).await;
    let bench = FixedBench::new(2000);
    let table = measure_on(dir.path(), &client, &bench).await.unwrap();
    assert_eq!(bench.calls(), 1);
    assert!(stored(&dir).contains("score = 2000"), "{}", stored(&dir));
    assert_eq!(
        table.warnings,
        ["warning: broker home does not answer: it gets no measurement"]
    );
}

#[tokio::test]
async fn a_runner_of_another_machine_on_the_local_broker_takes_its_own_value() {
    let dir = TempDir::new("runner-speed-away");
    let (client, _) = fleet().await;
    let set = speed_on(dir.path(), &client, "local:vm", Some(0.5))
        .await
        .unwrap();
    assert_eq!(set.line, "speed of local:vm set to 0.5");
    assert_eq!(set.warning, None);
    let refused = speed_on(dir.path(), &client, "local:pc", Some(0.5)).await;
    assert!(refused
        .unwrap_err()
        .contains("this machine is the unit of speed"));
    assert!(
        stored(&dir).contains("\"local:vm\" = 0.5"),
        "{}",
        stored(&dir)
    );
}

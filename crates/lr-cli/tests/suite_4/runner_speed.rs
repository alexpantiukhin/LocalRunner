use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, FixedBench, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport, BENCH_VERSION};
use lr_cli::commands::runner_speed_cmd::{measure_on, speed_on};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, IpcChannel, IpcOpenReply, MeasuredRunner,
    ReadReply, ReadRequest, RunnerInfo, PROTOCOL_VERSION,
};
use std::sync::Arc;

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

fn idle() -> ReadReply {
    ReadReply::Status(Box::new(
        serde_json::from_value(serde_json::json!({
            "running": [], "queue": [], "recent": [], "next": null,
            "pool": {"used_mem_mb": 0, "total_mem_mb": 1024, "used_cpu": 0, "total_cpu": 2}
        }))
        .expect("a status of the wire"),
    ))
}

fn scored(name: &str, score: Option<u64>) -> MeasuredRunner {
    MeasuredRunner {
        name: name.into(),
        score,
        bench: score.map(|_| BENCH_VERSION),
    }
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

async fn fleet() -> IpcClient {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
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
                        ("local", ReadRequest::MeasureSpeeds) => ReadReply::Speeds {
                            runners: vec![scored("local:pc", Some(3000)), scored("vm", Some(4000))],
                            busy: false,
                        },
                        ("local", ReadRequest::Status(_)) => idle(),
                        ("old", ReadRequest::Runners) => listed(&["r9"]),
                        ("old", ReadRequest::MeasureSpeeds) => ReadReply::Unknown,
                        ("far", ReadRequest::MeasureSpeeds) => ReadReply::Speeds {
                            runners: vec![scored("r1", Some(1000)), scored("r2", None)],
                            busy: false,
                        },
                        other => panic!("measure asked {other:?}"),
                    };
                    CliReply::Read { broker: b, reply }
                }
                other => panic!("measure asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

#[tokio::test]
async fn a_measurement_stores_the_speeds_and_prints_the_table() {
    let dir = TempDir::new("runner-speed-measure");
    let text = format!(
        "[own]\n\"far:r2\" = 1.1\n\"gone:g2\" = 2.0\n\"local:pc\" = 0.5\n[measured]\n\"far:r2\" = {{ speed = 0.7, bench = {BENCH_VERSION} }}\n\"old:r9\" = {{ speed = 0.7, bench = {BENCH_VERSION} }}\n\"gone:g1\" = {{ speed = 0.8, bench = {BENCH_VERSION} }}\n"
    );
    std::fs::write(dir.path().join("runner-speeds.toml"), text).unwrap();
    let client = fleet().await;
    let bench = FixedBench::new(2000);
    let table = measure_on(dir.path(), &client, &bench).await.unwrap();
    assert_eq!(
        table.lines(),
        [
            "RUNNER    MEASURED      OWN   SPEED",
            "far:r1    0.5           -     0.5",
            "far:r2    -             1.1   1.1",
            "gone:g1   -             -     1.0",
            "gone:g2   -             2.0   2.0",
            "local:pc  this machine  -     1.0",
            "local:vm  2.0           -     2.0",
            "old:r9    -             -     1.0",
        ]
    );
    assert_eq!(
        table.warnings,
        [
            "warning: broker old is older than speed measurement: its runners count as 1.0; upgrade localrunner on its machine",
            "warning: broker gone does not answer: its runners count as 1.0 unless they have a value of their own",
        ]
    );
    assert_eq!(bench.calls(), 1);
    let kept = stored(&dir);
    for gone in ["local:pc", "gone:g1", "old:r9"] {
        assert!(!kept.contains(gone), "{gone}: {kept}");
    }
    assert!(!kept.contains("speed = 0.7"), "{kept}");
}

#[tokio::test]
async fn a_runner_of_another_machine_on_the_local_broker_takes_its_own_value() {
    let dir = TempDir::new("runner-speed-away");
    let client = fleet().await;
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

#[tokio::test]
async fn a_measured_speed_is_stored_and_shown_in_tenths() {
    let dir = TempDir::new("runner-speed-tenths");
    let client = fleet().await;
    let table = measure_on(dir.path(), &client, &FixedBench::new(1075))
        .await
        .unwrap();
    let lines = table.lines().join("\n");
    assert!(lines.contains("far:r1    0.9"), "{lines}");
    assert!(
        stored(&dir).contains(&format!(
            "\"far:r1\" = {{ speed = 0.9, bench = {BENCH_VERSION} }}"
        )),
        "{}",
        stored(&dir)
    );
}

mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_abstractions::Files;
use lr_abstractions::BENCH_VERSION;
use lr_core::JobId;
use lr_proto::{
    BrokerToHub, CliRead, CliReply, CliRequest, HubToBroker, LogChunk, ProtocolErrorCode,
    ReadAnswer, ReadReply, ReadRequest, RunnerInfo, Topic,
};

fn log(follow: bool) -> CliRequest {
    CliRequest::Read(CliRead {
        broker: Some("local".into()),
        request: ReadRequest::Log {
            job: JobId("j1".into()),
            step: None,
            tail: None,
            follow,
            client: None,
            small_frames: false,
        },
    })
}

async fn connected(rig: &mut Rig) -> FakeBroker {
    started(rig).await.0
}

async fn started(rig: &mut Rig) -> (FakeBroker, tokio::task::JoinHandle<()>) {
    let local = rig.local_broker(Script::local_runner());
    let hub = rig.start();
    until(&local, "hub connects", || local.hellos() == 1).await;
    settle().await;
    (local, hub)
}

fn hubs_own_subscription(r: &ReadRequest) -> bool {
    matches!(r, ReadRequest::Subscribe { topics } if topics == &[Topic::Queue, Topic::Runners])
}

fn reads(b: &FakeBroker) -> Vec<(u64, ReadRequest)> {
    b.received()
        .into_iter()
        .filter_map(|m| match m {
            HubToBroker::Read(c) if !hubs_own_subscription(&c.request) => Some((c.req, c.request)),
            _ => None,
        })
        .collect()
}

async fn asked(b: &FakeBroker) -> u64 {
    until(b, "the read reaches the broker", || !reads(b).is_empty()).await;
    reads(b)[0].0
}

fn chunk(req: u64, text: &str, end: bool) -> BrokerToHub {
    BrokerToHub::LogChunk(LogChunk {
        req,
        text: text.into(),
        end,
    })
}

#[tokio::test]
async fn log_read_relays_the_brokers_chunks_in_order() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(false)).await;
    let req = asked(&local).await;
    local.send(chunk(req, "a\n", false)).await;
    local.send(chunk(req, "b\n", true)).await;
    assert_eq!(
        cli.reply().await,
        CliReply::LogChunk {
            broker: "local".into(),
            text: "a\n".into(),
            end: false
        }
    );
    assert_eq!(
        cli.reply().await,
        CliReply::LogChunk {
            broker: "local".into(),
            text: "b\n".into(),
            end: true
        }
    );
}

#[tokio::test]
async fn a_log_refusal_comes_back_as_a_read_answer() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(false)).await;
    let req = asked(&local).await;
    let denied = ReadReply::Denied {
        reason: "not yours".into(),
    };
    local
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req,
            reply: denied.clone(),
        }))
        .await;
    assert_eq!(
        cli.reply().await,
        CliReply::Read {
            broker: "local".into(),
            reply: denied
        }
    );
}

#[tokio::test]
async fn a_followed_log_ends_with_an_error_when_the_broker_goes() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(true)).await;
    let req = asked(&local).await;
    local.send(chunk(req, "a\n", false)).await;
    assert!(matches!(
        cli.reply().await,
        CliReply::LogChunk { end: false, .. }
    ));
    local.disconnect().await;
    match cli.reply().await {
        CliReply::Error(e) => assert_eq!(e.code, ProtocolErrorCode::Unavailable, "{e:?}"),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_followed_log_waits_beyond_the_query_timeout() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(true)).await;
    let req = asked(&local).await;
    rig.step(30).await;
    local.send(chunk(req, "late\n", false)).await;
    assert_eq!(
        cli.reply().await,
        CliReply::LogChunk {
            broker: "local".into(),
            text: "late\n".into(),
            end: false
        }
    );
}

#[tokio::test]
async fn a_viewer_that_leaves_unfollows_the_log() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(true)).await;
    let req = asked(&local).await;
    local.send(chunk(req, "a\n", false)).await;
    assert!(matches!(cli.reply().await, CliReply::LogChunk { .. }));
    cli.close().await;
    until(&local, "the hub unfollows", || {
        reads(&local)
            .iter()
            .any(|(_, r)| *r == ReadRequest::Unfollow { req })
    })
    .await;
}

#[tokio::test]
async fn a_large_log_in_small_frames_is_relayed_whole_to_a_slow_viewer() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(false)).await;
    let req = asked(&local).await;
    assert!(
        matches!(
            reads(&local)[0].1,
            ReadRequest::Log {
                small_frames: true,
                ..
            }
        ),
        "the hub tells the broker that it holds small frames"
    );
    const FRAMES: usize = 5000;
    for i in 0..FRAMES {
        local.send(chunk(req, "x\n", i + 1 == FRAMES)).await;
    }
    settle().await;
    for i in 0..FRAMES {
        match cli.reply().await {
            CliReply::LogChunk { end, .. } => assert_eq!(end, i + 1 == FRAMES),
            other => panic!("expected frame {i}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_large_frame_of_an_older_broker_reaches_the_viewer_in_small_ones() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(false)).await;
    let req = asked(&local).await;
    let text = "0123456789abcde\n".repeat(40 * 1024);
    local.send(chunk(req, &text, true)).await;
    let mut got = String::new();
    loop {
        match cli.reply().await {
            CliReply::LogChunk { text, end, .. } => {
                assert!(text.len() <= 8 * 1024, "{} bytes in one reply", text.len());
                got.push_str(&text);
                if end {
                    break;
                }
            }
            other => panic!("expected a chunk, got {other:?}"),
        }
    }
    assert!(got == text, "the log changed on its way");
}

#[tokio::test]
async fn a_followed_log_that_falls_behind_ends_and_unfollows() {
    let mut rig = Rig::new();
    rig.log_read_bytes = 1024 * 1024;
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(true)).await;
    let req = asked(&local).await;
    let text = "x".repeat(64 * 1024);
    for _ in 0..64 {
        local.send(chunk(req, &text, false)).await;
    }
    let error = loop {
        match cli.reply().await {
            CliReply::LogChunk { end: false, .. } => continue,
            CliReply::Error(e) => break e,
            other => panic!("expected chunks then an error, got {other:?}"),
        }
    };
    assert_eq!(error.code, ProtocolErrorCode::Unavailable, "{error:?}");
    until(&local, "the hub unfollows the lagging log", || {
        reads(&local)
            .iter()
            .any(|(_, r)| *r == ReadRequest::Unfollow { req })
    })
    .await;
}

#[tokio::test]
async fn the_cli_cannot_manage_the_hubs_subscriptions() {
    let mut rig = Rig::new();
    let local = connected(&mut rig).await;
    let cli = rig.cli().await;
    for request in [
        ReadRequest::Unfollow { req: 1 },
        ReadRequest::Unsubscribe { sub: 1 },
        ReadRequest::Subscribe { topics: Vec::new() },
    ] {
        cli.send(CliRequest::Read(CliRead {
            broker: None,
            request,
        }))
        .await;
        match cli.reply().await {
            CliReply::Error(e) => assert_eq!(e.code, ProtocolErrorCode::Malformed, "{e:?}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
    settle().await;
    assert!(reads(&local).is_empty(), "{:?}", reads(&local));
}

#[tokio::test]
async fn shutdown_stops_the_hub() {
    let mut rig = Rig::new();
    let (_local, hub) = started(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(CliRequest::Shutdown { source: None }).await;
    assert_eq!(cli.reply().await, CliReply::Stopping);
    tokio::time::timeout(HANG, hub)
        .await
        .expect("the hub never ended")
        .expect("the hub task failed");
}

async fn with_a_second_broker(rig: &mut Rig) -> (FakeBroker, FakeBroker) {
    rig.join("far").await;
    let far = rig.broker(
        "far",
        lr_core::Zone::Remote,
        Script::linux(lr_core::Zone::Remote),
    );
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    until_any(&[&local, &far], "both brokers connect", || {
        local.hellos() == 1 && far.hellos() == 1
    })
    .await;
    settle().await;
    (local, far)
}

#[tokio::test]
async fn another_brokers_answer_to_a_request_number_is_dropped() {
    let mut rig = Rig::new();
    let (local, far) = with_a_second_broker(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(CliRequest::Read(CliRead {
        broker: Some("local".into()),
        request: ReadRequest::HistoryShow {
            job: JobId("j1".into()),
            client: None,
        },
    }))
    .await;
    let req = asked(&local).await;
    let forged = ReadReply::Denied {
        reason: "forged".into(),
    };
    far.send(BrokerToHub::ReadReply(ReadAnswer { req, reply: forged }))
        .await;
    settle().await;
    let real = ReadReply::Denied {
        reason: "from local".into(),
    };
    local
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req,
            reply: real.clone(),
        }))
        .await;
    assert_eq!(
        cli.reply().await,
        CliReply::Read {
            broker: "local".into(),
            reply: real
        }
    );
}

#[tokio::test]
async fn another_brokers_log_chunks_never_reach_the_stream() {
    let mut rig = Rig::new();
    let (local, far) = with_a_second_broker(&mut rig).await;
    let cli = rig.cli().await;
    cli.send(log(false)).await;
    let req = asked(&local).await;
    far.send(chunk(req, "forged\n", true)).await;
    settle().await;
    local.send(chunk(req, "real\n", true)).await;
    assert_eq!(
        cli.reply().await,
        CliReply::LogChunk {
            broker: "local".into(),
            text: "real\n".into(),
            end: true
        }
    );
}

fn listed(name: &str) -> RunnerInfo {
    let caps = common::broker::caps(&["linux"], None);
    RunnerInfo {
        name: name.into(),
        online: true,
        caps,
        last_seen: None,
        free_mem_mb: 0,
        free_cpu: 0,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: None,
        silent_for_s: None,
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        zone: None,
        unmanaged: None,
        reconnecting: false,
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
    }
}

async fn relayed_speeds(rig: &mut Rig, runners: Vec<RunnerInfo>) -> Vec<(Option<u32>, bool)> {
    let local = connected(rig).await;
    let cli = rig.cli().await;
    cli.send(CliRequest::Read(CliRead {
        broker: Some("local".into()),
        request: ReadRequest::Runners,
    }))
    .await;
    let req = asked(&local).await;
    local
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req,
            reply: ReadReply::Runners {
                runners,
                pools: Vec::new(),
            },
        }))
        .await;
    match cli.reply().await {
        CliReply::Read {
            reply: ReadReply::Runners { runners, .. },
            ..
        } => runners
            .into_iter()
            .map(|r| (r.speed_milli, r.speed_manual))
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_runners_of_this_machine_are_always_of_speed_one() {
    let mut rig = Rig::new();
    let text =
        "[own]\n\"local:r2\" = 0.25\n[measured]\n\"local:r1\" = { speed = 0.5, bench = 1 }\n";
    rig.files
        .write(&speeds_file(), text.as_bytes())
        .await
        .unwrap();
    let speeds = relayed_speeds(&mut rig, vec![listed("local:r1"), listed("r2")]).await;
    assert_eq!(speeds, [(Some(1000), false), (Some(1000), false)]);
}

#[tokio::test]
async fn a_runner_of_another_machine_on_the_local_broker_has_its_speed() {
    let mut rig = Rig::new();
    let text = "[own]\n\"local:vm\" = 0.25\n";
    rig.files
        .write(&speeds_file(), text.as_bytes())
        .await
        .unwrap();
    let away = |name: &str| RunnerInfo {
        other_machine: true,
        ..listed(name)
    };
    let speeds = relayed_speeds(&mut rig, vec![away("vm"), away("vm2"), listed("r2")]).await;
    assert_eq!(
        speeds,
        [(Some(250), true), (None, false), (Some(1000), false)]
    );
}

#[test]
fn an_own_value_replaces_the_measured_one_and_an_old_test_is_not_applied() {
    let text = format!(
        "[own]\n\"far:r1\" = 9.0\n[measured]\n\"far:r1\" = {{ speed = 0.5, bench = {BENCH_VERSION} }}\n\"far:r2\" = {{ speed = 0.8, bench = {BENCH_VERSION}, loaded = true }}\n\"far:r3\" = {{ speed = 0.5, bench = {} }}\n",
        BENCH_VERSION + 1
    );
    let speeds = lr_hub::parse_speeds(&text).unwrap();
    assert_eq!(speeds.applied("far", "r1"), Some(9000));
    assert_eq!(speeds.applied("far", "local:r2"), Some(800));
    assert_eq!(speeds.applied("far", "r3"), None);
    assert_eq!(speeds.applied("far", "r4"), None);
    assert_eq!(speeds.applied("local", "r1"), None);
    assert_eq!(lr_hub::parse_speeds(&speeds.render()).unwrap(), speeds);
}

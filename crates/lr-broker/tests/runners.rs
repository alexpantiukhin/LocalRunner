mod common;

use common::harness::*;
use lr_abstractions::{BrokerStore, RunnerState};
use lr_broker::BusEvent;
use lr_core::Zone;
use lr_proto::*;
use std::time::Duration;

fn error(m: BrokerToHub) -> ProtocolError {
    match m {
        BrokerToHub::Error(e) => e,
        other => panic!("expected error, got {other:?}"),
    }
}

async fn runner_event(h: &mut Harness) -> QueueEvent {
    loop {
        let BusEvent { event, .. } = h.events.recv().await.unwrap();
        if matches!(
            event,
            QueueEvent::RunnerOnline { .. } | QueueEvent::RunnerOffline { .. }
        ) {
            return event;
        }
    }
}

#[tokio::test]
async fn runner_hello_registers_it_online() {
    let mut h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let row = h.store.runners().await.unwrap();
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].state, RunnerState::Online);
    assert_eq!(row[0].machine_name, "r1");
    assert!(row[0].platforms.contains("linux"));
    assert_eq!(
        runner_event(&mut h).await,
        QueueEvent::RunnerOnline { name: "r1".into() }
    );
}

#[tokio::test]
async fn runner_disconnect_marks_it_offline() {
    let mut h = Harness::start("");
    let r = h.member_runner("r1", "10.0.0.7", linux()).await;
    runner_event(&mut h).await;
    r.close().await;
    assert_eq!(
        runner_event(&mut h).await,
        QueueEvent::RunnerOffline { name: "r1".into() }
    );
    assert_eq!(
        h.store.runners().await.unwrap()[0].state,
        RunnerState::Offline
    );
}

#[tokio::test]
async fn bye_marks_the_runner_offline() {
    let mut h = Harness::start("");
    let r = h.member_runner("r1", "10.0.0.7", linux()).await;
    runner_event(&mut h).await;
    r.send(&RunnerToBroker::Bye(Bye { reason: None })).await;
    assert_eq!(
        runner_event(&mut h).await,
        QueueEvent::RunnerOffline { name: "r1".into() }
    );
}

#[tokio::test]
async fn silent_connection_is_dropped_after_three_missed_heartbeats() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    h.clock.advance(Duration::from_secs(30));
    hub.send(&HubToBroker::Heartbeat).await;
    hub.until_runner("r1", true).await;
    h.clock.advance(Duration::from_secs(14));
    hub.until_runner("r1", true).await;
    h.clock.advance(Duration::from_secs(1));
    hub.until_runner("r1", false).await;
    assert!(r.closed().await);
    assert_eq!(
        h.store.runners().await.unwrap()[0].state,
        RunnerState::Offline
    );
}

#[tokio::test]
async fn heartbeat_keeps_the_runner_online() {
    let h = Harness::start("");
    let r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    for _ in 0..4 {
        h.clock.advance(Duration::from_secs(15));
        r.send(&RunnerToBroker::Heartbeat { load: None }).await;
        hub.send(&HubToBroker::Heartbeat).await;
        hub.until_runner("r1", true).await;
    }
    let row = &h.store.runners().await.unwrap()[0];
    assert_eq!(row.state, RunnerState::Online);
    assert_eq!(row.last_seen, Some(lr_core::Timestamp(START + 60_000)));
}

#[tokio::test]
async fn broker_sends_heartbeat_every_15_s() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    h.clock.advance(Duration::from_secs(15));
    let v = r.raw().await.unwrap();
    assert_eq!(v["type"], "heartbeat");
    h.clock.advance(Duration::from_secs(15));
    let v = r.raw().await.unwrap();
    assert_eq!(v["type"], "heartbeat");
}

#[tokio::test]
async fn welcome_carries_heartbeat_interval_and_lost_kill_time() {
    let h = Harness::start("");
    let mut c = h.connect_local("alex").await;
    c.send(&hello("r1", Some(linux()))).await;
    let w = c.welcome().await;
    assert_eq!(w.heartbeat_s, 15);
    assert_eq!(w.broker_lost_kill_s, Some(180));
    assert_eq!(w.zone, Some(Zone::Local));
    let h = Harness::start("[grace]\nlost_min = 5\n");
    let mut c = h.connect_local("alex").await;
    c.send(&hello("r1", Some(linux()))).await;
    assert_eq!(c.welcome().await.broker_lost_kill_s, Some(300));
}

#[tokio::test]
async fn welcome_reports_the_zone_of_the_peer_address() {
    let h = Harness::start("[networks]\nhome = [\"10.0.0.0/24\"]\n");
    let key = h.seed("hub1", lr_abstractions::MachineKind::Hub, "").await;
    let mut lan = h.dial(member_peer(&key, "10.0.0.5")).await;
    lan.send(&hello("hub1", None)).await;
    assert_eq!(lan.welcome().await.zone, Some(Zone::Lan));
    let key = h.seed("hub2", lr_abstractions::MachineKind::Hub, "").await;
    let mut far = h.dial(member_peer(&key, "172.16.0.5")).await;
    far.send(&hello("hub2", None)).await;
    assert_eq!(far.welcome().await.zone, Some(Zone::Remote));
}

#[tokio::test]
async fn runner_name_held_by_another_machine_is_refused() {
    let h = Harness::start("");
    let _a = h.member_runner("r1", "10.0.0.7", linux()).await;
    let key = h
        .seed("other", lr_abstractions::MachineKind::Runner, "")
        .await;
    let mut b = h.dial(member_peer(&key, "10.0.0.8")).await;
    b.send(&hello("r1", Some(linux()))).await;
    assert_eq!(error(b.hub().await).code, ProtocolErrorCode::Unauthorized);
    assert!(b.closed().await);
}

#[tokio::test]
async fn incompatible_major_version_is_refused() {
    let h = Harness::start("");
    let mut c = h.connect_local("alex").await;
    c.send(&HubToBroker::Hello(Hello {
        version: Version { major: 3, minor: 0 },
        name: "hub".into(),
        capabilities: None,
        slot_only: false,
    }))
    .await;
    let e = error(c.hub().await);
    assert_eq!(e.code, ProtocolErrorCode::UnsupportedVersion);
    assert_eq!(e.supported, Some(PROTOCOL_VERSION));
    assert!(c.closed().await);
}

#[tokio::test]
async fn local_user_not_in_the_list_is_refused() {
    let h = Harness::start("");
    let mut c = h.connect_local("eve").await;
    c.send(&hello("hub", None)).await;
    assert_eq!(error(c.hub().await).code, ProtocolErrorCode::Unauthorized);
    assert!(c.closed().await);
}

#[tokio::test]
async fn admin_message_over_the_network_is_refused() {
    let h = Harness::start("");
    let mut hub = h.member_hub("hub1", "", "10.0.0.5").await;
    hub.send_raw("{\"type\":\"policy_reload\"}").await;
    assert_eq!(
        error(hub.hub().await).code,
        ProtocolErrorCode::AdminOverNetwork
    );
}

#[tokio::test]
async fn first_message_must_be_hello() {
    let h = Harness::start("");
    let mut c = h.connect_local("alex").await;
    c.send(&HubToBroker::Heartbeat).await;
    assert_eq!(error(c.hub().await).code, ProtocolErrorCode::Malformed);
    assert!(c.closed().await);
}

#[tokio::test]
async fn hub_key_cannot_register_a_runner() {
    let h = Harness::start("");
    let key = h.seed("hub1", lr_abstractions::MachineKind::Hub, "").await;
    let mut c = h.dial(member_peer(&key, "10.0.0.5")).await;
    c.send(&hello("hub1", Some(linux()))).await;
    assert_eq!(error(c.hub().await).code, ProtocolErrorCode::Unauthorized);
    assert!(c.closed().await);
}

#[tokio::test]
async fn a_runner_key_registers_only_the_name_it_joined_with() {
    let h = Harness::start("");
    let key = h.seed("r1", lr_abstractions::MachineKind::Runner, "").await;
    let mut c = h.dial(member_peer(&key, "10.0.0.5")).await;
    c.send(&hello("r2", Some(linux()))).await;
    assert_eq!(error(c.hub().await).code, ProtocolErrorCode::Unauthorized);
    assert!(c.closed().await);
    assert!(h
        .store
        .runners()
        .await
        .unwrap()
        .iter()
        .all(|r| r.name != "r2"));
}

#[tokio::test]
async fn joining_connection_is_refused_without_a_registry() {
    let h = Harness::start("");
    let mut c = h
        .dial(lr_abstractions::Peer {
            endpoint: lr_core::Endpoint::Addr(ip("10.0.0.5")),
            key: Some("fresh".into()),
            access: lr_abstractions::PeerAccess::Joining,
        })
        .await;
    c.send(&hello("x", None)).await;
    assert_eq!(error(c.hub().await).code, ProtocolErrorCode::Unauthorized);
    assert!(c.closed().await);
}

#[tokio::test]
async fn runner_reconnect_replaces_the_old_connection() {
    let h = Harness::start("");
    let mut old = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut new = h.dial(member_peer("pk-r1", "10.0.0.7")).await;
    new.send(&hello("r1", Some(linux()))).await;
    new.welcome().await;
    assert!(old.closed().await);
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("r1", true).await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    assert_eq!(new.assign().await.job, lr_core::JobId("j1".into()));
    assert_eq!(
        h.store.runners().await.unwrap()[0].state,
        RunnerState::Online
    );
}

#[tokio::test]
async fn hub_heartbeat_updates_the_machine_last_seen() {
    let h = Harness::start("");
    let mut hub = h.member_hub("hub1", "", "10.0.0.5").await;
    h.clock.advance(Duration::from_secs(15));
    hub.send(&HubToBroker::Heartbeat).await;
    hub.sync().await;
    let m = h.store.machine_by_key("pk-hub1").await.unwrap().unwrap();
    assert_eq!(m.last_seen, Some(lr_core::Timestamp(START + 15_000)));
}

#[tokio::test]
async fn hub_bye_closes_the_connection() {
    let h = Harness::start("");
    let mut hub = h.local_hub("alex").await;
    hub.send(&HubToBroker::Bye(Bye { reason: None })).await;
    assert!(hub.closed().await);
}

#[tokio::test]
async fn unknown_message_type_of_a_newer_minor_version_is_skipped() {
    let h = Harness::start("");
    let mut hub = h.local_hub("alex").await;
    hub.send_raw("{\"type\":\"future_message\",\"x\":1}").await;
    let before = hub.sync().await;
    assert!(before.is_empty(), "{before:?}");
}

async fn until_liveness(hub: &mut Conn, name: &str, want: RunnerLiveness) -> RunnerInfo {
    for _ in 0..200 {
        if let ReadReply::Runners { runners, .. } = hub.read(ReadRequest::Runners).await {
            if let Some(r) = runners
                .into_iter()
                .find(|r| r.name == name && r.liveness == Some(want))
            {
                return r;
            }
        }
        tokio::task::yield_now().await;
    }
    panic!("runner {name} never became {want:?}");
}

async fn reconnect_with_replay(h: &Harness, name: &str, addr: &str) -> Conn {
    let mut c = h.dial(member_peer(&format!("pk-{name}"), addr)).await;
    c.send(&hello(name, Some(linux()))).await;
    c.welcome().await;
    c.send(&RunnerToBroker::Resume(Resume {
        points: Vec::new(),
        incomplete: false,
    }))
    .await;
    c
}

#[tokio::test]
async fn a_runner_that_only_reconnects_without_heartbeats_turns_stale_then_offline() {
    let h = Harness::start("");
    let mut conn = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    let info = until_liveness(&mut hub, "r1", RunnerLiveness::Online).await;
    assert_eq!(info.silent_for_s, Some(0));
    for _ in 0..3 {
        h.clock.advance(Duration::from_secs(10));
        hub.send(&HubToBroker::Heartbeat).await;
        conn = reconnect_with_replay(&h, "r1", "10.0.0.7").await;
    }
    let info = until_liveness(&mut hub, "r1", RunnerLiveness::Stale).await;
    assert_eq!(info.silent_for_s, Some(30));
    assert!(info.online);
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    conn.quiet().await;
    for _ in 0..2 {
        h.clock.advance(Duration::from_secs(10));
        hub.send(&HubToBroker::Heartbeat).await;
        conn = reconnect_with_replay(&h, "r1", "10.0.0.7").await;
    }
    let info = until_liveness(&mut hub, "r1", RunnerLiveness::Offline).await;
    assert_eq!(info.silent_for_s, Some(50));
    assert!(!info.online);
    conn.quiet().await;
}

#[tokio::test]
async fn a_heartbeat_counts_as_being_heard() {
    let h = Harness::start("");
    let r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    h.clock.advance(Duration::from_secs(25));
    hub.send(&HubToBroker::Heartbeat).await;
    until_liveness(&mut hub, "r1", RunnerLiveness::Stale).await;
    r.send(&RunnerToBroker::Heartbeat { load: None }).await;
    let info = until_liveness(&mut hub, "r1", RunnerLiveness::Online).await;
    assert_eq!(info.silent_for_s, Some(0));
}

#[tokio::test]
async fn a_stale_runner_is_not_given_an_order() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    h.clock.advance(Duration::from_secs(25));
    hub.send(&HubToBroker::Heartbeat).await;
    until_liveness(&mut hub, "r1", RunnerLiveness::Stale).await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    r.quiet().await;
    r.send(&RunnerToBroker::Heartbeat { load: None }).await;
    assert_eq!(r.assign().await.job, lr_core::JobId("j1".into()));
}

fn declares_service(service_mb: u64) -> WireCapabilities {
    let mut c = linux();
    c.mem_mb = 65536;
    c.services
        .insert("build-daemon".into(), WireServiceStatus::Available);
    c.service_mem_mb.insert("build-daemon".into(), service_mb);
    c
}

#[tokio::test]
async fn a_warm_service_on_a_stale_runner_does_not_make_an_order_look_cheaper() {
    let h = Harness::start("[[rule]]\nname = \"small\"\nquota = { max_mem_mb = 6000 }\n");
    let mut r1 = h
        .member_runner("r1", "10.0.0.7", declares_service(4096))
        .await;
    let warm = h
        .member_runner("r2", "10.0.0.8", declares_service(4096))
        .await;
    warm.send(&RunnerToBroker::ServicesReport(ServicesReport {
        services: vec![ServiceReport {
            name: "build-daemon".into(),
            state: ServiceState::Idle,
            mem_mb: 4096,
            remaining_s: Some(600),
        }],
    }))
    .await;
    let mut r3 = h
        .member_runner("r3", "10.0.0.9", declares_service(4096))
        .await;
    let mut hub = h.local_hub("alex").await;
    h.clock.advance(Duration::from_secs(25));
    r1.send(&RunnerToBroker::Heartbeat { load: None }).await;
    r3.send(&RunnerToBroker::Heartbeat { load: None }).await;
    hub.send(&HubToBroker::Heartbeat).await;
    until_liveness(&mut hub, "r2", RunnerLiveness::Stale).await;
    until_liveness(&mut hub, "r1", RunnerLiveness::Online).await;
    until_liveness(&mut hub, "r3", RunnerLiveness::Online).await;

    hub.send(&order("j0", req(1000, 1, 600))).await;
    assert_eq!(hub.accepted().await.waiting, None);
    let first = tokio::select! {
        a = r1.assign() => (a, 1),
        a = r3.assign() => (a, 3),
    };
    assert_eq!(first.0.job, lr_core::JobId("j0".into()));

    let mut j1 = req(1500, 1, 600);
    j1.services = vec!["build-daemon".into()];
    hub.send(&order("j1", j1)).await;
    let waiting = hub
        .accepted()
        .await
        .waiting
        .expect("j1 with its cold service exceeds the quota");
    assert!(waiting.contains("small"), "{waiting}");
    if first.1 == 1 {
        r3.quiet().await;
    } else {
        r1.quiet().await;
    }
}

#[tokio::test]
async fn a_runner_that_reports_a_container_shows_it_in_the_runner_list() {
    let h = Harness::start("");
    let mut boxed = linux();
    boxed.environment = Some(RunnerEnvironment::Container);
    let _in_box = h.member_runner("in-box", "10.0.0.7", boxed).await;
    let _on_host = h.member_runner("on-host", "10.0.0.8", linux()).await;
    let mut hub = h.local_hub("alex").await;
    until_liveness(&mut hub, "in-box", RunnerLiveness::Online).await;
    until_liveness(&mut hub, "on-host", RunnerLiveness::Online).await;
    let ReadReply::Runners { runners, .. } = hub.read(ReadRequest::Runners).await else {
        panic!("expected the runner list");
    };
    let environment = |name: &str| {
        runners
            .iter()
            .find(|r| r.name == name)
            .unwrap()
            .caps
            .environment
    };
    assert_eq!(environment("in-box"), Some(RunnerEnvironment::Container));
    assert_eq!(environment("on-host"), None);
}

#[tokio::test]
async fn a_broker_listening_in_a_container_still_knows_the_networks_it_stands_in() {
    let h = Harness::start(
        "[listen]\naddress = \"container\"\n\n[networks]\nlan = [\"127.0.0.0/8\"]\n",
    );
    let _r1 = h.local_runner("alex", "r1", linux()).await;
    let mut hub = h.member_hub("m1", "ci-box", "127.0.0.5").await;
    let reply = hub.read(ReadRequest::Runners).await;
    let ReadReply::Runners { runners, .. } = reply else {
        panic!("expected runners, got {reply:?}")
    };
    assert_eq!(runners[0].zone, Some(Zone::Lan), "{runners:?}");
}

mod common;

use common::broker::{caps, OnOrder, Script};
use common::*;
use lr_abstractions::HubStore;
use lr_core::{JobId, JobState, Zone};
use lr_hub::ZoneQuery;
use lr_proto::{
    BrokerToHub, CancelRequest, CancelTarget, CapabilitiesReply, CliReply, CliRequest, HubToBroker,
    ProtocolError, ProtocolErrorCode, ReasonCode, RejectReason, RunnerCaps,
};

fn no_runner() -> ReasonCode {
    ReasonCode::Rejected(RejectReason::NoMatchingRunner)
}

async fn wait_connected(brokers: &[&common::broker::FakeBroker]) {
    for b in brokers {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
}

#[tokio::test]
async fn broker_choice_follows_order_and_zone_preference() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["far".into(), "lan-b".into(), "lan-a".into()];
    for name in ["far", "lan-a", "lan-b"] {
        rig.join(name).await;
    }
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let lan_a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let lan_b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&far, &lan_a, &lan_b]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan_b, "order placed", || lan_b.orders().len() == 1).await;
    settle().await;
    assert!(
        lan_a.orders().is_empty(),
        "lan-b comes first in [brokers] order"
    );
    assert!(
        far.orders().is_empty(),
        "the nearer zone wins over the order"
    );
    assert_eq!(far.queries(), 0, "the next zone is not queried");
}

#[tokio::test]
async fn reversed_zone_order_prefers_remote() {
    let mut rig = Rig::new();
    rig.policy = staged(r#"[{ by = "zone", order = ["remote", "lan", "local"] }]"#);
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    assert_eq!(lan.queries(), 0);
}

#[tokio::test]
async fn without_a_zone_stage_the_broker_order_decides_across_zones() {
    let mut rig = Rig::new();
    rig.policy = staged("[]");
    rig.policy.brokers.order = vec!["far".into(), "lan-a".into()];
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    settle().await;
    assert!(lan.orders().is_empty());
}

#[tokio::test]
async fn next_zone_when_nearer_has_no_suitable_runner() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let mut s = Script::linux(Zone::Lan);
    s.runners[0].caps = caps(&["windows"], None);
    let lan = rig.broker("lan-a", Zone::Lan, s);
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    assert_eq!(lan.queries(), 1);
    assert!(lan.orders().is_empty());
}

#[tokio::test]
async fn offline_runner_does_not_count_as_suitable() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let mut s = Script::linux(Zone::Lan);
    s.runners[0].online = false;
    let lan = rig.broker("lan-a", Zone::Lan, s);
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    assert!(lan.orders().is_empty());
}

#[tokio::test]
async fn an_order_whose_only_fitting_runner_is_offline_is_placed_there_and_waits() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let mut s = Script::linux(Zone::Lan);
    s.runners[0].online = false;
    let lan = rig.broker("lan-a", Zone::Lan, s);
    rig.start();
    wait_connected(&[&lan]).await;
    let cli = rig.cli().await;
    let job = cli.submit(submit("remote", Some("linux"))).await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    assert!(rig.active(&job).await.is_some());
}

#[tokio::test]
async fn an_order_that_no_registered_runner_fits_is_still_refused_with_the_figures() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let mut s = Script::linux(Zone::Lan);
    s.runners[0].caps = caps(&["windows"], None);
    s.runners[0].online = false;
    let lan = rig.broker("lan-a", Zone::Lan, s);
    rig.start();
    wait_connected(&[&lan]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, .. } => assert_eq!(code, no_runner()),
        other => panic!("{other:?}"),
    }
    assert!(lan.orders().is_empty());
}

#[tokio::test]
async fn zone_limited_order_never_queries_remote() {
    let mut rig = Rig::new();
    let profiles = PROFILES.replace(
        "platforms = [\"linux\"]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]",
        "platforms = [\"linux\"]\nzones = [\"local\", \"shared\", \"lan\"]",
    );
    rig.files.put(
        &repo_root().join(".localrunner").join("profiles.toml"),
        profiles.as_bytes(),
    );
    rig.join("far").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    rig.start();
    wait_connected(&[&far]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, .. } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::ZoneNotServed))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(far.queries(), 0);
}

#[tokio::test]
async fn all_zones_queried_at_once_with_zone_query_all() {
    let mut rig = Rig::new();
    rig.policy.brokers.zone_query = ZoneQuery::All;
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    assert_eq!(far.queries(), 1, "every allowed zone is queried");
    assert!(
        far.orders().is_empty(),
        "the choice still follows the zone order"
    );
}

#[tokio::test]
async fn the_runners_measure_prefers_more_suitable_runners() {
    let mut rig = Rig::new();
    rig.policy = staged(MOST_RUNNERS);
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let mut s = Script::linux(Zone::Lan);
    s.runners.push(RunnerCaps {
        name: "r2".into(),
        online: true,
        zone: Zone::Lan,
        caps: caps(&["linux"], None),
    });
    let b = rig.broker("lan-b", Zone::Lan, s);
    rig.start();
    wait_connected(&[&a, &b]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&b, "order placed", || b.orders().len() == 1).await;
    assert!(a.orders().is_empty());
}

#[tokio::test]
async fn rejected_ordinary_order_tries_next_broker() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).on_order(OnOrder::Reject(no_runner(), "busy".into())),
    );
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&a, &b]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&b, "tried the next broker", || b.orders().len() == 1).await;
    assert_eq!(a.orders().len(), 1);
    assert_eq!(
        b.orders()[0].seq,
        1,
        "the stream restarts at the new broker"
    );
    settle().await;
    assert!(rig.pending().await.is_empty());
    assert_eq!(
        rig.active(&job).await.unwrap().broker.as_deref(),
        Some("lan-b")
    );
}

#[tokio::test]
async fn rejection_by_two_brokers_names_the_reason_of_each() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let secret = ReasonCode::Rejected(RejectReason::SecretNotAllowed);
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .on_order(OnOrder::Reject(no_runner(), "no runner has tag x".into())),
    );
    let b = rig.broker(
        "lan-b",
        Zone::Lan,
        Script::linux(Zone::Lan).on_order(OnOrder::Reject(
            secret.clone(),
            "secret s is not allowed for label dev".into(),
        )),
    );
    rig.start();
    wait_connected(&[&a, &b]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, secret);
            assert_eq!(
                detail,
                "broker lan-a: no runner has tag x; broker lan-b: secret s is not allowed for label dev"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn rejection_by_every_broker_reaches_the_waiting_cli() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).on_order(OnOrder::Reject(no_runner(), "12288 > 8192".into())),
    );
    rig.start();
    wait_connected(&[&a]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    let job = cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, no_runner());
            assert!(detail.contains("12288 > 8192"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    assert!(rig.active(&job).await.is_none());
}

#[tokio::test]
async fn a_broker_that_says_it_would_refuse_the_order_is_not_chosen() {
    let secret = ReasonCode::Rejected(RejectReason::SecretNotAllowed);
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).refuses_the_probe(secret, "secret x is not allowed"),
    );
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&a, &b]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&b, "placed at the broker that takes it", || {
        b.orders().len() == 1
    })
    .await;
    assert!(
        a.orders().is_empty(),
        "the refusing broker was never sent the order"
    );
}

#[tokio::test]
async fn when_every_broker_says_it_would_refuse_the_order_the_cli_gets_the_reason_of_each() {
    let secret = ReasonCode::Rejected(RejectReason::SecretNotAllowed);
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).refuses_the_probe(secret.clone(), "secret x: not for dev"),
    );
    let b = rig.broker(
        "lan-b",
        Zone::Lan,
        Script::linux(Zone::Lan).refuses_the_probe(secret.clone(), "secret x: not on this one"),
    );
    rig.start();
    wait_connected(&[&a, &b]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    let job = cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, secret);
            assert!(
                detail.contains("broker lan-a: secret x: not for dev"),
                "{detail}"
            );
            assert!(
                detail.contains("broker lan-b: secret x: not on this one"),
                "{detail}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(a.orders().is_empty() && b.orders().is_empty());
    assert!(rig.active(&job).await.is_none());
}

#[tokio::test]
async fn a_local_only_order_rejected_by_the_local_broker_does_not_search_replacement() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let local = rig.local_broker(Script::local_runner().on_order(OnOrder::Reject(
        ReasonCode::Rejected(RejectReason::NoMatchingRunner),
        "no runner".into(),
    )));
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&local, &lan]).await;
    let cli = rig.cli().await;
    let mut req = submit("local-only", None);
    req.wait = true;
    let job = cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, .. } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::NoMatchingRunner))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(local.orders().len(), 1);
    assert_eq!(lan.queries(), 0);
    assert!(lan.orders().is_empty());
    assert!(rig.active(&job).await.is_none());
}

#[tokio::test]
async fn a_returned_local_only_order_ends_with_the_hint() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    wait_connected(&[&local]).await;
    let cli = rig.cli().await;
    let mut req = submit("local-only", None);
    req.wait = true;
    let job = cli.submit(req).await;
    until(&local, "accepted", || local.orders().len() == 1).await;
    settle().await;
    local
        .returned(&job, ReasonCode::Rejected(RejectReason::NoMatchingRunner))
        .await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::NoMatchingRunner));
            assert!(detail.contains("up"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(local.orders().len(), 1);
}

#[tokio::test]
async fn returned_ordinary_order_goes_to_another_broker_at_seq_one() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&a, &b]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&a, "accepted by a", || a.orders().len() == 1).await;
    settle().await;
    rig.step(7).await;
    a.returned(&job, ReasonCode::RunnerRemoved).await;
    until(&b, "replacement at b", || b.orders().len() == 1).await;
    assert_eq!(b.orders()[0].seq, 1);
    assert_eq!(
        b.orders()[0].spec.enqueued_at.0,
        START,
        "age survives re-brokering"
    );
    assert_ne!(b.orders()[0].spec.enqueued_at.0, START + 7_000);
    settle().await;
    b.started(&job).await;
    settle().await;
    assert_eq!(
        rig.active(&job).await.unwrap().last_seq,
        1,
        "b's stream starts at 1"
    );
    b.result(&job, JobState::Passed, Some(0)).await;
    settle().await;
    assert!(rig.active(&job).await.is_none());
}

#[tokio::test]
async fn unavailable_broker_retries_then_rejects_naming_it() {
    let mut rig = Rig::new();
    rig.policy.brokers.query_attempts = 2;
    rig.policy.brokers.query_retry_s = 5;
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    let mut other = Script::linux(Zone::Lan);
    other.runners[0].caps = caps(&["windows"], None);
    let b = rig.broker("lan-b", Zone::Lan, other);
    rig.start();
    wait_connected(&[&a, &b]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    rig.step(3).await;
    assert_eq!(a.queries(), 1);
    rig.step(4).await;
    assert_eq!(
        a.queries(),
        1,
        "pause query_retry_s before the next attempt"
    );
    rig.step(1).await;
    assert_eq!(a.queries(), 2);
    rig.step(3).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::BrokersUnreachable));
            assert!(detail.contains("lan-a"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    assert!(a.orders().is_empty() && b.orders().is_empty());
}

#[tokio::test]
async fn an_order_between_its_query_attempts_does_not_hold_up_the_next_one() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    let mut small = Script::linux(Zone::Lan);
    small.runners[0].caps.mem_mb = 1024;
    let b = rig.broker("lan-b", Zone::Lan, small);
    rig.start();
    wait_connected(&[&a, &b]).await;
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    let mut light = submit("remote", Some("linux"));
    light.mem_mb = Some(512);
    let second = cli.submit(light).await;
    settle().await;
    assert_eq!(a.queries(), 1, "the second order waits for its turn");
    rig.step(3).await;
    assert_eq!(a.queries(), 2);
    rig.step(3).await;
    let placed: Vec<JobId> = b.orders().into_iter().map(|o| o.job).collect();
    assert_eq!(placed, [second], "the first order still pauses");
    assert_eq!(a.queries(), 2);
}

#[tokio::test]
async fn an_order_cancelled_before_its_turn_asks_no_broker() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    rig.start();
    wait_connected(&[&a]).await;
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    let second = cli.submit(submit("remote", Some("linux"))).await;
    cli.send(cancel(&second)).await;
    assert!(matches!(cli.reply().await, CliReply::Cancelled { .. }));
    rig.step(4).await;
    assert_eq!(a.queries(), 1);
}

fn cancel(job: &JobId) -> CliRequest {
    CliRequest::Cancel(CancelRequest {
        target: CancelTarget::Job(job.clone()),
        actor: identity("agent"),
        force: false,
        reason: None,
    })
}

#[tokio::test]
async fn an_order_cancelled_in_its_turn_lets_the_next_one_ask_at_once() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    rig.start();
    wait_connected(&[&a]).await;
    let cli = rig.cli().await;
    let first = cli.submit(submit("remote", Some("linux"))).await;
    cli.submit(submit("remote", Some("linux"))).await;
    settle().await;
    assert_eq!(a.queries(), 1);
    cli.send(cancel(&first)).await;
    assert!(matches!(cli.reply().await, CliReply::Cancelled { .. }));
    settle().await;
    assert_eq!(a.queries(), 2, "no time passed");
}

struct Quiet {
    rig: Rig,
    a: common::broker::FakeBroker,
    b: common::broker::FakeBroker,
}

/// Broker `lan-a` is connected and does not answer queries, the runner of `lan-b` has 1024 MB.
async fn one_silent_broker() -> Quiet {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    let mut small = Script::linux(Zone::Lan);
    small.runners[0].caps.mem_mb = 1024;
    let b = rig.broker("lan-b", Zone::Lan, small);
    rig.start();
    wait_connected(&[&a, &b]).await;
    Quiet { rig, a, b }
}

fn light() -> lr_proto::SubmitRequest {
    let mut req = submit("remote", Some("linux"));
    req.mem_mb = Some(512);
    req
}

#[tokio::test]
async fn a_silent_broker_delays_a_burst_once() {
    let q = one_silent_broker().await;
    let cli = q.rig.cli().await;
    for _ in 0..20 {
        cli.submit(light()).await;
    }
    settle().await;
    assert!(q.b.orders().is_empty(), "the first order waits for lan-a");
    q.rig.step(3).await;
    until(&q.b, "all placed after one timeout", || {
        q.b.orders().len() == 20
    })
    .await;
    assert_eq!(q.a.queries(), 20, "it is still asked about each");
}

#[tokio::test]
async fn a_late_answer_makes_the_hub_wait_for_the_broker_again() {
    let q = one_silent_broker().await;
    let cli = q.rig.cli().await;
    cli.submit(light()).await;
    q.rig.step(3).await;
    cli.submit(light()).await;
    settle().await;
    assert_eq!(q.b.orders().len(), 2, "not waited for a second time");
    let req =
        q.a.received()
            .into_iter()
            .find_map(|m| match m {
                HubToBroker::CapabilitiesQuery(q) => Some(q.req),
                _ => None,
            })
            .unwrap();
    q.a.send(BrokerToHub::CapabilitiesReply(CapabilitiesReply {
        req,
        zone: Zone::Lan,
        runners: Vec::new(),
        start_now: None,
        refusal: None,
        load: None,
        more_loads: Vec::new(),
        leftover: None,
        wait: None,
    }))
    .await;
    settle().await;
    cli.submit(light()).await;
    settle().await;
    assert_eq!(
        q.b.orders().len(),
        2,
        "lan-a answers again: it is waited for"
    );
    q.rig.step(3).await;
    assert_eq!(q.b.orders().len(), 3);
}

#[tokio::test]
async fn a_silent_broker_is_waited_for_again_after_the_cool_down() {
    let q = one_silent_broker().await;
    let cli = q.rig.cli().await;
    cli.submit(light()).await;
    q.rig.step(3).await;
    assert_eq!(q.b.orders().len(), 1);
    q.rig.step(29).await;
    cli.submit(light()).await;
    settle().await;
    assert_eq!(q.b.orders().len(), 2, "within ten query timeouts");
    q.rig.step(1).await;
    cli.submit(light()).await;
    settle().await;
    assert_eq!(q.b.orders().len(), 2, "after them it is waited for");
    q.rig.step(3).await;
    assert_eq!(q.b.orders().len(), 3);
}

#[tokio::test]
async fn an_order_that_fits_only_a_silent_broker_gets_there_when_it_answers() {
    let q = one_silent_broker().await;
    let cli = q.rig.cli().await;
    cli.submit(light()).await;
    let heavy = cli.submit(submit("remote", Some("linux"))).await;
    q.rig.step(3).await;
    assert_eq!((q.a.queries(), q.b.orders().len()), (2, 1));
    q.a.set(|s| s.answer_queries = true);
    q.rig.step(17).await;
    let placed: Vec<JobId> = q.a.orders().into_iter().map(|o| o.job).collect();
    assert_eq!(placed, [heavy]);
}

#[tokio::test]
async fn an_order_that_fits_only_a_silent_broker_keeps_all_its_attempts() {
    let q = one_silent_broker().await;
    q.rig.cli().await.submit(light()).await;
    let cli = q.rig.cli().await;
    let mut heavy = submit("remote", Some("linux"));
    heavy.wait = true;
    let job = cli.submit(heavy).await;
    q.rig.step(3 + 3 + 5 + 3 + 5).await;
    assert!(
        q.rig.active(&job).await.is_some(),
        "as long as an awaited one"
    );
    q.rig.step(4).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::BrokersUnreachable));
            assert!(detail.contains("lan-a"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_order_sees_a_broker_that_connected_before_its_turn() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    rig.start();
    wait_connected(&[&a]).await;
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    let second = cli.submit(submit("remote", Some("linux"))).await;
    settle().await;
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.step(2).await;
    assert!(b.resumed(), "connected while the first order is probed");
    rig.step(4).await;
    let placed: Vec<JobId> = b.orders().into_iter().map(|o| o.job).collect();
    assert_eq!(placed, [second]);
}

#[tokio::test]
async fn mismatch_rejection_with_figures_when_all_answered() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let mut s = Script::linux(Zone::Lan);
    s.runners[0].caps.mem_mb = 1000;
    let a = rig.broker("lan-a", Zone::Lan, s);
    rig.start();
    wait_connected(&[&a]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, no_runner());
            assert!(
                detail.contains("2048") && detail.contains("1000"),
                "{detail}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn no_broker_answering_keeps_order_waiting_until_connection() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.net.set_reachable("lan-a:7443", false);
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.net.set_reachable("lan-a:7443", false);
    rig.store.set_zone("lan-a", Zone::Lan).await.unwrap();
    rig.start();
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    rig.step(60).await;
    assert!(
        rig.active(&job).await.is_some(),
        "waits instead of a rejection"
    );
    assert_eq!(rig.pending().await.len(), 1);
    rig.net.set_reachable("lan-a:7443", true);
    rig.step(40).await;
    until(&a, "placed once the broker is back", || {
        a.orders().len() == 1
    })
    .await;
}

#[tokio::test]
async fn a_local_only_order_without_a_local_broker_is_rejected() {
    let mut rig = Rig::new();
    rig.start();
    let cli = rig.cli().await;
    cli.send(lr_proto::CliRequest::Submit(submit("local-only", None)))
        .await;
    match cli.reply().await {
        CliReply::Rejected { code, .. } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::NoLocalBroker))
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn local_user_refused_by_broker_rejects_a_local_only_order() {
    let mut rig = Rig::new();
    let mut s = Script::local_runner();
    s.refuse = Some(ProtocolError {
        code: ProtocolErrorCode::Unauthorized,
        message: "OS user alex is not in [[local_user]]".into(),
        supported: None,
    });
    let _local = rig.local_broker(s);
    rig.start();
    let cli = rig.cli().await;
    let mut req = submit("local-only", None);
    req.wait = true;
    cli.submit(req).await;
    rig.step(2).await;
    match cli.reply().await {
        CliReply::Rejected { code, .. } => {
            assert_eq!(code, ReasonCode::Rejected(RejectReason::LocalUserUnknown))
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_farther_broker_that_starts_the_order_now_wins_over_a_busy_nearer_one() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(true),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).start_now(false),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    assert!(lan.orders().is_empty());
    assert_eq!(lan.queries(), 1);
    assert_eq!(far.queries(), 1);
}

#[tokio::test]
async fn the_nearest_broker_wins_when_none_starts_the_order_now() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(false),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).start_now(false),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn a_nearer_broker_that_starts_the_order_now_keeps_it_without_querying_the_next_zone() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(true),
    );
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan).start_now(true));
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    settle().await;
    assert_eq!(far.queries(), 0);
}

#[tokio::test]
async fn a_broker_that_does_not_say_keeps_the_nearest_zone_choice() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(true),
    );
    let lan = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    settle().await;
    assert_eq!(far.queries(), 0);
}

#[tokio::test]
async fn with_zone_query_all_a_farther_broker_that_starts_now_wins_over_a_busy_nearer_one() {
    let mut rig = Rig::new();
    rig.policy.brokers.zone_query = ZoneQuery::All;
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(true),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).start_now(false),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&far, "order placed", || far.orders().len() == 1).await;
    assert!(lan.orders().is_empty());
}

fn needs(secret: &str) -> lr_core::Requirements {
    lr_core::Requirements {
        platform: Some("linux".into()),
        timeout_s: 60,
        mem_mb: 512,
        cpu: 1,
        disk_mb: 0,
        programs: Vec::new(),
        tags: std::collections::BTreeSet::new(),
        exclusive: std::collections::BTreeSet::new(),
        services: Vec::new(),
        secrets: [secret.to_string()].into(),
        cache: Vec::new(),
        zones: None,
        commands: Default::default(),
        variant_gate: Default::default(),
        variant_programs: Vec::new(),
        exclusive_dir: None,
        env: Default::default(),
        hub_values: Vec::new(),
        scaling: None,
    }
}

fn declaring_runner(
    name: &str,
    online: bool,
    version: Option<&str>,
    secrets: &[&str],
) -> RunnerCaps {
    let mut c = caps(&["linux"], None);
    c.version = version.map(str::to_string);
    c.secrets = secrets
        .iter()
        .map(|s| {
            let secret = lr_proto::WireSecret {
                source: "env".into(),
                set: true,
                checked_at: None,
            };
            (s.to_string(), secret)
        })
        .collect();
    RunnerCaps {
        name: name.into(),
        online,
        zone: Zone::Lan,
        caps: c,
    }
}

#[test]
fn a_secret_no_known_runner_declares_fits_none_and_the_figures_name_it() {
    let runners = [
        declaring_runner("r1", true, Some("0.25.0"), &["registry_read"]),
        declaring_runner("r2", false, Some("0.25.0"), &[]),
    ];
    let req = needs("registry_auth");
    let why = lr_hub::select::suitable(&runners, &req).unwrap_err();
    assert!(
        why.contains("r1: secret registry_auth is not declared by the runner"),
        "{why}"
    );
    assert!(!lr_hub::select::fits_when_back(&runners, &req));
}

#[test]
fn a_runner_that_has_not_reported_its_secrets_may_take_the_order_later() {
    let runners = [
        declaring_runner("r1", true, Some("0.25.0"), &["registry_read"]),
        declaring_runner("old", true, Some("0.17.0"), &[]),
    ];
    let req = needs("registry_auth");
    let why = lr_hub::select::suitable(&runners, &req).unwrap_err();
    assert!(
        why.contains("old: the runner has not reported its secrets yet"),
        "{why}"
    );
    assert!(lr_hub::select::fits_when_back(&runners, &req));
}

#[test]
fn an_offline_runner_that_declares_the_secret_fits_when_back() {
    let runners = [declaring_runner(
        "r2",
        false,
        Some("0.25.0"),
        &["registry_auth"],
    )];
    assert!(lr_hub::select::fits_when_back(
        &runners,
        &needs("registry_auth")
    ));
}

#[tokio::test]
async fn an_order_above_the_pool_is_refused_in_one_short_line_per_broker_that_could_run_it() {
    let cpu = ReasonCode::Rejected(RejectReason::PoolCpu);
    let memory = ReasonCode::Rejected(RejectReason::PoolMemory);
    let unmanaged: Vec<String> = (0..20)
        .map(|i| format!("unmanaged-{i}: this runner is unmanaged"))
        .collect();
    let mut rig = Rig::new();
    let names = ["big", "small", "other"];
    rig.policy.brokers.order = names.iter().map(|n| n.to_string()).collect();
    for name in names {
        rig.join(name).await;
    }
    let big = rig.broker(
        "big",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .refuses_the_probe(cpu.clone(), "needs 8 CPU, the pool maximum is 6"),
    );
    let small = rig.broker(
        "small",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .refuses_the_probe(memory, "needs 9000 MB, the pool maximum is 4096"),
    );
    let other = rig.broker(
        "other",
        Zone::Lan,
        Script::linux(Zone::Lan).refuses_the_probe(no_runner(), &unmanaged.join(" | ")),
    );
    rig.start();
    wait_connected(&[&big, &small, &other]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, cpu);
            assert_eq!(
                detail,
                "broker big: needs 8 CPU, the pool maximum is 6\n\
                 broker small: needs 9000 MB, the pool maximum is 4096\n\
                 1 other broker has no runner for it"
            );
            assert_eq!(detail.lines().count(), 3);
            assert!(!detail.contains("unmanaged"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_mixed_refusal_keeps_the_reason_of_every_broker_that_has_a_suitable_runner() {
    let memory = ReasonCode::Rejected(RejectReason::PoolMemory);
    let quota = ReasonCode::Rejected(RejectReason::Quota);
    let mut rig = Rig::new();
    let names = ["big", "capped", "other"];
    rig.policy.brokers.order = names.iter().map(|n| n.to_string()).collect();
    for name in names {
        rig.join(name).await;
    }
    let big = rig.broker(
        "big",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .refuses_the_probe(memory.clone(), "needs 9000 MB, the pool maximum is 4096"),
    );
    let capped = rig.broker(
        "capped",
        Zone::Lan,
        Script::linux(Zone::Lan).refuses_the_probe(quota, "the quota of group dev is 2048 MB"),
    );
    let other = rig.broker(
        "other",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .refuses_the_probe(no_runner(), "unmanaged-1: this runner is unmanaged"),
    );
    rig.start();
    wait_connected(&[&big, &capped, &other]).await;
    let cli = rig.cli().await;
    let mut req = submit("remote", Some("linux"));
    req.wait = true;
    cli.submit(req).await;
    match cli.reply().await {
        CliReply::Rejected { code, detail } => {
            assert_eq!(code, memory);
            assert_eq!(
                detail,
                "broker big: needs 9000 MB, the pool maximum is 4096\n\
                 broker capped: the quota of group dev is 2048 MB\n\
                 1 other broker has no runner for it"
            );
        }
        other => panic!("{other:?}"),
    }
}

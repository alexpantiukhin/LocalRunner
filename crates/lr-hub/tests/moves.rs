mod common;

use common::broker::{OnOrder, OnWithdraw, Script};
use common::*;
use lr_core::Zone;
use lr_proto::{CancelRequest, CancelTarget, CliReply, CliRequest, ReasonCode};

async fn wait_connected(brokers: &[&common::broker::FakeBroker]) {
    for b in brokers {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
}

#[tokio::test]
async fn a_waiting_order_is_asked_back_and_placed_where_it_starts_now() {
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
        Script::linux(Zone::Lan)
            .start_now(false)
            .on_withdraw(OnWithdraw::Return),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed at the nearest broker", || {
        lan.orders().len() == 1
    })
    .await;
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&lan, "withdrawn", || lan.withdraws() == 1).await;
    until(&far, "placed again", || far.orders().len() == 1).await;
}

#[tokio::test]
async fn a_broker_that_would_refuse_the_order_is_not_a_place_to_move_it_to() {
    let secret = ReasonCode::Rejected(lr_proto::RejectReason::SecretNotAllowed);
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote)
            .start_now(true)
            .refuses_the_probe(secret, "secret x is not allowed for label dev"),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .start_now(false)
            .on_withdraw(OnWithdraw::Return),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    rig.leap(40).await;
    assert_eq!(
        lan.withdraws(),
        0,
        "the order is not taken back for nothing"
    );
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn a_broker_that_refused_the_order_at_intake_is_offered_it_again_after_the_exclusion() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let refuse = ReasonCode::Rejected(lr_proto::RejectReason::SecretNotAllowed);
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote)
            .start_now(false)
            .on_order(OnOrder::Reject(refuse, "secret x is not allowed".into())),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .start_now(false)
            .on_withdraw(OnWithdraw::Return),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&far, "the far broker refused it", || {
        far.orders().len() == 1
    })
    .await;
    until(&lan, "the order is back at the first broker", || {
        lan.orders().len() == 2
    })
    .await;
    far.set(|s| s.on_order = OnOrder::Accept);
    rig.leap(200).await;
    assert_eq!(
        far.orders().len(),
        1,
        "no second try while the exclusion lasts"
    );
    rig.leap(120).await;
    for _ in 0..8 {
        if far.orders().len() == 2 {
            break;
        }
        rig.leap(30).await;
    }
    assert_eq!(far.orders().len(), 2, "offered again after the exclusion");
}

#[tokio::test]
async fn nothing_is_asked_back_while_no_other_broker_starts_the_order_now() {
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
    rig.leap(40).await;
    assert_eq!(lan.withdraws(), 0);
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn a_started_order_is_never_asked_back() {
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
    let job = lan.orders()[0].job.clone();
    lan.started(&job).await;
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(40).await;
    assert_eq!(lan.withdraws(), 0);
}

#[tokio::test]
async fn an_order_that_started_before_a_hub_restart_is_never_asked_back() {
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
    let hub = rig.start();
    wait_connected(&[&far, &lan]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    let job = lan.orders()[0].job.clone();
    lan.started(&job).await;
    settle().await;
    let _hub = rig.restart(hub).await;
    until(&lan, "reconnected", || lan.hellos() == 2).await;
    until(&far, "reconnected", || far.hellos() == 2).await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(200).await;
    assert_eq!(lan.withdraws(), 0);
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn a_broker_that_does_not_say_start_now_is_not_asked_to_give_an_order_back() {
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
    rig.leap(40).await;
    assert_eq!(lan.withdraws(), 0);
}

#[tokio::test]
async fn an_order_that_stays_is_asked_again_only_after_the_pause() {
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
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&lan, "asked back", || lan.withdraws() == 1).await;
    rig.leap(40).await;
    assert_eq!(lan.withdraws(), 1, "the order is left alone for 60 s");
    rig.leap(30).await;
    until(&lan, "asked again", || lan.withdraws() == 2).await;
}

#[tokio::test]
async fn a_broker_that_keeps_the_order_is_not_asked_over_and_over() {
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
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&lan, "asked back", || lan.withdraws() == 1).await;
    rig.leap(70).await;
    until(&lan, "asked again", || lan.withdraws() == 2).await;
    rig.leap(600).await;
    assert_eq!(
        lan.withdraws(),
        2,
        "after two answers that keep the order the hub stops asking"
    );
}

#[tokio::test]
async fn an_order_the_broker_no_longer_holds_is_closed_as_lost_and_not_asked_again() {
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
        Script::linux(Zone::Lan)
            .start_now(false)
            .on_withdraw(OnWithdraw::NotWaiting),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    let cli = rig.cli().await;
    let job = cli.submit(submit("remote", Some("linux"))).await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&lan, "asked back", || lan.withdraws() == 1).await;
    rig.leap(10).await;
    cli.send(CliRequest::Wait { job: job.clone() }).await;
    match cli.reply().await {
        CliReply::Exit { state, reason, .. } => {
            assert_eq!(state, lr_core::JobState::Lost);
            assert_eq!(reason, Some(ReasonCode::BrokerUnavailable));
        }
        other => panic!("{other:?}"),
    }
    rig.leap(120).await;
    assert_eq!(lan.withdraws(), 1, "a closed order is not asked for again");
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn an_order_limited_to_the_local_zone_is_never_asked_back() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner().start_now(false));
    rig.join("far").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).start_now(true),
    );
    rig.start();
    wait_connected(&[&local, &far]).await;
    rig.cli().await.submit(submit("local-only", None)).await;
    until(&local, "order placed", || local.orders().len() == 1).await;
    rig.leap(40).await;
    assert_eq!(local.withdraws(), 0);
}

#[tokio::test]
async fn a_cancel_while_the_order_is_asked_back_wins_over_the_move() {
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
    let cli = rig.cli().await;
    let job = cli.submit(submit("remote", Some("linux"))).await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&lan, "asked back", || lan.withdraws() == 1).await;
    cli.send(CliRequest::Cancel(CancelRequest {
        actor: identity("agent"),
        target: CancelTarget::Job(job.clone()),
        force: false,
        reason: None,
    }))
    .await;
    assert!(matches!(cli.reply().await, CliReply::Cancelled { .. }));
    lan.returned(&job, ReasonCode::Moved).await;
    settle().await;
    assert!(
        far.orders().is_empty(),
        "a cancelled order is not placed again"
    );
    assert!(rig.active(&job).await.is_none());
}

struct Queue {
    rig: Rig,
    far: common::broker::FakeBroker,
    lan: common::broker::FakeBroker,
}

async fn three_waiting_at_lan(on_withdraw: OnWithdraw) -> Queue {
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
        Script::linux(Zone::Lan)
            .start_now(false)
            .on_withdraw(on_withdraw),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    let cli = rig.cli().await;
    for _ in 0..3 {
        cli.submit(submit("remote", Some("linux"))).await;
    }
    until(&lan, "orders placed", || lan.orders().len() == 3).await;
    settle().await;
    Queue { rig, far, lan }
}

#[tokio::test]
async fn one_free_runner_takes_one_waiting_order_back() {
    let q = three_waiting_at_lan(OnWithdraw::Return).await;
    q.far.set(|s| s.capacity = Some(1));
    q.rig.leap(16).await;
    until(&q.far, "placed again", || q.far.orders().len() == 1).await;
    q.rig.leap(40).await;
    assert_eq!(q.lan.withdraws(), 1, "the others would only wait there");
    assert_eq!((q.far.orders().len(), q.lan.orders().len()), (1, 3));
}

#[tokio::test]
async fn one_check_moves_as_many_orders_as_start_elsewhere() {
    let q = three_waiting_at_lan(OnWithdraw::Return).await;
    q.far.set(|s| s.capacity = Some(2));
    q.rig.leap(16).await;
    until(&q.far, "placed again", || q.far.orders().len() == 2).await;
    assert_eq!(q.lan.withdraws(), 2);
}

#[tokio::test]
async fn an_order_that_is_not_given_back_does_not_stop_the_moves_of_the_others() {
    let q = three_waiting_at_lan(OnWithdraw::Ignore).await;
    q.far.set(|s| s.start_now = Some(true));
    q.rig.leap(5).await;
    assert_eq!(q.lan.withdrawn().len(), 1, "one move at a time");
    q.rig.leap(45).await;
    assert_eq!(q.lan.withdrawn().len(), 3);
}

#[tokio::test]
async fn a_cancel_while_a_move_is_looked_for_lets_the_next_order_ask_at_once() {
    let q = three_waiting_at_lan(OnWithdraw::Return).await;
    let first = q.lan.orders()[0].job.clone();
    let before = q.far.queries();
    q.far.set(|s| s.answer_queries = false);
    q.rig.leap(5).await;
    assert_eq!(q.far.queries(), before + 1);
    let cli = q.rig.cli().await;
    cli.send(CliRequest::Cancel(CancelRequest {
        actor: identity("agent"),
        target: CancelTarget::Job(first),
        force: false,
        reason: None,
    }))
    .await;
    assert!(matches!(cli.reply().await, CliReply::Cancelled { .. }));
    settle().await;
    assert_eq!(q.far.queries(), before + 2, "no time passed");
}

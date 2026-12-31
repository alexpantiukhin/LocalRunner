mod common;

use common::broker::{OnOrder, OnWithdraw, Script};
use common::*;
use lr_core::JobId;
use lr_core::Zone;
use lr_proto::{
    BrokerToHub, CancelRequest, CancelTarget, CliRead, CliReply, CliRequest, HubToBroker,
    ReadAnswer, ReadReply, ReadRequest, ReasonCode, RejectReason, WaitParts,
};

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

fn explains(broker: &common::broker::FakeBroker) -> Vec<u64> {
    broker
        .received()
        .into_iter()
        .filter_map(|m| match m {
            HubToBroker::Read(c) if matches!(c.request, ReadRequest::Explain { .. }) => Some(c.req),
            _ => None,
        })
        .collect()
}

async fn explain(rig: &Rig, broker: &common::broker::FakeBroker, job: &JobId) -> (String, String) {
    let asked_before = explains(broker).len();
    let cli = rig.cli().await;
    cli.send(CliRequest::Read(CliRead {
        broker: None,
        request: ReadRequest::Explain {
            job: job.clone(),
            client: None,
        },
    }))
    .await;
    until(broker, "the explain reaches the broker", || {
        explains(broker).len() > asked_before
    })
    .await;
    broker
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req: explains(broker)[asked_before],
            reply: ReadReply::Explain {
                job: job.clone(),
                text: "waits: slot of ci".into(),
                detail: None,
                fits: None,
                wait: Some(Box::new(WaitParts {
                    reason: "slot of ci".into(),
                    ..Default::default()
                })),
            },
        }))
        .await;
    loop {
        if let CliReply::Read {
            broker: from,
            reply: ReadReply::Explain { text, wait, .. },
        } = cli.reply().await
        {
            if from == "lan-a" {
                return (text, wait.and_then(|w| w.not_moved).unwrap_or_default());
            }
        }
    }
}

#[tokio::test]
async fn an_order_that_stays_names_why_no_other_broker_takes_it() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    rig.join("win").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).would_wait("slot of vps2: needs 512 MB, 0 free"),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan)
            .would_wait("slot of ci: needs 512 MB, 0 free")
            .on_withdraw(OnWithdraw::Return),
    );
    let mut windows = Script::linux(Zone::Remote).start_now(false);
    windows.runners[0].caps = common::broker::caps(&["windows"], None);
    let win = rig.broker("win", Zone::Remote, windows);
    rig.start();
    wait_connected(&[&far, &lan, &win]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    rig.leap(16).await;
    let (text, not_moved) = explain(&rig, &lan, &job).await;
    assert!(
        not_moved.contains("far: would wait (slot of vps2: needs 512 MB, 0 free)"),
        "{not_moved}"
    );
    assert!(
        not_moved.contains("win: ") && not_moved.contains("linux"),
        "{not_moved}"
    );
    assert!(!not_moved.contains("lan-a"), "{not_moved}");
    assert!(text.contains(&format!("not moved: {not_moved}")), "{text}");
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&far, "placed again", || far.orders().len() == 1).await;
    settle().await;
    let (text, not_moved) = explain(&rig, &lan, &job).await;
    assert!(
        not_moved.is_empty() && !text.contains("not moved"),
        "{text}"
    );
}

#[tokio::test]
async fn an_older_reason_is_dropped_when_the_broker_that_holds_the_order_does_not_answer() {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker(
        "far",
        Zone::Remote,
        Script::linux(Zone::Remote).would_wait("slot of vps2: needs 512 MB, 0 free"),
    );
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).would_wait("slot of ci: needs 512 MB, 0 free"),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    rig.leap(16).await;
    let (_, not_moved) = explain(&rig, &lan, &job).await;
    assert!(not_moved.contains("far: would wait"), "{not_moved}");
    lan.set(|s| s.answer_queries = false);
    rig.leap(25).await;
    let (text, not_moved) = explain(&rig, &lan, &job).await;
    assert!(
        not_moved.is_empty() && !text.contains("not moved"),
        "{text}"
    );
}

#[tokio::test]
async fn an_order_waiting_for_a_slot_at_one_broker_starts_at_the_free_one() {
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
            .would_wait("slot of ci: needs 512 MB, 0 free")
            .on_withdraw(OnWithdraw::Return),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    settle().await;
    far.set(|s| s.start_now = Some(true));
    rig.leap(16).await;
    until(&far, "placed at the free broker", || {
        far.orders().len() == 1
    })
    .await;
    assert_eq!(far.orders()[0].job, job);
    assert_eq!((lan.withdraws(), lan.orders().len()), (1, 1));
    far.started(&job).await;
    until(&far, "the start is taken", || {
        far.acks().iter().any(|(j, _)| *j == job)
    })
    .await;
}

#[tokio::test]
async fn an_order_a_broker_keeps_says_that_it_is_not_asked_back_any_more() {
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
    let job = rig
        .cli()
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
    settle().await;
    let (_, not_moved) = explain(&rig, &lan, &job).await;
    assert!(
        not_moved.contains("lan-a did not give it back"),
        "{not_moved}"
    );
}

fn job_detail(job: &JobId) -> lr_proto::JobDetail {
    lr_proto::JobDetail {
        summary: lr_proto::JobSummary {
            zone: None,
            priority: None,
            rule: None,
            job: job.clone(),
            client_label: "alex".into(),
            state: lr_core::JobState::Queued,
            platform: None,
            runner: None,
            queued_at: Default::default(),
            started_at: None,
            finished_at: None,
            exit_code: None,
            reason: None,
            project: None,
            label: None,
            profile: None,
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
        },
        note: None,
        cwd: None,
        os_user: None,
        source: None,
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        cancel_text: None,
        wait_reason: None,
        needs: None,
        runner_os: None,
    }
}

async fn status_reason(rig: &Rig, broker: &common::broker::FakeBroker, job: &JobId) -> String {
    let shows = |b: &common::broker::FakeBroker| {
        b.received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::Read(c)
                    if matches!(c.request, ReadRequest::HistoryShow { .. }) =>
                {
                    Some(c.req)
                }
                _ => None,
            })
            .collect::<Vec<u64>>()
    };
    let asked_before = shows(broker).len();
    let cli = rig.cli().await;
    cli.send(CliRequest::Read(CliRead {
        broker: Some("lan-a".into()),
        request: ReadRequest::HistoryShow {
            job: job.clone(),
            client: None,
        },
    }))
    .await;
    until(broker, "the read reaches the broker", || {
        shows(broker).len() > asked_before
    })
    .await;
    let mut detail = job_detail(job);
    detail.wait_reason = Some("slot of ci".into());
    broker
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req: shows(broker)[asked_before],
            reply: ReadReply::Job(Box::new(detail)),
        }))
        .await;
    loop {
        if let CliReply::Read {
            reply: ReadReply::Job(detail),
            ..
        } = cli.reply().await
        {
            return detail.wait_reason.unwrap_or_default();
        }
    }
}

async fn waits_beside(far: Script) -> (String, String) {
    let mut rig = Rig::new();
    rig.join("far").await;
    rig.join("lan-a").await;
    let far = rig.broker("far", Zone::Remote, far);
    let lan = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).would_wait("slot of ci: needs 512 MB, 0 free"),
    );
    rig.start();
    wait_connected(&[&far, &lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "order placed", || lan.orders().len() == 1).await;
    rig.leap(16).await;
    let (_, full) = explain(&rig, &lan, &job).await;
    (status_reason(&rig, &lan, &job).await, full)
}

fn refusing_with_unmanaged(unmanaged: usize) -> Script {
    let virtual_runners = (0..unmanaged)
        .map(|n| {
            format!("ci{n}: the runner takes only the slot of its unmanaged registration; cargo not found")
        })
        .chain(["vps-a: cargo not found; git not found".to_string()])
        .chain(["vps-b: cargo not found".to_string()])
        .collect::<Vec<_>>()
        .join(" | ");
    Script::linux(Zone::Remote).refuses_the_probe(
        ReasonCode::Rejected(RejectReason::NoMatchingRunner),
        &virtual_runners,
    )
}

#[tokio::test]
async fn the_wait_reason_of_status_does_not_grow_with_unmanaged_runners() {
    let (few, _) = waits_beside(refusing_with_unmanaged(1)).await;
    let (many, full) = waits_beside(refusing_with_unmanaged(12)).await;
    assert_eq!(few, many);
    assert!(
        many.contains("(not moved: far: ") && many.contains("cargo not found"),
        "{many}"
    );
    assert!(
        !many.contains("vps-") && !many.contains("git not found"),
        "{many}"
    );
    assert!(!full.contains("unmanaged"), "{full}");
}

#[tokio::test]
async fn explain_names_each_reason_once_with_its_runners() {
    let mut far = Script::linux(Zone::Remote).start_now(false);
    far.runners[0].caps = common::broker::caps(&["windows"], None);
    let mut second = far.runners[0].clone();
    second.name = "r2".into();
    far.runners.push(second);
    let (short, full) = waits_beside(far).await;
    assert_eq!(full.matches("linux").count(), 1, "{full}");
    assert!(full.contains("r1, r2"), "{full}");
    assert!(!short.contains("r1") && !short.contains("r2"), "{short}");
}

#[tokio::test]
async fn explain_groups_equal_reasons_of_a_refusal() {
    let (_, full) = waits_beside(refusing_with_unmanaged(0)).await;
    assert_eq!(full.matches("cargo not found").count(), 1, "{full}");
    assert!(full.contains("vps-a, vps-b"), "{full}");
}

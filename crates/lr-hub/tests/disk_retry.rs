mod common;

use common::broker::{caps, FakeBroker, Script};
use common::*;
use lr_core::{JobId, JobState, Zone};
use lr_proto::{
    BrokerToHub, CancelRequest, CancelTarget, CliReply, CliRequest, DiskRetry, HubToBroker,
    JobDetail, JobSummary, NotWaiting, Order, ReadAnswer, ReadReply, ReadRequest, ReasonCode,
    Returned, RunnerCaps, SubmitRequest, TriedRunner,
};

fn runners(zone: Zone, names: &[&str]) -> Script {
    let mut script = Script::linux(zone);
    script.runners = names
        .iter()
        .map(|n| RunnerCaps {
            name: n.to_string(),
            online: true,
            zone,
            caps: caps(&["linux"], None),
        })
        .collect();
    script
}

async fn connected(brokers: &[&FakeBroker]) {
    for b in brokers {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
}

fn waiting(profile: &str, platform: Option<&str>) -> SubmitRequest {
    SubmitRequest {
        wait: true,
        ..submit(profile, platform)
    }
}

async fn out_of_disk(broker: &FakeBroker, job: &JobId, runner: &str) {
    broker.started(job).await;
    let seq = broker.next_seq(job);
    broker
        .send(BrokerToHub::Returned(Returned {
            job: job.clone(),
            seq,
            code: ReasonCode::DiskInsufficient,
            detail: Some("needs 5 GB, 1 GB free".into()),
            runner: Some(runner.into()),
        }))
        .await;
}

fn retry_of(order: &Order) -> DiskRetry {
    order.spec.disk_retry.clone().expect("the order has it")
}

fn tried(list: &[(&str, &str)]) -> Vec<TriedRunner> {
    list.iter()
        .map(|(broker, runner)| TriedRunner {
            broker: broker.to_string(),
            runner: runner.to_string(),
        })
        .collect()
}

async fn exit(cli: &Cli) -> (JobState, Option<i32>, Option<ReasonCode>) {
    loop {
        match cli.reply().await {
            CliReply::Output { .. } => continue,
            CliReply::Exit {
                state,
                exit_code,
                reason,
                ..
            } => return (state, exit_code, reason),
            other => panic!("expected exit, got {other:?}"),
        }
    }
}

fn log_of(rig: &Rig, job: &JobId) -> String {
    String::from_utf8(rig.store.file(&log_path(job)).unwrap_or_default()).unwrap()
}

struct Two {
    rig: Rig,
    lan: FakeBroker,
    far: FakeBroker,
    cli: Cli,
    job: JobId,
}

impl Two {
    async fn placed_at_lan(far: Script) -> Two {
        let mut rig = Rig::new();
        rig.join("far").await;
        rig.join("lan").await;
        let far = rig.broker("far", Zone::Remote, far);
        let lan = rig.broker("lan", Zone::Lan, Script::linux(Zone::Lan));
        rig.start();
        connected(&[&far, &lan]).await;
        let cli = rig.cli().await;
        let job = cli.submit(waiting("remote", Some("linux"))).await;
        until(&lan, "placed at lan", || lan.orders().len() == 1).await;
        settle().await;
        Two {
            rig,
            lan,
            far,
            cli,
            job,
        }
    }
}

#[tokio::test]
async fn a_disk_failure_is_retried_on_another_broker() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
    out_of_disk(&t.lan, &t.job, "r1").await;
    until(&t.far, "placed again", || t.far.orders().len() == 1).await;
    let order = &t.far.orders()[0];
    assert_eq!((&order.job, order.seq), (&t.job, 1));
    let retry = retry_of(order);
    assert_eq!(retry.tried, tried(&[("lan", "r1")]));
    assert!(retry.avoid.is_empty(), "{retry:?}");
    assert_eq!(t.lan.orders().len(), 1);
    let expected = "=== retry: runner r1 of broker lan ran out of disk";
    match t.cli.reply().await {
        CliReply::Output { text, .. } => {
            assert!(text.contains(expected), "{text}");
            assert!(text.contains("needs 5 GB, 1 GB free"), "{text}");
        }
        other => panic!("expected output, got {other:?}"),
    }
    assert!(log_of(&t.rig, &t.job).contains(expected));
    t.far.result(&t.job, JobState::Passed, Some(0)).await;
    assert_eq!(exit(&t.cli).await, (JobState::Passed, Some(0), None));
}

#[tokio::test]
async fn when_every_runner_was_tried_the_order_ends_disk_insufficient() {
    let mut rig = Rig::new();
    rig.join("lan").await;
    let lan = rig.broker("lan", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    connected(&[&lan]).await;
    let cli = rig.cli().await;
    let job = cli.submit(waiting("remote", Some("linux"))).await;
    until(&lan, "placed", || lan.orders().len() == 1).await;
    settle().await;
    out_of_disk(&lan, &job, "r1").await;
    assert_eq!(
        exit(&cli).await,
        (JobState::Failed, None, Some(ReasonCode::DiskInsufficient))
    );
    assert_eq!(lan.orders().len(), 1);
    assert!(rig.active(&job).await.is_none());
}

#[tokio::test]
async fn both_brokers_out_of_disk_end_the_order() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
    out_of_disk(&t.lan, &t.job, "r1").await;
    until(&t.far, "placed again", || t.far.orders().len() == 1).await;
    settle().await;
    out_of_disk(&t.far, &t.job, "r1").await;
    assert_eq!(
        exit(&t.cli).await,
        (JobState::Failed, None, Some(ReasonCode::DiskInsufficient))
    );
    assert_eq!((t.lan.orders().len(), t.far.orders().len()), (1, 1));
}

#[tokio::test]
async fn a_broker_with_an_untried_runner_gets_the_order_with_the_tried_one_to_avoid() {
    let mut rig = Rig::new();
    rig.join("lan").await;
    let lan = rig.broker("lan", Zone::Lan, runners(Zone::Lan, &["r1", "r2"]));
    rig.start();
    connected(&[&lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "placed", || lan.orders().len() == 1).await;
    settle().await;
    out_of_disk(&lan, &job, "r1").await;
    until(&lan, "placed again", || lan.orders().len() == 2).await;
    let retry = retry_of(&lan.orders()[1]);
    assert_eq!(retry.avoid, ["r1"]);
    assert_eq!(retry.tried, tried(&[("lan", "r1")]));
    let probes: Vec<DiskRetry> = lan
        .received()
        .into_iter()
        .filter_map(|m| match m {
            HubToBroker::CapabilitiesQuery(q) => q.probe?.disk_retry,
            _ => None,
        })
        .collect();
    assert_eq!(probes.last().unwrap().avoid, ["r1"]);
}

#[tokio::test]
async fn an_order_limited_to_this_machine_is_retried_on_another_local_runner() {
    let mut rig = Rig::new();
    let mut script = Script::local_runner();
    let mut second = script.runners[0].clone();
    second.name = "local:r2".into();
    script.runners.push(second);
    let local = rig.local_broker(script);
    rig.start();
    connected(&[&local]).await;
    let cli = rig.cli().await;
    let job = cli.submit(waiting("local-only", None)).await;
    until(&local, "placed", || local.orders().len() == 1).await;
    settle().await;
    out_of_disk(&local, &job, "local:r1").await;
    until(&local, "placed again", || local.orders().len() == 2).await;
    assert_eq!(retry_of(&local.orders()[1]).avoid, ["local:r1"]);
    settle().await;
    out_of_disk(&local, &job, "local:r2").await;
    assert_eq!(
        exit(&cli).await,
        (JobState::Failed, None, Some(ReasonCode::DiskInsufficient))
    );
}

#[tokio::test]
async fn an_untried_busy_runner_is_waited_for() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote).start_now(false)).await;
    out_of_disk(&t.lan, &t.job, "r1").await;
    until(&t.far, "placed again", || t.far.orders().len() == 1).await;
    assert_eq!(retry_of(&t.far.orders()[0]).tried, tried(&[("lan", "r1")]));
    settle().await;
    let active = t.rig.active(&t.job).await.expect("the order is not over");
    assert_eq!(active.broker.as_deref(), Some("far"));
}

#[tokio::test]
async fn an_untried_offline_runner_is_waited_for() {
    let mut script = Script::linux(Zone::Remote);
    script.runners[0].online = false;
    let t = Two::placed_at_lan(script).await;
    out_of_disk(&t.lan, &t.job, "r1").await;
    until(&t.far, "placed again", || t.far.orders().len() == 1).await;
    assert_eq!(retry_of(&t.far.orders()[0]).tried, tried(&[("lan", "r1")]));
    settle().await;
    let active = t.rig.active(&t.job).await.expect("the order is not over");
    assert_eq!(active.broker.as_deref(), Some("far"));
}

#[tokio::test]
async fn the_tried_runners_survive_a_hub_restart() {
    let mut rig = Rig::new();
    rig.join("lan").await;
    let lan = rig.broker("lan", Zone::Lan, runners(Zone::Lan, &["r1", "r2"]));
    let hub = rig.start();
    connected(&[&lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "placed", || lan.orders().len() == 1).await;
    settle().await;
    lan.set(|s| s.answer_queries = false);
    let asked = lan.queries();
    out_of_disk(&lan, &job, "r1").await;
    until(&lan, "asked about the retry", || lan.queries() > asked).await;
    assert_eq!(lan.orders().len(), 1);
    lan.set(|s| s.answer_queries = true);
    let _hub = rig.restart(hub).await;
    until(&lan, "placed again", || lan.orders().len() == 2).await;
    let retry = retry_of(&lan.orders()[1]);
    assert_eq!(retry.tried, tried(&[("lan", "r1")]));
    assert_eq!(retry.avoid, ["r1"]);
}

#[tokio::test]
async fn a_retry_that_cannot_be_stored_ends_the_order_disk_insufficient() {
    for op in ["set_spec", "rebroker"] {
        let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
        t.rig.store.fail(op, 1);
        out_of_disk(&t.lan, &t.job, "r1").await;
        assert_eq!(
            exit(&t.cli).await,
            (JobState::Failed, None, Some(ReasonCode::DiskInsufficient)),
            "{op}"
        );
        assert!(t.far.orders().is_empty(), "{op}");
    }
}

#[tokio::test]
async fn a_cancelled_order_is_not_retried_after_a_disk_failure() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
    let other = t.rig.cli().await;
    other
        .send(CliRequest::Cancel(CancelRequest {
            actor: identity("agent"),
            target: CancelTarget::Job(t.job.clone()),
            force: false,
            reason: None,
        }))
        .await;
    assert!(matches!(other.reply().await, CliReply::Cancelled { .. }));
    out_of_disk(&t.lan, &t.job, "r1").await;
    assert_eq!(exit(&t.cli).await.0, JobState::Cancelled);
    assert!(t.far.orders().is_empty());
}

fn resumed_from(broker: &FakeBroker, job: &JobId) -> Option<u64> {
    broker.received().iter().rev().find_map(|m| match m {
        HubToBroker::Resume(r) => Some(r.last_seq(job)),
        _ => None,
    })
}

async fn retried_after_the_hub_died_in(op: &'static str) {
    let mut rig = Rig::new();
    rig.join("lan").await;
    let lan = rig.broker("lan", Zone::Lan, runners(Zone::Lan, &["r1", "r2"]));
    let hub = rig.start();
    connected(&[&lan]).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan, "placed", || lan.orders().len() == 1).await;
    settle().await;
    let (entered, _release) = rig.store.hold(op);
    out_of_disk(&lan, &job, "r1").await;
    entered.await.expect("the hub records the retry");
    let _hub = rig.restart(hub).await;
    until(&lan, "reconnected", || lan.hellos() == 2).await;
    settle().await;
    assert_eq!(resumed_from(&lan, &job), Some(1), "{op}");
    lan.send(BrokerToHub::Returned(Returned {
        job: job.clone(),
        seq: 2,
        code: ReasonCode::DiskInsufficient,
        detail: None,
        runner: Some("r1".into()),
    }))
    .await;
    until(&lan, "placed again", || lan.orders().len() == 2).await;
    let retry = retry_of(&lan.orders()[1]);
    assert_eq!(retry.tried, tried(&[("lan", "r1")]), "{op}");
    assert_eq!(retry.avoid, ["r1"], "{op}");
    assert!(lan.acks().contains(&(job.clone(), 2)), "{op}");
}

#[tokio::test]
async fn a_hub_that_dies_while_it_records_the_tried_runner_retries_after_the_restart() {
    retried_after_the_hub_died_in("set_spec").await;
}

#[tokio::test]
async fn a_hub_that_dies_while_it_places_the_order_again_retries_after_the_restart() {
    retried_after_the_hub_died_in("rebroker").await;
}

#[tokio::test]
async fn a_silent_broker_that_may_have_an_untried_runner_is_waited_for() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
    t.far.set(|s| s.answer_queries = false);
    out_of_disk(&t.lan, &t.job, "r1").await;
    t.rig.leap(120).await;
    assert!(
        t.rig.active(&t.job).await.is_some(),
        "the order is not over"
    );
    assert_eq!((t.lan.orders().len(), t.far.orders().len()), (1, 0));
    t.far.set(|s| s.answer_queries = true);
    t.rig.leap(30).await;
    until(&t.far, "placed again", || t.far.orders().len() == 1).await;
    assert_eq!(retry_of(&t.far.orders()[0]).tried, tried(&[("lan", "r1")]));
}

#[tokio::test]
async fn a_silent_broker_that_turns_out_to_have_no_suitable_runner_ends_the_order() {
    let t = Two::placed_at_lan(Script::linux(Zone::Remote)).await;
    t.far.set(|s| s.answer_queries = false);
    out_of_disk(&t.lan, &t.job, "r1").await;
    t.rig.leap(120).await;
    assert!(
        t.rig.active(&t.job).await.is_some(),
        "the order is not over"
    );
    t.far.set(|s| {
        s.answer_queries = true;
        s.runners[0].caps = caps(&["windows"], None);
    });
    t.rig.leap(30).await;
    assert_eq!(
        exit(&t.cli).await,
        (JobState::Failed, None, Some(ReasonCode::DiskInsufficient))
    );
    assert!(t.far.orders().is_empty());
}

fn record(job: &JobId, state: JobState, reason: Option<ReasonCode>) -> JobDetail {
    JobDetail {
        summary: JobSummary {
            zone: None,
            priority: None,
            rule: None,
            job: job.clone(),
            client_label: String::new(),
            state,
            platform: None,
            runner: None,
            queued_at: Default::default(),
            started_at: None,
            finished_at: None,
            exit_code: None,
            reason,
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
        wait_reason: None,
        cancel_text: None,
        needs: None,
        runner_os: None,
    }
}

async fn answer_lookup(broker: &FakeBroker, detail: JobDetail) {
    let asked = || {
        broker.received().iter().find_map(|m| match m {
            HubToBroker::Read(call) => match call.request {
                ReadRequest::HistoryShow { .. } => Some(call.req),
                _ => None,
            },
            _ => None,
        })
    };
    until(broker, "asked for its record", || asked().is_some()).await;
    broker
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req: asked().unwrap(),
            reply: ReadReply::Job(Box::new(detail)),
        }))
        .await;
}

async fn a_moved_record_is_not_the_end(state: JobState) {
    let mut rig = Rig::new();
    let mut brokers = Vec::new();
    for (name, zone) in [
        ("lan-a", Zone::Remote),
        ("lan-b", Zone::Remote),
        ("lan-c", Zone::Lan),
    ] {
        rig.join(name).await;
        brokers.push(rig.broker(name, zone, Script::linux(zone).start_now(false)));
    }
    rig.start();
    connected(&brokers.iter().collect::<Vec<_>>()).await;
    let job = rig
        .cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&brokers[2], "placed", || brokers[2].orders().len() == 1).await;
    settle().await;
    brokers[2]
        .send(BrokerToHub::NotWaiting(NotWaiting {
            job: job.clone(),
            state: None,
        }))
        .await;
    let moved = record(&job, state, Some(ReasonCode::Moved));
    answer_lookup(&brokers[0], moved).await;
    answer_lookup(&brokers[1], record(&job, JobState::Running, None)).await;
    settle().await;
    let active = rig.active(&job).await.expect("the order is not over");
    assert_eq!(active.broker.as_deref(), Some("lan-b"), "{state:?}");
}

#[tokio::test]
async fn a_failed_and_moved_record_of_another_broker_is_not_the_end_of_the_order() {
    a_moved_record_is_not_the_end(JobState::Failed).await;
}

#[tokio::test]
async fn a_cancelled_and_moved_record_of_another_broker_is_not_the_end_of_the_order() {
    a_moved_record_is_not_the_end(JobState::Cancelled).await;
}

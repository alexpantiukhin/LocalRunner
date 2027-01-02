mod common;

use common::harness::*;
use lr_abstractions::BENCH_VERSION;
use lr_broker::own_address::Interface;
use lr_core::{JobId, JobState, RanWith, Requirements, Scaling};
use lr_proto::*;
use std::time::Duration;

const ALEX: &str = "local:alex";

fn measurable() -> WireCapabilities {
    WireCapabilities {
        bench: Some(BENCH_VERSION),
        ..linux()
    }
}

fn speeds(of: &[(&str, u32)]) -> std::collections::BTreeMap<String, u32> {
    of.iter().map(|(r, s)| (r.to_string(), *s)).collect()
}

fn scaled(timeout: &str, cpu: Option<&str>, base_timeout_s: u64) -> Requirements {
    let mut r = req(512, 2, base_timeout_s);
    r.scaling = Some(Box::new(Scaling {
        timeout: Some(timeout.into()),
        cpu: cpu.map(str::to_string),
        base_timeout_s,
        base_cpu: 2,
        speeds_milli: speeds(&[("r1", 500), ("r2", 500), ("r3", 500)]),
        ..Scaling::default()
    }));
    r
}

fn slow_order(job: &str) -> HubToBroker {
    order(job, scaled("200 + 400 / speed", Some("2 / speed"), 600))
}

#[tokio::test]
async fn a_slow_runner_gets_a_longer_timeout_and_steps_follow() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    hub.accepted().await;
    let assign = r.assign().await;
    let needs = &assign.spec.requirements;
    assert_eq!((needs.timeout_s, needs.cpu), (1000, 4));
    assert_eq!(assign.spec.steps[0].timeout_s, 100);
    let row = h.job_row(ALEX, "j1").await.unwrap();
    assert_eq!(
        row.job.ran_with,
        Some(RanWith {
            timeout_s: 1000,
            cpu: 4,
            speed_milli: 500
        })
    );
}

#[tokio::test]
async fn a_requeued_order_is_recomputed() {
    let h = Harness::start("");
    let mut slow = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    let mut needs = scaled("200 + 400 / speed", Some("2 / speed"), 600);
    needs.scaling.as_mut().unwrap().speeds_milli = speeds(&[("r1", 500), ("r2", 2000)]);
    hub.send(&order("j1", needs)).await;
    hub.accepted().await;
    assert_eq!(slow.assign().await.spec.requirements.timeout_s, 1000);
    let mut fast = h.member_runner("r2", "10.0.0.8", linux()).await;
    slow.send(&RunnerToBroker::Drain { reason: None }).await;
    slow.send(&RunnerToBroker::JobResult(JobResult {
        job: JobId("j1".into()),
        seq: 1,
        state: JobState::Failed,
        exit_code: None,
        reason: Some(ReasonCode::RunnerDraining),
        detail: None,
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    }))
    .await;
    let assign = fast.assign().await;
    let needs = &assign.spec.requirements;
    assert_eq!((needs.timeout_s, needs.cpu), (400, 1));
    assert_eq!(assign.spec.steps[0].timeout_s, 40);
}

#[tokio::test]
async fn the_grant_counts_the_cpu_of_the_runner() {
    let h = Harness::start("");
    let mut first = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    hub.accepted().await;
    first.assign().await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    hub.send(&slow_order("j2")).await;
    hub.accepted().await;
    second.assign().await;
    let mut third = h.member_runner("r3", "10.0.0.9", measurable()).await;
    hub.send(&slow_order("j3")).await;
    let accepted = hub.accepted().await;
    assert!(
        accepted.waiting.is_some(),
        "all 8 cores of the pool are granted: {accepted:?}"
    );
    third.quiet().await;
}

#[tokio::test]
async fn above_the_ceiling_does_not_fit_with_the_speed_in_the_reason() {
    let h = Harness::start("");
    let caps = WireCapabilities {
        max_job_timeout_s: Some(800),
        ..measurable()
    };
    let _r = h.member_runner("r1", "10.0.0.7", caps).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    let rejected = hub.rejected().await;
    assert!(
        rejected
            .detail
            .contains("needs a timeout of 1000 s, the runner ceiling is 800 s (speed 0.5)"),
        "{}",
        rejected.detail
    );
}

#[tokio::test]
async fn a_broker_maximum_applies_to_the_value_of_the_runner() {
    let h = Harness::start("[limits]\nmax_job_timeout_s = 800\n");
    let _r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    let rejected = hub.rejected().await;
    assert!(
        rejected
            .detail
            .contains("the timeout ceiling is 800 s, 1000 needed"),
        "{}",
        rejected.detail
    );

    let h = Harness::start("[limits]\nmax_job_timeout_s = 800\ntimeout_above_max = \"trim\"\n");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    hub.accepted().await;
    assert_eq!(r.assign().await.spec.requirements.timeout_s, 800);
}

#[tokio::test]
async fn the_lost_deadline_uses_the_value_of_the_runner() {
    let h = Harness::start("[grace]\nlost_min = 2\n");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", scaled("60 / speed", None, 60))).await;
    hub.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    hub.started_notice().await;
    r.close().await;
    hub.until_runner("r1", false).await;
    h.clock.advance(Duration::from_millis(239_999));
    h.poke().await;
    assert_eq!(
        h.job_row(ALEX, "j1").await.unwrap().job.state,
        JobState::Running
    );
    h.clock.advance(Duration::from_millis(1));
    h.poke().await;
    h.until_state(ALEX, "j1", JobState::Lost).await;
}

#[tokio::test]
async fn the_fit_list_names_speed_and_values() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    let needs = JobNeeds {
        requirements: scaled("200 + 400 / speed", Some("2 / speed"), 600),
        args: Default::default(),
        bound_args: Vec::new(),
        zones_default: false,
        ran_with: None,
    };
    let ReadReply::Fits { fits } = hub.read(ReadRequest::Fits { needs }).await else {
        panic!("fits expected")
    };
    assert_eq!(
        (fits[0].speed_milli, fits[0].timeout_s, fits[0].cpu),
        (Some(500), Some(1000), Some(4))
    );
}

#[tokio::test]
async fn a_runner_of_the_hubs_machine_ignores_a_stored_speed() {
    let h = Harness::start("");
    let mut r = h.local_runner("alex", "r1", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&slow_order("j1")).await;
    hub.accepted().await;
    let needs = r.assign().await.spec.requirements;
    assert_eq!((needs.timeout_s, needs.cpu), (600, 2));
}

async fn asked(r: &mut Conn) -> Option<u64> {
    loop {
        match r.runner().await {
            BrokerToRunner::Measure { attempt } => return attempt,
            BrokerToRunner::Ack(_) => continue,
            other => panic!("expected measure, got {other:?}"),
        }
    }
}

async fn answers(r: &Conn, score: u64) {
    answers_to(r, None, score).await;
}

async fn answers_to(r: &Conn, attempt: Option<u64>, score: u64) {
    r.send(&RunnerToBroker::Measured {
        score,
        bench: BENCH_VERSION,
        attempt,
    })
    .await;
}

async fn measurement(hub: &mut Conn, queue: bool, unit: bool, cancel: bool) -> MeasurementState {
    let request = ReadRequest::Measurement {
        queue,
        unit,
        cancel,
    };
    match hub.read(request).await {
        ReadReply::Measurement(state) => state,
        other => panic!("expected a measurement, got {other:?}"),
    }
}

async fn queued(hub: &mut Conn) -> MeasurementState {
    measurement(hub, true, false, false).await
}

async fn scores(hub: &mut Conn) -> Vec<(Option<String>, u64)> {
    loop {
        if let BrokerToHub::SpeedScores(s) = hub.hub().await {
            return s.scores.into_iter().map(|s| (s.runner, s.score)).collect();
        }
    }
}

fn of(runner: &str, score: u64) -> Vec<(Option<String>, u64)> {
    vec![(Some(runner.to_string()), score)]
}

async fn status(hub: &mut Conn) -> StatusView {
    match hub.read(ReadRequest::Status(StatusFilter::default())).await {
        ReadReply::Status(view) => *view,
        other => panic!("expected status, got {other:?}"),
    }
}

async fn finish(r: &mut Conn, job: &str) {
    r.send(&started(job, 1)).await;
    r.send(&RunnerToBroker::JobResult(JobResult {
        job: JobId(job.into()),
        seq: 2,
        state: JobState::Passed,
        exit_code: Some(0),
        reason: None,
        detail: None,
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    }))
    .await;
}

#[tokio::test]
async fn the_runners_are_measured_one_after_another_and_the_old_one_is_left_out() {
    let h = Harness::start("");
    let mut first = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    let _old = h.member_runner("r3", "10.0.0.9", linux()).await;
    let mut hub = h.local_hub("alex").await;
    let state = queued(&mut hub).await;
    assert!(state.pending);
    assert_eq!(state.waiting, ["r1", "r2"]);
    assert_eq!(
        state.skipped,
        [SkippedRunner {
            name: "r3".into(),
            older: true
        }]
    );
    asked(&mut first).await;
    second.quiet().await;
    answers(&first, 1500).await;
    assert_eq!(scores(&mut hub).await, of("r1", 1500));
    asked(&mut second).await;
    answers(&second, 700).await;
    assert_eq!(scores(&mut hub).await, of("r2", 700));
    assert!(!measurement(&mut hub, false, false, false).await.pending);
}

#[tokio::test]
async fn it_waits_for_the_running_job_and_goes_ahead_of_the_waiting_orders() {
    let h = Harness::start("");
    let mut first = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 2, 600))).await;
    hub.accepted().await;
    first.assign().await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    queued(&mut hub).await;
    second.quiet().await;
    hub.send(&order("j2", req(512, 2, 600))).await;
    let accepted = hub.accepted().await;
    assert_eq!(
        accepted.waiting.as_deref(),
        Some("a speed measurement is ahead")
    );
    second.quiet().await;
    let view = status(&mut hub).await;
    assert_eq!(view.queue[0].summary.job.0, MEASUREMENT_JOB);
    assert_eq!(view.queue[0].summary.state, JobState::Queued);
    assert_eq!(
        view.queue[0].wait_reason.as_deref(),
        Some("the running jobs and held slots must end first")
    );
    assert_eq!((view.queue[1].position, view.queue.len()), (2, 2));
    finish(&mut first, "j1").await;
    asked(&mut first).await;
    second.quiet().await;
    let view = status(&mut hub).await;
    assert_eq!(view.running[0].summary.job.0, MEASUREMENT_JOB);
    assert_eq!(view.running[0].summary.runner.as_deref(), Some("r1"));
    answers(&first, 1500).await;
    asked(&mut second).await;
    answers(&second, 700).await;
    let assigned = tokio::select! {
        a = first.assign() => a,
        a = second.assign() => a,
    };
    assert_eq!(assigned.job.0, "j2");
}

#[tokio::test]
async fn a_held_slot_is_not_interrupted() {
    let h = Harness::start("");
    let mut runner = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hub.hub().await, BrokerToHub::UnmanagedDone(_)));
    let mut hook = h.local_slot("alex").await;
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotGranted(_)));
    assert!(queued(&mut hub).await.pending);
    runner.quiet().await;
    hook.send(&HubToBroker::SlotRelease(SlotRelease {
        name: "ci".into(),
        job: None,
    }))
    .await;
    asked(&mut runner).await;
}

#[tokio::test]
async fn a_second_request_adds_nothing_and_a_cancel_lets_the_orders_start() {
    let h = Harness::start("");
    let mut first = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 2, 600))).await;
    hub.accepted().await;
    first.assign().await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    queued(&mut hub).await;
    queued(&mut hub).await;
    assert_eq!(status(&mut hub).await.queue.len(), 1);
    hub.send(&order("j2", req(512, 2, 600))).await;
    hub.accepted().await;
    assert!(measurement(&mut hub, false, false, true).await.cancelled);
    assert_eq!(second.assign().await.job.0, "j2");
    assert!(!measurement(&mut hub, false, false, true).await.cancelled);
}

#[tokio::test]
async fn the_own_machine_of_the_asker_is_measured_and_its_runners_are_not() {
    let h = Harness::start("");
    let mut own = h.local_runner("alex", "pc", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    let state = measurement(&mut hub, true, true, false).await;
    assert!(state.unit_waiting);
    assert!(state.waiting.is_empty());
    assert_eq!(scores(&mut hub).await, [(None, OWN_SCORE)]);
    own.quiet().await;
    let mut later = h.local_hub("bob").await;
    assert_eq!(scores(&mut later).await, [(None, OWN_SCORE)]);
}

#[tokio::test]
async fn a_silent_runner_is_passed_after_the_wait() {
    let h = Harness::start("");
    let mut silent = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    queued(&mut hub).await;
    asked(&mut silent).await;
    h.clock.advance(Duration::from_secs(20));
    h.poke().await;
    asked(&mut second).await;
    answers(&second, 700).await;
    assert_eq!(scores(&mut hub).await, of("r2", 700));
}

#[tokio::test]
async fn a_runner_that_leaves_is_passed() {
    let h = Harness::start("");
    let mut leaving = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    queued(&mut hub).await;
    asked(&mut leaving).await;
    leaving.close().await;
    asked(&mut second).await;
}

#[tokio::test]
async fn a_late_answer_of_a_cancelled_run_does_not_complete_the_next_one() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    queued(&mut hub).await;
    let old = asked(&mut r).await;
    measurement(&mut hub, false, false, true).await;
    queued(&mut hub).await;
    let new = asked(&mut r).await;
    assert_ne!(old, new);
    answers_to(&r, old, 111).await;
    answers_to(&r, new, 1500).await;
    assert_eq!(scores(&mut hub).await, of("r1", 1500));
}

#[tokio::test]
async fn a_late_answer_without_an_attempt_is_dropped_and_the_runner_is_asked_again() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    queued(&mut hub).await;
    asked(&mut r).await;
    h.clock.advance(Duration::from_secs(20));
    h.poke().await;
    queued(&mut hub).await;
    asked(&mut r).await;
    answers(&r, 111).await;
    asked(&mut r).await;
    answers(&r, 1500).await;
    assert_eq!(scores(&mut hub).await, of("r1", 1500));
}

#[tokio::test]
async fn a_late_score_of_the_own_machine_does_not_complete_the_next_run() {
    let h = Harness::start("");
    let first = h.bench.hold();
    let second = h.bench.hold();
    let mut hub = h.local_hub("alex").await;
    measurement(&mut hub, true, true, false).await;
    measurement(&mut hub, false, false, true).await;
    measurement(&mut hub, true, true, false).await;
    first.send(111).unwrap();
    h.poke().await;
    second.send(1500).unwrap();
    assert_eq!(scores(&mut hub).await, [(None, 1500)]);
}

#[tokio::test]
async fn a_running_measurement_takes_the_runners_a_later_request_adds() {
    let interfaces = vec![Interface {
        name: "eth0".into(),
        ip: "192.168.1.35".parse().unwrap(),
        prefix: 24,
    }];
    let h = Harness::on_host("[[remote_runner]]\nname = \"r1\"\n", interfaces);
    let mut member = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut own = h.local_runner("alex", "pc", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    measurement(&mut hub, true, true, false).await;
    assert_eq!(scores(&mut hub).await, [(None, OWN_SCORE)]);
    asked(&mut member).await;
    let state = queued(&mut hub).await;
    assert_eq!(state.waiting, ["r1", "local:pc"]);
    answers(&member, 1500).await;
    assert_eq!(scores(&mut hub).await, of("r1", 1500));
    asked(&mut own).await;
    answers(&own, 700).await;
    assert_eq!(scores(&mut hub).await, of("local:pc", 700));
    assert!(!measurement(&mut hub, false, false, false).await.pending);
}

#[tokio::test]
async fn a_running_measurement_takes_the_machine_a_later_request_adds() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    queued(&mut hub).await;
    asked(&mut r).await;
    let state = measurement(&mut hub, true, true, false).await;
    assert!(state.unit_waiting);
    assert_eq!(state.waiting, ["r1"]);
    answers(&r, 1500).await;
    assert_eq!(scores(&mut hub).await, of("r1", 1500));
    assert_eq!(scores(&mut hub).await, [(None, OWN_SCORE)]);
    r.quiet().await;
}

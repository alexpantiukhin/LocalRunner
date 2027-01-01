mod common;

use common::harness::*;
use lr_abstractions::BENCH_VERSION;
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
            .contains("needs a timeout of 1000 s, the runner ceiling is 800 s (speed 0.50)"),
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

async fn asked(r: &mut Conn) {
    loop {
        match r.runner().await {
            BrokerToRunner::Measure => return,
            BrokerToRunner::Ack(_) => continue,
            other => panic!("expected measure, got {other:?}"),
        }
    }
}

async fn measure_reply(hub: &mut Conn) -> (Vec<MeasuredRunner>, bool) {
    loop {
        if let BrokerToHub::ReadReply(a) = hub.hub().await {
            match a.reply {
                ReadReply::Speeds { runners, busy } => return (runners, busy),
                other => panic!("expected speeds, got {other:?}"),
            }
        }
    }
}

async fn ask_speeds(hub: &Conn) {
    let call = ReadCall {
        req: 7,
        request: ReadRequest::MeasureSpeeds,
    };
    hub.send(&HubToBroker::Read(call)).await;
}

fn scored(name: &str, score: Option<u64>) -> MeasuredRunner {
    MeasuredRunner {
        name: name.into(),
        score,
        bench: score.map(|_| BENCH_VERSION),
    }
}

#[tokio::test]
async fn a_measurement_collects_the_score_of_every_runner() {
    let h = Harness::start("");
    let mut first = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut second = h.member_runner("r2", "10.0.0.8", measurable()).await;
    let _old = h.member_runner("r3", "10.0.0.9", linux()).await;
    let mut hub = h.local_hub("alex").await;
    ask_speeds(&hub).await;
    asked(&mut first).await;
    asked(&mut second).await;
    for (runner, score) in [(&first, 1500), (&second, 700)] {
        runner
            .send(&RunnerToBroker::Measured {
                score,
                bench: BENCH_VERSION,
            })
            .await;
    }
    let (runners, busy) = measure_reply(&mut hub).await;
    assert_eq!(
        runners,
        [
            scored("r1", Some(1500)),
            scored("r2", Some(700)),
            scored("r3", None)
        ]
    );
    assert!(!busy);
}

#[tokio::test]
async fn a_silent_runner_has_no_score_after_the_wait() {
    let h = Harness::start("");
    let mut silent = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    ask_speeds(&hub).await;
    asked(&mut silent).await;
    h.clock.advance(Duration::from_secs(20));
    h.poke().await;
    assert_eq!(measure_reply(&mut hub).await.0, [scored("r1", None)]);
}

#[tokio::test]
async fn a_runner_that_leaves_ends_its_measurement_and_a_busy_broker_is_marked() {
    let h = Harness::start("");
    let mut working = h.member_runner("r1", "10.0.0.7", measurable()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 2, 600))).await;
    hub.accepted().await;
    working.assign().await;
    ask_speeds(&hub).await;
    asked(&mut working).await;
    working.close().await;
    let (runners, busy) = measure_reply(&mut hub).await;
    assert_eq!(runners, [scored("r1", None)]);
    assert!(busy);
}

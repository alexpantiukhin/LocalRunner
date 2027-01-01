mod common;

use common::faulty::FaultyStore;
use common::harness::*;
use lr_core::{JobId, JobState, StepState};
use lr_proto::*;

fn disk(free_disk_mb: Option<u64>) -> RunnerToBroker {
    RunnerToBroker::Heartbeat {
        load: Some(WireLoad {
            free_mem_mb: 16384,
            cpu_busy_percent: 0,
            cpu_cores: 8,
            free_disk_mb,
        }),
    }
}

fn guarded(min_free_disk_mb: u64) -> WireCapabilities {
    WireCapabilities {
        core_score: None,
        bench: None,
        accept_min_free_disk_mb: Some(min_free_disk_mb),
        ..linux()
    }
}

fn status(reply: ReadReply) -> StatusView {
    match reply {
        ReadReply::Status(s) => *s,
        other => panic!("expected status, got {other:?}"),
    }
}

#[tokio::test]
async fn an_order_waits_for_free_disk_with_the_figures_and_starts_when_it_appears() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", guarded(40_960)).await;
    let mut alex = h.local_hub("alex").await;
    r.send(&disk(Some(12_288))).await;
    alex.send(&order("j1", req(1024, 1, 60))).await;
    alex.accepted().await;
    r.quiet().await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(
        s.queue[0].wait_reason.as_deref(),
        Some("low disk: 12 GB free of 40 GB needed")
    );
    assert_eq!(s.queue[0].wait_code.as_deref(), Some("low_disk"));
    r.send(&disk(Some(50_000))).await;
    r.assign().await;
}

#[tokio::test]
async fn below_a_gigabyte_the_wait_reason_shows_megabytes() {
    use lr_core::scheduler::disk_text;
    assert_eq!(disk_text(44, false), "44 MB");
    assert_eq!(disk_text(60, true), "60 MB");
    assert_eq!(disk_text(1023, false), "1023 MB");
    assert_eq!(disk_text(1024, false), "1 GB");
    assert_eq!(disk_text(2047, false), "1 GB");
    assert_eq!(disk_text(2047, true), "2 GB");
    let wait = lr_core::scheduler::Wait::LowDisk {
        free_mb: 44,
        needed_mb: 60,
    };
    assert_eq!(wait.to_string(), "low disk: 44 MB free of 60 MB needed");
}

#[tokio::test]
async fn the_larger_of_the_floor_and_the_job_disk_counts() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", guarded(1024)).await;
    let mut alex = h.local_hub("alex").await;
    r.send(&disk(Some(5_000))).await;
    let mut big = req(1024, 1, 60);
    big.disk_mb = 8_000;
    alex.send(&order("j1", big)).await;
    alex.accepted().await;
    r.quiet().await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(s.queue[0].wait_code.as_deref(), Some("low_disk"));
    r.send(&disk(Some(9_000))).await;
    r.assign().await;
}

#[tokio::test]
async fn without_a_floor_or_without_a_reading_nothing_is_held() {
    let h = Harness::start("");
    let mut plain = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    plain.send(&disk(Some(1))).await;
    alex.send(&order("j1", req(1024, 1, 60))).await;
    alex.accepted().await;
    plain.assign().await;

    let h = Harness::start("");
    let mut silent = h.member_runner("r1", "10.0.0.7", guarded(40_960)).await;
    let mut alex = h.local_hub("alex").await;
    silent.send(&disk(None)).await;
    alex.send(&order("j1", req(1024, 1, 60))).await;
    alex.accepted().await;
    silent.assign().await;
}

#[tokio::test]
async fn status_shows_the_free_disk_of_each_runner() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", guarded(1024)).await;
    let mut alex = h.local_hub("alex").await;
    r.send(&disk(Some(12_288))).await;
    r.quiet().await;
    let runners = match alex.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, .. } => runners,
        other => panic!("{other:?}"),
    };
    assert_eq!(runners[0].caps.disk_mb, 12_288);
}

#[tokio::test]
async fn runners_names_the_low_disk_and_says_the_runner_cannot_start_an_order() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", guarded(40_960)).await;
    let mut alex = h.local_hub("alex").await;
    r.send(&disk(Some(12_288))).await;
    r.quiet().await;
    let runners = match alex.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, .. } => runners,
        other => panic!("expected runners, got {other:?}"),
    };
    let info = runners
        .iter()
        .find(|i| i.name == "r1")
        .expect("r1 is listed");
    assert_eq!(info.can_start_now, Some(false));
    assert_eq!(
        info.unmet,
        ["not taking orders: 12288 MB free of 40960 MB needed"]
    );
    r.send(&disk(Some(50_000))).await;
    r.quiet().await;
    let runners = match alex.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, .. } => runners,
        other => panic!("expected runners, got {other:?}"),
    };
    let info = runners.iter().find(|i| i.name == "r1").unwrap();
    assert!(info.unmet.is_empty());
    assert_eq!(info.can_start_now, Some(true));
}

#[tokio::test]
async fn a_runner_that_failed_on_disk_takes_no_order_until_it_reports_free_space() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", guarded(1024)).await;
    let mut alex = h.local_hub("alex").await;
    r.send(&disk(Some(5_000))).await;
    alex.send(&order("j1", req(1024, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    r.send(&RunnerToBroker::JobResult(JobResult {
        job: JobId("j1".into()),
        seq: 2,
        state: JobState::Failed,
        exit_code: Some(1),
        reason: Some(ReasonCode::DiskInsufficient),
        detail: None,
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    }))
    .await;
    r.acked(2).await;
    alex.send(&order("j2", req(1024, 1, 60))).await;
    alex.accepted().await;
    r.quiet().await;
    r.send(&disk(Some(5_000))).await;
    assert_eq!(r.assign().await.job.0, "j2");
}

fn retry(after_start: bool, tried: &[&str]) -> DiskRetry {
    DiskRetry {
        after_start,
        tried: tried
            .iter()
            .map(|r| TriedRunner {
                broker: "b".into(),
                runner: r.to_string(),
            })
            .collect(),
        avoid: tried.iter().map(|r| r.to_string()).collect(),
    }
}

fn retried(job: &str, retry: DiskRetry) -> HubToBroker {
    let mut msg = order(job, req(1024, 1, 60));
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.disk_retry = Some(retry);
    }
    msg
}

fn step(job: &str, seq: u64, state: StepState, duration_ms: u64) -> RunnerToBroker {
    RunnerToBroker::StepResult(StepResult {
        job: JobId(job.into()),
        seq,
        ord: 0,
        name: "build".into(),
        state,
        exit_code: None,
        duration_ms,
    })
}

fn out_of_disk(job: &str, seq: u64) -> RunnerToBroker {
    RunnerToBroker::JobResult(JobResult {
        job: JobId(job.into()),
        seq,
        state: JobState::Failed,
        exit_code: None,
        reason: Some(ReasonCode::DiskInsufficient),
        detail: Some("needs 5 GB, 1 GB free".into()),
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    })
}

async fn fail_on_disk(runner: &mut Conn, job: &str, state: StepState, duration_ms: u64) {
    assert_eq!(runner.assign().await.job.0, job);
    runner.send(&started(job, 1)).await;
    runner.send(&step(job, 2, state, duration_ms)).await;
    runner.send(&out_of_disk(job, 3)).await;
    runner.acked(3).await;
}

async fn ended(hub: &mut Conn) -> BrokerToHub {
    loop {
        match hub.hub().await {
            m @ (BrokerToHub::Returned(_) | BrokerToHub::JobResult(_)) => return m,
            _ => continue,
        }
    }
}

async fn given_back(hub: &mut Conn, runner: &str) {
    match ended(hub).await {
        BrokerToHub::Returned(r) => {
            assert_eq!(r.code, ReasonCode::DiskInsufficient);
            assert_eq!(r.runner.as_deref(), Some(runner));
            assert_eq!(r.detail.as_deref(), Some("needs 5 GB, 1 GB free"));
        }
        other => panic!("expected returned, got {other:?}"),
    }
    let later = hub.sync().await;
    assert!(
        !later.iter().any(|m| matches!(m, BrokerToHub::JobResult(_))),
        "{later:?}"
    );
}

async fn failed_for_good(hub: &mut Conn) {
    match ended(hub).await {
        BrokerToHub::JobResult(r) => {
            assert_eq!(r.state, JobState::Failed);
            assert_eq!(r.reason, Some(ReasonCode::DiskInsufficient));
        }
        other => panic!("expected a result, got {other:?}"),
    }
}

async fn recorded(hub: &mut Conn, job: &str) -> JobSummary {
    let show = ReadRequest::HistoryShow {
        job: JobId(job.into()),
        client: None,
    };
    match hub.read(show).await {
        ReadReply::Job(d) => d.summary,
        other => panic!("expected a job, got {other:?}"),
    }
}

#[tokio::test]
async fn a_disk_failure_before_any_step_goes_back_and_runs_on_the_other_runner() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(false, &[]))).await;
    alex.accepted().await;
    fail_on_disk(&mut r1, "j1", StepState::Skipped, 0).await;
    given_back(&mut alex, "r1").await;
    let first = recorded(&mut alex, "j1").await;
    assert_eq!(
        (first.state, first.reason, first.runner.as_deref()),
        (JobState::Failed, Some(ReasonCode::Moved), Some("r1"))
    );
    alex.send(&retried("j1", retry(false, &["r1"]))).await;
    alex.accepted().await;
    assert_eq!(r2.assign().await.job.0, "j1");
    r1.quiet().await;
}

#[tokio::test]
async fn a_disk_failure_after_a_step_ran_is_final_without_retry_on_disk() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(false, &[]))).await;
    alex.accepted().await;
    fail_on_disk(&mut r1, "j1", StepState::Failed, 100).await;
    failed_for_good(&mut alex).await;
    assert_eq!(
        recorded(&mut alex, "j1").await.reason,
        Some(ReasonCode::DiskInsufficient)
    );
}

#[tokio::test]
async fn retry_on_disk_gives_back_after_a_step_ran() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(true, &[]))).await;
    alex.accepted().await;
    fail_on_disk(&mut r1, "j1", StepState::Failed, 100).await;
    given_back(&mut alex, "r1").await;
}

#[tokio::test]
async fn a_disk_failure_of_an_order_without_disk_retry_is_final() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(1024, 1, 60))).await;
    alex.accepted().await;
    fail_on_disk(&mut r1, "j1", StepState::Skipped, 0).await;
    failed_for_good(&mut alex).await;
}

#[tokio::test]
async fn a_disk_failure_of_an_order_being_cancelled_is_final() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(false, &[]))).await;
    alex.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    r1.acked(1).await;
    alex.send(&cancel("j1", 2)).await;
    alex.sync().await;
    r1.send(&step("j1", 2, StepState::Skipped, 0)).await;
    r1.send(&out_of_disk("j1", 3)).await;
    failed_for_good(&mut alex).await;
}

#[tokio::test]
async fn an_order_repeated_after_its_disk_failure_does_not_run_again() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let mut r3 = h.member_runner("r3", "10.0.0.9", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(false, &["r1"]))).await;
    alex.accepted().await;
    fail_on_disk(&mut r2, "j1", StepState::Skipped, 0).await;
    given_back(&mut alex, "r2").await;
    alex.send(&retried("j1", retry(false, &["r1"]))).await;
    alex.accepted().await;
    r1.quiet().await;
    r2.quiet().await;
    r3.quiet().await;
}

#[tokio::test]
async fn an_order_waiting_after_a_disk_failure_names_the_tried_runner_also_after_a_restart() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j0", retry(false, &["r1"]))).await;
    alex.accepted().await;
    assert_eq!(r2.assign().await.job.0, "j0");
    alex.send(&retried("j1", retry(false, &["r1"]))).await;
    let expected = "retry after disk_insufficient (not on r1): the runner is busy";
    assert_eq!(alex.accepted().await.waiting.as_deref(), Some(expected));
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(s.queue[0].wait_reason.as_deref(), Some(expected));
    let explain = ReadRequest::Explain {
        job: JobId("j1".into()),
        client: None,
    };
    let ReadReply::Explain {
        text,
        fits: Some(fits),
        ..
    } = alex.read(explain).await
    else {
        panic!("expected explain with fits")
    };
    assert!(
        text.contains("r1: ran out of disk for this order before"),
        "{text}"
    );
    let fit = |name: &str| fits.iter().find(|f| f.runner == name).unwrap();
    assert!(fit("r2").fits);
    assert!(!fit("r1").fits);
    assert_eq!(fit("r1").reasons, ["ran out of disk for this order before"]);
    r1.quiet().await;

    let h = h.restart().await;
    let mut back = h.dial(member_peer("pk-r1", "10.0.0.7")).await;
    back.send(&hello("r1", Some(linux()))).await;
    back.welcome().await;
    back.quiet().await;
}

#[tokio::test]
async fn a_disk_failure_after_a_step_result_that_was_not_stored_is_final() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&retried("j1", retry(false, &[]))).await;
    alex.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    r1.acked(1).await;
    FaultyStore::set(&h.faults.fail_update_step);
    r1.send(&step("j1", 2, StepState::Failed, 100)).await;
    r1.acked(2).await;
    FaultyStore::clear(&h.faults.fail_update_step);
    r1.send(&out_of_disk("j1", 3)).await;
    failed_for_good(&mut alex).await;
    assert!(h
        .log
        .records()
        .iter()
        .any(|r| r.message.contains("record a step result")));
}

mod common;

use common::harness::*;
use lr_core::{JobId, JobState};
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

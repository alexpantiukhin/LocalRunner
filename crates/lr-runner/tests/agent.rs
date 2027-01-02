mod common;

use common::*;
use lr_abstractions::fakes::{JobScript, StepScript, FAKE_STEP_PID};
use lr_abstractions::{Clock, DEFAULT_CANCEL_GRACE};
use lr_core::{JobId, JobState, StepState};
use lr_proto::{
    BrokerToRunner, ProtocolError, ProtocolErrorCode, ReasonCode, RunnerToBroker, SettingsUpdate,
};
use lr_runner::AgentExit;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

const SEC: Duration = Duration::from_secs(1);

async fn has_result(rig: &Rig) -> bool {
    rig.pending()
        .await
        .iter()
        .any(|e| e.kind == lr_abstractions::OutboxKind::JobResult)
}

fn tree(rig: &Rig) {
    rig.files.mkdir(Path::new("/w/tree"));
}

#[tokio::test]
async fn job_runs_and_result_reaches_broker_once_after_reconnect() {
    let rig = Rig::new();
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(10 * SEC, 0).output(b"hello\n")]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("build", "make", 60)], 60),
    )
    .await;
    let first = b.next_job_msg().await.unwrap();
    assert!(matches!(first, RunnerToBroker::Started(ref s) if s.seq == 1));
    rig.net.cut(BROKER);
    rig.advance(10 * SEC).await;
    rig.advance(SEC).await;
    let b2 = Broker::accept(&rig).await;
    let msgs = b2.until_result().await;
    let results: Vec<_> = msgs
        .iter()
        .filter(|m| matches!(m, RunnerToBroker::JobResult(_)))
        .collect();
    assert_eq!(results.len(), 1);
    let r = result_of(&msgs);
    assert_eq!(r.state, JobState::Passed);
    assert_eq!(r.exit_code, Some(0));
    rig.settle().await;
    assert!(rig.pending().await.is_empty(), "acked result is not kept");
    assert_eq!(rig.process.runs().len(), 1);
}

#[tokio::test]
async fn timeout_reports_timeout_immediately() {
    let rig = Rig::new();
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("build", "make", 60)], 5),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.advance(5 * SEC).await;
    let msgs = b.until_result().await;
    let r = result_of(&msgs);
    assert_eq!(r.state, JobState::Timeout);
    assert_eq!(
        rig.clock.now().0,
        START + 5_000,
        "no grace before the result"
    );
    assert_eq!(rig.process.runs()[0].timeout_s, 5);
    let step = msgs
        .iter()
        .find_map(|m| match m {
            RunnerToBroker::StepResult(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(step.state, StepState::Timeout);
}

#[tokio::test]
async fn runner_with_lower_ceiling_advertises_it() {
    let mut rig = Rig::new();
    rig.settings.max_job_timeout_s = Some(3600);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let caps = b.hello.capabilities.clone().unwrap();
    assert_eq!(caps.max_job_timeout_s, Some(3600));
    assert_eq!(b.hello.name, "runner-a");
    assert!(caps.platforms.contains("linux"));
}

#[tokio::test]
async fn job_above_the_ceiling_fails_instead_of_being_trimmed() {
    let mut rig = Rig::new();
    rig.settings.max_job_timeout_s = Some(3600);
    tree(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 7200),
    )
    .await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(
        r.detail.as_deref(),
        Some("job timeout 7200 s is above the runner ceiling 3600 s")
    );
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn runner_restart_reports_runner_restarted() {
    let rig = Rig::new();
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.settle().await;
    let root = format!("{FAKE_STEP_PID} 1");
    assert_eq!(
        rig.files.file(&state_dir().join("active-job")),
        Some(format!("job-1\n{root}").into_bytes()),
        "the marker names the root process of the running step"
    );
    h.abort();
    rig.settle().await;
    rig.net.cut(BROKER);
    let (_c2, _h2) = rig.start();
    let b2 = Broker::accept(&rig).await;
    assert_eq!(
        rig.process.kills(),
        vec![lr_abstractions::ProcessRef {
            pid: FAKE_STEP_PID,
            start: Some(1)
        }],
        "what the job left behind is killed at the start"
    );
    let r = result_of(&b2.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, Some(ReasonCode::RunnerRestarted));
    assert_eq!(r.seq, 2, "the stream of the job continues after Started");
    assert_eq!(rig.process.runs().len(), 1, "the job is not run again");
}

#[derive(Default)]
struct Restart {
    stop_noted: bool,
    rebooted: bool,
    marker_of_old_version: bool,
    note_before_the_job: bool,
    crash_before_the_result_is_stored: bool,
}

async fn detail_after_restart(how: Restart) -> (String, lr_core::Timestamp) {
    let rig = Rig::new();
    rig.process.set_boot_id("boot-a");
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (control, h) = rig.start();
    let b = Broker::accept(&rig).await;
    if how.note_before_the_job {
        control.note_stop_request().await;
    }
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.settle().await;
    rig.advance(5 * SEC).await;
    let stopped_at = rig.clock.now();
    if how.stop_noted {
        control.note_stop_request().await;
    }
    h.abort();
    rig.settle().await;
    rig.net.cut(BROKER);
    if how.marker_of_old_version {
        lr_abstractions::Files::write(
            &rig.files,
            &state_dir().join("active-job"),
            b"job-1\n1000 1",
        )
        .await
        .unwrap();
    }
    if how.rebooted || how.marker_of_old_version {
        rig.process.set_boot_id("boot-b");
    }
    rig.advance(5 * SEC).await;
    if how.crash_before_the_result_is_stored {
        rig.fail_push.store(true, Ordering::SeqCst);
        let (_c, crashed) = rig.start();
        rig.settle().await;
        crashed.abort();
        rig.settle().await;
        rig.fail_push.store(false, Ordering::SeqCst);
    }
    let (_c2, _h2) = rig.start();
    let b2 = Broker::accept(&rig).await;
    let r = result_of(&b2.until_result().await);
    assert_eq!(r.reason, Some(ReasonCode::RunnerRestarted));
    (r.detail.unwrap(), stopped_at)
}

const RESTARTED: &str = "the runner restarted while the job ran; cause: ";

#[tokio::test]
async fn a_noted_stop_request_is_the_cause_of_the_restart_with_its_time() {
    let (detail, at) = detail_after_restart(Restart {
        stop_noted: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(
        detail,
        format!("{RESTARTED}stop_requested at {}", lr_core::rfc3339(at))
    );
}

#[tokio::test]
async fn a_stop_request_survives_a_crash_before_the_result_is_stored() {
    let (detail, at) = detail_after_restart(Restart {
        stop_noted: true,
        crash_before_the_result_is_stored: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(
        detail,
        format!("{RESTARTED}stop_requested at {}", lr_core::rfc3339(at))
    );
}

#[tokio::test]
async fn a_new_boot_is_the_cause_of_the_restart() {
    let (detail, _) = detail_after_restart(Restart {
        rebooted: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(detail, format!("{RESTARTED}machine_rebooted"));
}

#[tokio::test]
async fn a_reboot_after_a_stop_request_names_both() {
    let (detail, at) = detail_after_restart(Restart {
        stop_noted: true,
        rebooted: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(
        detail,
        format!(
            "{RESTARTED}machine_rebooted, stop requested at {}",
            lr_core::rfc3339(at)
        )
    );
}

#[tokio::test]
async fn a_restart_nothing_is_known_about_has_an_unknown_cause() {
    let (detail, _) = detail_after_restart(Restart::default()).await;
    assert_eq!(detail, format!("{RESTARTED}unknown"));
}

#[tokio::test]
async fn a_marker_without_a_boot_id_gives_an_unknown_cause() {
    let (detail, _) = detail_after_restart(Restart {
        marker_of_old_version: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(detail, format!("{RESTARTED}unknown"));
}

#[tokio::test]
async fn a_stop_request_without_a_job_is_not_kept() {
    let (detail, _) = detail_after_restart(Restart {
        note_before_the_job: true,
        ..Restart::default()
    })
    .await;
    assert_eq!(detail, format!("{RESTARTED}unknown"));
}

#[tokio::test]
async fn heartbeat_every_15_seconds() {
    let rig = Rig::new();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.advance(14 * SEC).await;
    rig.advance(SEC).await;
    let m = b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
        .await;
    assert_eq!(m, RunnerToBroker::Heartbeat { load: None });
    assert_eq!(rig.clock.now().0, START + 15_000);
}

#[tokio::test]
async fn heartbeat_carries_the_load_of_the_machine() {
    let rig = Rig::new();
    rig.load.set(Some(lr_abstractions::LoadSample {
        free_mem_mb: 2048,
        cpu_busy_percent: 40,
        cpu_cores: 8,
    }));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.advance(15 * SEC).await;
    let m = b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
        .await;
    assert_eq!(
        m,
        RunnerToBroker::Heartbeat {
            load: Some(lr_proto::WireLoad {
                free_mem_mb: 2048,
                cpu_busy_percent: 40,
                cpu_cores: 8,
                free_disk_mb: None,
            })
        }
    );
}

#[tokio::test]
async fn heartbeat_carries_the_free_disk_of_the_job_root() {
    let rig = Rig::new();
    rig.load.set(Some(lr_abstractions::LoadSample {
        free_mem_mb: 2048,
        cpu_busy_percent: 40,
        cpu_cores: 8,
    }));
    rig.disk.set(std::path::Path::new("/"), 12_288);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.advance(15 * SEC).await;
    let m = b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
        .await;
    match m {
        RunnerToBroker::Heartbeat { load: Some(l) } => assert_eq!(l.free_disk_mb, Some(12_288)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_change_of_the_capabilities_is_followed_at_once_by_the_free_disk() {
    let rig = Rig::new();
    rig.load.set(Some(lr_abstractions::LoadSample {
        free_mem_mb: 2048,
        cpu_busy_percent: 40,
        cpu_cores: 8,
    }));
    rig.disk.set(std::path::Path::new("/"), 44);
    let (control, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut next = rig.settings.clone();
    next.tags.insert("gpu".into());
    control.apply_settings(next);
    b.until(|m| matches!(m, RunnerToBroker::CapabilitiesUpdate(_)))
        .await;
    let beat = b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { load: Some(_) }))
        .await;
    match beat {
        RunnerToBroker::Heartbeat { load: Some(l) } => assert_eq!(l.free_disk_mb, Some(44)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn silent_broker_is_dropped_after_45_seconds_and_redialed() {
    let rig = Rig::new();
    let (_c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.advance(44 * SEC).await;
    assert_eq!(rig.net.connections(BROKER).len(), 1);
    rig.advance(SEC).await;
    rig.advance(SEC).await;
    let _b2 = Broker::accept(&rig).await;
    assert_eq!(rig.net.connections(BROKER).len(), 2);
}

#[tokio::test]
async fn cancel_sends_soft_stop_with_ten_second_grace() {
    let rig = Rig::new();
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(600 * SEC, 0).ignores_soft_stop()]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    b.cancel("job-1", 2, ReasonCode::CancelledByUser).await;
    rig.advance(9 * SEC).await;
    assert!(rig
        .pending()
        .await
        .iter()
        .all(|e| e.kind != lr_abstractions::OutboxKind::JobResult));
    rig.advance(SEC).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Cancelled);
    assert_eq!(r.reason, Some(ReasonCode::CancelledByUser));
    assert_eq!(rig.process.runs()[0].cancel_grace, DEFAULT_CANCEL_GRACE);
    assert_eq!(DEFAULT_CANCEL_GRACE, 10 * SEC);
}

#[tokio::test]
async fn repeated_cancel_is_dropped_and_gap_refused() {
    let rig = Rig::new();
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    b.cancel("job-1", 3, ReasonCode::CancelledByUser).await;
    let e = b.until(|m| matches!(m, RunnerToBroker::Error(_))).await;
    assert!(matches!(e, RunnerToBroker::Error(ref p) if p.code == ProtocolErrorCode::SeqGap));
    rig.advance(SEC).await;
    assert!(rig
        .pending()
        .await
        .iter()
        .all(|e| e.kind != lr_abstractions::OutboxKind::JobResult));
}

#[tokio::test]
async fn broker_lost_past_grace_kills_job_and_reports_broker_unavailable() {
    let rig = Rig::new();
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(3600 * SEC, 0)]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept_with(&rig, Some(180)).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 3600)], 3600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.net.set_reachable(BROKER, false);
    rig.net.cut(BROKER);
    for _ in 0..179 {
        rig.advance(SEC).await;
    }
    assert!(!has_result(&rig).await, "still running before 180 s");
    rig.advance(SEC).await;
    rig.advance(SEC).await;
    assert!(has_result(&rig).await);
    rig.net.set_reachable(BROKER, true);
    for _ in 0..40 {
        rig.advance(SEC).await;
        if rig.listener.pending() > 0 {
            break;
        }
    }
    let b2 = Broker::accept(&rig).await;
    let r = result_of(&b2.until_result().await);
    assert_eq!(r.state, JobState::Cancelled);
    assert_eq!(r.reason, Some(ReasonCode::BrokerUnavailable));
}

#[tokio::test]
async fn local_lost_kill_may_only_shorten_the_broker_value() {
    let mut rig = Rig::new();
    rig.settings.broker_lost_kill_s = Some(60);
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(3600 * SEC, 0)]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept_with(&rig, Some(180)).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 3600)], 3600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.net.set_reachable(BROKER, false);
    rig.net.cut(BROKER);
    for _ in 0..59 {
        rig.advance(SEC).await;
    }
    assert!(!has_result(&rig).await);
    rig.advance(SEC).await;
    rig.advance(SEC).await;
    assert!(has_result(&rig).await, "killed after the shorter 60 s");
}

#[tokio::test]
async fn settings_update_changes_the_lost_kill_time() {
    let rig = Rig::new();
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(3600 * SEC, 0)]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept_with(&rig, Some(600)).await;
    b.send(BrokerToRunner::SettingsUpdate(SettingsUpdate {
        broker_lost_kill_s: Some(30),
    }))
    .await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 3600)], 3600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    rig.net.set_reachable(BROKER, false);
    rig.net.cut(BROKER);
    for _ in 0..29 {
        rig.advance(SEC).await;
    }
    assert!(!has_result(&rig).await);
    rig.advance(SEC).await;
    rig.advance(SEC).await;
    assert!(has_result(&rig).await);
}

#[tokio::test]
async fn authorization_refusal_kills_at_once_clears_outbox_and_stops() {
    let rig = Rig::new();
    tree(&rig);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(600 * SEC, 0).ignores_soft_stop()]),
    );
    let (_c, h) = rig.start();
    let mut b = Broker::accept(&rig).await;
    b.auto_ack = false;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    b.send(BrokerToRunner::Error(ProtocolError {
        code: ProtocolErrorCode::KeyRevoked,
        message: "runner removed".into(),
        supported: None,
    }))
    .await;
    rig.settle().await;
    rig.settle().await;
    let exit = h.await.unwrap();
    assert!(matches!(exit, AgentExit::Refused(ref e) if e.code == ProtocolErrorCode::KeyRevoked));
    assert_eq!(rig.clock.now().0, START, "killed without the grace");
    assert!(
        rig.pending().await.is_empty(),
        "outbox dropped when removed"
    );
}

#[tokio::test]
async fn repeated_assign_runs_once() {
    let rig = Rig::new();
    tree(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let spec = worktree_spec("/w/tree", vec![step("b", "make", 60)], 60);
    b.assign("job-1", 1, spec.clone()).await;
    b.assign("job-1", 1, spec.clone()).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Passed);
    b.assign("job-1", 2, spec).await;
    rig.advance(SEC).await;
    assert_eq!(
        rig.process.runs().len(),
        1,
        "a job already run is never run twice"
    );
}

#[tokio::test]
async fn assign_with_a_seq_gap_is_refused_and_not_run() {
    let rig = Rig::new();
    tree(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        2,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    let e = b.until(|m| matches!(m, RunnerToBroker::Error(_))).await;
    assert!(matches!(e, RunnerToBroker::Error(ref p) if p.code == ProtocolErrorCode::SeqGap));
    rig.settle().await;
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn busy_runner_fails_a_second_assignment() {
    let rig = Rig::new();
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let spec = worktree_spec("/w/tree", vec![step("b", "make", 600)], 600);
    b.assign("job-1", 1, spec.clone()).await;
    b.next_job_msg().await.unwrap();
    b.assign("job-2", 1, spec).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.job, JobId("job-2".into()));
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.detail.as_deref(), Some("runner is busy with job job-1"));
    assert_eq!(rig.process.runs().len(), 1);
}

#[tokio::test]
async fn missing_work_tree_fails_the_job() {
    let rig = Rig::new();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/none", vec![step("b", "make", 60)], 60),
    )
    .await;
    let msgs = b.until_result().await;
    let r = result_of(&msgs);
    assert_eq!(r.state, JobState::Failed);
    assert!(r.detail.unwrap().contains("work tree"));
    let skipped = msgs
        .iter()
        .filter(|m| matches!(m, RunnerToBroker::StepResult(s) if s.state == StepState::Skipped))
        .count();
    assert_eq!(skipped, 1);
}

#[tokio::test]
async fn apply_settings_sends_a_capabilities_update_with_the_new_tags() {
    let rig = Rig::new();
    let (control, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut next = rig.settings.clone();
    next.tags.insert("gpu".into());
    control.apply_settings(next);
    let update = b
        .until(|m| matches!(m, RunnerToBroker::CapabilitiesUpdate(_)))
        .await;
    let RunnerToBroker::CapabilitiesUpdate(update) = update else {
        panic!("capabilities update")
    };
    assert!(update.capabilities.tags.contains("gpu"));
}

#[tokio::test]
async fn a_cancel_of_an_order_the_runner_never_received_is_answered_with_a_cancelled_result() {
    let rig = Rig::new();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.cancel("lost-1", 2, ReasonCode::CancelledByUser).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Cancelled);
    assert_eq!(r.reason, Some(ReasonCode::CancelledByUser));
}

#[tokio::test]
async fn new_tags_reach_the_broker_while_a_job_is_running() {
    let rig = Rig::new();
    tree(&rig);
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (control, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 600)], 600),
    )
    .await;
    b.next_job_msg().await.unwrap();
    let mut next = rig.settings.clone();
    next.tags.insert("gpu".into());
    control.apply_settings(next);
    let update = b
        .until(|m| matches!(m, RunnerToBroker::CapabilitiesUpdate(_)))
        .await;
    let RunnerToBroker::CapabilitiesUpdate(update) = update else {
        panic!("capabilities update")
    };
    assert!(update.capabilities.tags.contains("gpu"));
}

async fn heartbeat_free_disk(job_mb: u64, cache_mb: u64) -> Option<u64> {
    let mut rig = Rig::new();
    rig.settings.cache_min_free_gb = Some(1);
    rig.load.set(Some(lr_abstractions::LoadSample {
        free_mem_mb: 2048,
        cpu_busy_percent: 40,
        cpu_cores: 8,
    }));
    rig.disk.set(std::path::Path::new("/"), job_mb);
    rig.disk.set(&common::state_dir().join("cache"), cache_mb);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.advance(15 * SEC).await;
    match b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
        .await
    {
        RunnerToBroker::Heartbeat { load: Some(l) } => l.free_disk_mb,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_short_cache_volume_lowers_the_free_disk_of_the_heartbeat() {
    assert_eq!(heartbeat_free_disk(12_288, 100).await, Some(100));
    assert_eq!(heartbeat_free_disk(12_288, 5000).await, Some(12_288));
}

fn floors(job_mb: u64, cache_mb: Option<u64>) -> Rig {
    let mut rig = Rig::new();
    rig.settings.accept_min_free_disk_mb = Some(500);
    rig.settings.cache_min_free_gb = Some(1);
    rig.load.set(Some(lr_abstractions::LoadSample {
        free_mem_mb: 2048,
        cpu_busy_percent: 40,
        cpu_cores: 8,
    }));
    rig.disk.set(std::path::Path::new("/"), job_mb);
    if let Some(mb) = cache_mb {
        rig.disk.set(&common::state_dir().join("cache"), mb);
    }
    rig
}

fn advertised(m: &RunnerToBroker) -> Option<u64> {
    match m {
        RunnerToBroker::CapabilitiesUpdate(u) => u.capabilities.accept_min_free_disk_mb,
        other => panic!("{other:?}"),
    }
}

fn beat_disk(m: &RunnerToBroker) -> Option<u64> {
    match m {
        RunnerToBroker::Heartbeat { load: Some(l) } => l.free_disk_mb,
        other => panic!("{other:?}"),
    }
}

async fn hello_floor(rig: &Rig) -> Option<u64> {
    let (_c, _h) = rig.start();
    let b = Broker::accept(rig).await;
    b.hello
        .capabilities
        .clone()
        .expect("runner capabilities")
        .accept_min_free_disk_mb
}

#[tokio::test]
async fn each_floor_applies_to_its_own_volume() {
    assert_eq!(hello_floor(&floors(800, Some(5000))).await, Some(500));
    assert_eq!(hello_floor(&floors(800, Some(100))).await, Some(1024));
    assert_eq!(hello_floor(&floors(5000, None)).await, Some(1024));
}

#[tokio::test]
async fn a_cache_volume_that_runs_short_or_recovers_changes_the_floor_before_the_heartbeat() {
    let rig = floors(800, Some(5000));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let cache = common::state_dir().join("cache");
    for (free, floor, reported) in [(100, 1024, 100), (5000, 500, 800)] {
        rig.disk.set(&cache, free);
        rig.advance(15 * SEC).await;
        let update = b
            .until(|m| matches!(m, RunnerToBroker::CapabilitiesUpdate(_)))
            .await;
        assert_eq!(advertised(&update), Some(floor));
        let beat = b
            .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
            .await;
        assert_eq!(beat_disk(&beat), Some(reported));
    }
}

#[tokio::test]
async fn the_disk_is_reported_without_a_load_sample() {
    let rig = floors(800, Some(100));
    rig.load.set(None);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.advance(15 * SEC).await;
    let beat = b
        .until(|m| matches!(m, RunnerToBroker::Heartbeat { .. }))
        .await;
    match beat {
        RunnerToBroker::Heartbeat { load: Some(l) } => {
            assert_eq!(l.free_disk_mb, Some(100));
            assert_eq!((l.free_mem_mb, l.cpu_cores), (u64::MAX, 0));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_runner_measures_only_when_asked() {
    let rig = Rig::new();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    assert_eq!(b.hello.capabilities.clone().unwrap().bench, Some(1));
    assert_eq!(rig.bench.calls(), 0);
    b.send(BrokerToRunner::Measure { attempt: None }).await;
    let answer = b
        .until(|m| matches!(m, RunnerToBroker::Measured { .. }))
        .await;
    assert_eq!(
        answer,
        RunnerToBroker::Measured {
            score: 3000,
            bench: 1,
            attempt: None
        }
    );
    assert_eq!(rig.bench.calls(), 1);
}

#[tokio::test]
async fn a_new_request_during_a_measurement_is_measured_and_answered_by_itself() {
    let rig = Rig::new();
    let first = rig.bench.hold();
    let second = rig.bench.hold();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.send(BrokerToRunner::Measure { attempt: Some(1) }).await;
    b.send(BrokerToRunner::Measure { attempt: Some(2) }).await;
    first.send(111).unwrap();
    second.send(1500).unwrap();
    let answer = b
        .until(|m| {
            matches!(
                m,
                RunnerToBroker::Measured {
                    attempt: Some(2),
                    ..
                }
            )
        })
        .await;
    assert_eq!(
        answer,
        RunnerToBroker::Measured {
            score: 1500,
            bench: 1,
            attempt: Some(2)
        }
    );
}

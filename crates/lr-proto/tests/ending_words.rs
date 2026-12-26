mod common;

use common::*;
use lr_core::JobState;
use lr_proto::*;

fn ended(state: JobState, reason: Option<ReasonCode>, by: Option<&str>) -> Option<String> {
    ended_with(state, reason, by, None)
}

fn ended_with(
    state: JobState,
    reason: Option<ReasonCode>,
    by: Option<&str>,
    text: Option<&str>,
) -> Option<String> {
    let detail = JobDetail {
        runner_os: None,
        summary: JobSummary {
            state,
            reason,
            ..summary()
        },
        note: None,
        cwd: None,
        os_user: None,
        source: None,
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: by.map(String::from),
        wait_reason: None,
        cancel_text: text.map(String::from),
        needs: None,
    };
    ending_words(&detail)
}

#[test]
fn a_cancelled_run_says_who_cancelled_it_and_why() {
    use JobState::*;
    let cases = [
        (
            Cancelled,
            ReasonCode::SenderGone,
            Some("agent-1"),
            "cancelled by the hub: the process that waited for the job ended (sender_gone)",
        ),
        (
            Cancelled,
            ReasonCode::SenderGone,
            None,
            "cancelled by the hub: the process that waited for the job ended (sender_gone)",
        ),
        (
            Cancelled,
            ReasonCode::CancelledByUser,
            Some("agent-1"),
            "cancelled by agent-1 (cancelled_by_user)",
        ),
        (
            Cancelled,
            ReasonCode::CancelledByUser,
            Some("dashboard:alex"),
            "cancelled by alex from the dashboard (cancelled_by_user)",
        ),
        (
            Cancelled,
            ReasonCode::CancelledByUser,
            None,
            "cancelled by the user (cancelled_by_user)",
        ),
        (
            Cancelled,
            ReasonCode::HubAbsent,
            Some("broker"),
            "cancelled by the broker: the hub was absent too long (hub_absent)",
        ),
        (
            Cancelled,
            ReasonCode::RunnerStopped,
            Some("upgrade"),
            "cancelled by `localrunner upgrade`: runner stopped (runner_stopped)",
        ),
        (
            Cancelled,
            ReasonCode::RunnerStopped,
            None,
            "cancelled: runner stopped (runner_stopped)",
        ),
        (
            Cancelling,
            ReasonCode::CancelledByUser,
            Some("agent-1"),
            "being cancelled by agent-1 (cancelled_by_user)",
        ),
        (
            Failed,
            ReasonCode::DiskInsufficient,
            None,
            "failed: the runner ran out of disk (disk_insufficient)",
        ),
    ];
    for (state, reason, by, words) in cases {
        assert_eq!(ended(state, Some(reason), by).as_deref(), Some(words));
    }
    assert_eq!(
        ended(Cancelled, None, Some("agent-1")).as_deref(),
        Some("cancelled by agent-1")
    );
    assert_eq!(ended(Cancelled, None, None), None);
    assert_eq!(ended(Passed, None, None), None);
    assert_eq!(ended(Queued, None, None), None);
}

#[test]
fn a_moved_or_refused_order_is_not_called_cancelled() {
    for state in [JobState::Cancelled, JobState::Failed] {
        let text = ended(state, Some(ReasonCode::Moved), Some("broker")).unwrap();
        assert!(
            text.starts_with("moved: not cancelled") && !text.contains("cancelled by"),
            "{text}"
        );
    }
    let refused = |reason| {
        ended(
            JobState::Cancelled,
            Some(ReasonCode::Rejected(reason)),
            Some("broker"),
        )
        .unwrap()
    };
    assert_eq!(
        refused(RejectReason::NoMatchingRunner),
        "rejected at intake: no runner matches (rejected_no_matching_runner)"
    );
    assert!(refused(RejectReason::RunnerOffline).starts_with("rejected after waiting an hour: "));
}

#[test]
fn the_reason_the_user_typed_is_in_the_words() {
    let by_user = |by, text| {
        ended_with(
            JobState::Cancelled,
            Some(ReasonCode::CancelledByUser),
            by,
            Some(text),
        )
        .unwrap()
    };
    assert_eq!(
        by_user(Some("agent-1"), "wrong branch"),
        "cancelled by agent-1: wrong branch (cancelled_by_user)"
    );
    assert_eq!(
        by_user(Some("dashboard:alex"), "wrong\n branch"),
        "cancelled by alex from the dashboard: wrong branch (cancelled_by_user)",
        "one line"
    );
    assert_eq!(
        by_user(None, "stuck"),
        "cancelled by the user: stuck (cancelled_by_user)"
    );
    assert_eq!(
        by_user(Some("agent-1"), "  "),
        "cancelled by agent-1 (cancelled_by_user)"
    );
}

#[test]
fn a_restarted_runner_names_the_cause_it_reported() {
    let restarted = |text| {
        ended_with(
            JobState::Failed,
            Some(ReasonCode::RunnerRestarted),
            None,
            text,
        )
        .unwrap()
    };
    let plain = "failed: runner restarted while the job was alive (runner_restarted)";
    assert_eq!(
        restarted(Some(
            "the runner restarted while the job ran; cause: stop_requested at 2026-12-26T11:00:00.000Z"
        )),
        format!("{plain}; cause: stop_requested at 2026-12-26T11:00:00.000Z")
    );
    assert_eq!(
        restarted(Some("the runner restarted while the job ran")),
        plain,
        "a runner of an older version reports no cause"
    );
    assert_eq!(restarted(None), plain);
}

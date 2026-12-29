use crate::common::fake_roles::with_runner;
use crate::common::TempDir;
use lr_cli::commands::down_cmd::outcome_text;
use lr_cli::commands::upgrade_jobs::{
    activity, activity_from_runners, own, Activity, ReportedJob, RunningJob, WaitProgress,
};
use lr_core::{JobState, Timestamp};
use lr_proto::{JobSummary, ReasonCode};
use std::collections::BTreeSet;

fn job(id: &str, runner: &str) -> RunningJob {
    RunningJob {
        job: id.into(),
        runner: Some(runner.into()),
        running_ms: Some(300_000),
    }
}

fn mixed() -> Activity {
    Activity {
        running: vec![
            "j1 on local:r1 (tests)".into(),
            "j9 on vps:vps-1 (tests)".into(),
        ],
        running_jobs: vec![job("j1", "local:r1"), job("j9", "vps:vps-1")],
        queued: vec!["q1".into()],
        note: None,
        ..Activity::default()
    }
}

fn local() -> BTreeSet<String> {
    ["r1".to_string()].into()
}

#[test]
fn only_the_jobs_of_the_runners_this_upgrade_stops_block_it() {
    let blocking = mixed().blocking(&local());
    assert_eq!(blocking.running, vec!["j1 on local:r1 (tests)".to_string()]);
    assert_eq!(blocking.running_jobs.len(), 1);
    assert_eq!(blocking.running_jobs[0].job, "j1");
    assert_eq!(blocking.queued, vec!["q1".to_string()]);
}

#[test]
fn the_wait_counts_only_the_blocking_jobs() {
    let (_, lines) = WaitProgress::start(&mixed().blocking(&local()));
    assert!(
        lines[0].starts_with("waiting for 1 job to finish"),
        "{lines:?}"
    );
    assert_eq!(lines.len(), 2, "{lines:?}");
}

#[test]
fn jobs_of_other_runners_are_named_as_not_waited_for() {
    let lines = mixed().elsewhere_lines(&local());
    assert_eq!(
        lines,
        [
            "running on other runners: 1 (not waited for)",
            "  j9",
            "  stopping the hub does not cancel them: they keep running at their brokers",
            "  `run` or `submit --wait` on them ends with exit 3 (`wait` too, after 60 s without the hub)",
            "  `localrunner wait <job>` reads the result once the hub is back",
            "  the upgrade detaches them: the end of the process that sent them no longer cancels them",
            "  a hub absent longer than `[orphans] absent_after_min` leaves waiting orders to the policy",
        ]
    );
    assert!(Activity::default().elsewhere_lines(&local()).is_empty());
}

#[test]
fn without_a_hub_the_running_jobs_are_read_from_the_runners() {
    let seen = activity_from_runners(
        &[
            ("r1".to_string(), Some(reported("j7", None, None, None))),
            ("r2".to_string(), None),
        ],
        Timestamp(0),
    );
    assert!(seen.busy());
    assert_eq!(seen.running, ["j7 on local:r1".to_string()]);
    assert_eq!(seen.running_jobs[0].runner.as_deref(), Some("local:r1"));
    let note = seen.note.as_deref().unwrap();
    assert!(
        note.contains("read from the runners") && note.contains("waiting orders are not known"),
        "{note}"
    );
    let (mine, elsewhere) = seen.split(&local());
    assert_eq!((mine.len(), elsewhere.len()), (1, 0));
    assert!(!activity_from_runners(&[("r1".to_string(), None)], Timestamp(0)).busy());
}

#[test]
fn a_runner_is_idle_only_when_it_or_its_broker_said_so() {
    let names = ["r1", "r2", "r3"].map(String::from);
    let seen = activity_from_runners(
        &[
            ("r1".to_string(), Some(reported("j7", None, None, None))),
            ("r2".to_string(), None),
        ],
        Timestamp(0),
    );
    assert_eq!(seen.idle(&names), ["r2"], "r3 did not answer");
    let of_brokers = Activity {
        running_jobs: vec![job("j1", "local:r1")],
        listing: true,
        ..Activity::default()
    };
    assert_eq!(of_brokers.idle(&names), ["r2", "r3"]);
    let unread = Activity {
        unreadable: vec!["broker vps is unreachable".into()],
        ..of_brokers.clone()
    };
    assert!(unread.idle(&names).is_empty());
    let unlisted = Activity {
        listing: false,
        ..of_brokers
    };
    assert!(unlisted.idle(&names).is_empty());
}

#[tokio::test]
async fn a_silent_runner_of_a_node_without_a_hub_is_not_taken_for_idle() {
    let dir = TempDir::new("silent-runner");
    let layout = with_runner(&dir);
    let seen = activity(&layout).await;
    assert!(seen.listing && !seen.busy(), "{seen:?}");
    assert!(seen.idle(&["r1".to_string()]).is_empty(), "{seen:?}");
}

fn reported(
    job: &str,
    profile: Option<&str>,
    label: Option<&str>,
    since: Option<u64>,
) -> ReportedJob {
    ReportedJob {
        job: job.into(),
        profile: profile.map(String::from),
        client_label: label.map(String::from),
        since: since.map(Timestamp),
    }
}

#[test]
fn without_a_hub_the_line_names_profile_or_label_and_the_running_time() {
    let seen = activity_from_runners(
        &[
            (
                "r1".to_string(),
                Some(reported("j1", Some("build"), Some("ci"), Some(1_000))),
            ),
            (
                "r2".to_string(),
                Some(reported("j2", None, Some("ci"), None)),
            ),
        ],
        Timestamp(301_000),
    );
    assert_eq!(
        seen.running,
        [
            "j1 on local:r1 (build), running 5m00s",
            "j2 on local:r2 (ci)"
        ]
    );
    assert_eq!(seen.running_jobs[0].running_ms, Some(300_000));
}

fn summary(exit_code: Option<i32>, profile: Option<&str>, label: &str) -> JobSummary {
    serde_json::from_value(serde_json::json!({
        "job": "j1", "client_label": label, "state": "failed", "queued_at": 1,
        "exit_code": exit_code, "profile": profile,
        "platform": null, "runner": null, "started_at": null, "finished_at": null,
        "reason": null, "project": null, "label": null,
    }))
    .unwrap()
}

#[test]
fn the_outcome_line_names_the_exit_code_the_profile_and_the_log_and_never_a_dash() {
    assert_eq!(
        outcome_text(&summary(Some(1), Some("build"), "ci")),
        "failed, exit code 1 (profile build); log: localrunner log j1"
    );
    assert_eq!(
        outcome_text(&summary(None, None, "ci")),
        "failed (client ci); log: localrunner log j1"
    );
    assert_eq!(
        outcome_text(&summary(None, None, "")),
        "failed; log: localrunner log j1"
    );
    let cancelled = JobSummary {
        state: JobState::Cancelled,
        reason: Some(ReasonCode::CancelledByUser),
        ..summary(None, Some("build"), "ci")
    };
    assert_eq!(
        outcome_text(&cancelled),
        "cancelled, cancelled_by_user (profile build); log: localrunner log j1"
    );
}

#[test]
fn the_refreshed_job_list_is_cut_to_the_blocking_jobs_too() {
    let kept = own(
        vec![job("j1", "local:r1"), job("j9", "vps:vps-1")],
        &local(),
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].job, "j1");
}

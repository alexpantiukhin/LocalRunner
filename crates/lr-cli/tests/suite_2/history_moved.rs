use lr_cli::commands::history_cmd::{
    continues_at, history_lines_for, is_moved, json_entries, show_lines, shown_state,
};
use lr_cli::dashboard::detail_of;
use lr_cli::render::Out;
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::{JobSummary, ReasonCode};

fn summary(job: &str, state: JobState, reason: Option<ReasonCode>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job.into()),
        client_label: "dev".into(),
        state,
        platform: None,
        runner: Some("r1".into()),
        queued_at: Timestamp(1000),
        started_at: None,
        finished_at: Some(Timestamp(9000)),
        exit_code: None,
        reason,
        project: None,
        label: None,
        profile: Some("unit".into()),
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
    }
}

#[test]
fn an_order_given_back_to_be_placed_elsewhere_is_moved_not_cancelled() {
    let moved = summary("j1", JobState::Cancelled, Some(ReasonCode::Moved));
    assert!(is_moved(&moved));
    assert_eq!(shown_state(&moved), "moved");
    let cancelled = summary("j2", JobState::Cancelled, None);
    assert!(!is_moved(&cancelled));
    assert_eq!(shown_state(&cancelled), "cancelled");
}

#[test]
fn a_moved_record_names_the_broker_that_continues_it() {
    let rows = vec![
        (
            "local".to_string(),
            summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
        ),
        ("vps".to_string(), summary("j1", JobState::Passed, None)),
    ];
    assert_eq!(
        continues_at(&rows, "local", &rows[0].1),
        Some("vps".to_string())
    );
    assert_eq!(continues_at(&rows, "vps", &rows[1].1), None);
    let alone = vec![rows[0].clone()];
    assert_eq!(continues_at(&alone, "local", &alone[0].1), None);
}

#[test]
fn a_record_of_another_client_with_the_same_id_is_not_the_continuation() {
    let mut other = summary("j1", JobState::Passed, None);
    other.client_label = "someone-else".into();
    let rows = vec![
        (
            "local".to_string(),
            summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
        ),
        ("vps".to_string(), other),
    ];
    assert_eq!(continues_at(&rows, "local", &rows[0].1), None);
}

#[test]
fn the_table_says_moved_in_the_state_column() {
    let rows = vec![(
        "local".to_string(),
        summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
    )];
    let lines = history_lines_for(&rows, &Out::plain());
    assert!(
        lines[1].split_whitespace().any(|w| w == "moved"),
        "{}",
        lines[1]
    );
}

#[test]
fn the_table_says_where_a_moved_order_continues_and_never_calls_it_lost() {
    let rows = vec![
        (
            "local".to_string(),
            summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
        ),
        ("vps".to_string(), summary("j1", JobState::Passed, None)),
    ];
    let text = history_lines_for(&rows, &Out::plain()).join("\n");
    assert!(text.contains("moved to vps, job j1"), "{text}");
    let alone = vec![rows[0].clone()];
    let text = history_lines_for(&alone, &Out::plain()).join("\n");
    assert!(
        text.contains("it continues at another broker (localrunner status j1)"),
        "{text}"
    );
}

#[test]
fn history_takes_wide_and_json() {
    use clap::Parser;
    assert!(
        lr_cli::commands::Cli::try_parse_from(["localrunner", "history", "--wide", "--json"])
            .is_ok()
    );
}

#[test]
fn json_has_one_entry_per_job_and_names_where_a_moved_order_came_from() {
    let rows = vec![
        (
            "local".to_string(),
            summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
        ),
        ("vps".to_string(), summary("j1", JobState::Passed, None)),
        ("vps".to_string(), summary("j2", JobState::Passed, None)),
    ];
    let entries = json_entries(&rows);
    assert_eq!(entries.len(), 2, "{entries:?}");
    let j1 = entries.iter().find(|e| e["job"] == "j1").unwrap();
    assert_eq!(j1["broker"], "vps");
    assert_eq!(j1["outcome"], "passed");
    assert_eq!(j1["moved_from"], "local");
    let j2 = entries.iter().find(|e| e["job"] == "j2").unwrap();
    assert!(j2.get("moved_from").is_none(), "{j2}");
}

#[test]
fn json_keeps_a_moved_record_whose_continuation_is_not_in_the_page() {
    let rows = vec![(
        "local".to_string(),
        summary("j1", JobState::Cancelled, Some(ReasonCode::Moved)),
    )];
    let entries = json_entries(&rows);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["outcome"], "moved");
}

#[test]
fn a_record_given_back_for_a_disk_retry_is_moved_although_it_failed() {
    let failed = summary("j1", JobState::Failed, Some(ReasonCode::Moved));
    assert!(is_moved(&failed));
    assert_eq!(shown_state(&failed), "moved");
    let rows = vec![
        ("local".to_string(), failed),
        ("vps".to_string(), summary("j1", JobState::Running, None)),
    ];
    assert_eq!(
        continues_at(&rows, "local", &rows[0].1),
        Some("vps".to_string())
    );
    let entries = json_entries(&rows);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["moved_from"], "local");
    assert!(!is_moved(&summary("j2", JobState::Failed, None)));
}

#[test]
fn the_card_says_in_words_who_cancelled_the_order_and_why() {
    let mut s = summary("j1", JobState::Cancelled, Some(ReasonCode::SenderGone));
    s.cancelled_by = Some("agent-1".into());
    let text = show_lines("vps", &detail_of(s, Vec::new(), None)).join("\n");
    assert!(
        text.contains(
            "cancelled by the hub: the process that waited for the job ended (sender_gone)"
        ),
        "{text}"
    );
    let moved = summary("j1", JobState::Cancelled, Some(ReasonCode::Moved));
    let text = show_lines("local", &detail_of(moved, Vec::new(), None)).join("\n");
    assert!(text.contains("moved: not cancelled"), "{text}");
}

#[test]
fn an_empty_history_says_that_no_runs_match() {
    assert_eq!(history_lines_for(&[], &Out::plain()), ["no runs match"]);
}

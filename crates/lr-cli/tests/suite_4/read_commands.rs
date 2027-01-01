use clap::Parser;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::history_cmd::{
    history_filter, history_json, history_lines, limit_warning, newest_first, overlaps, show_lines,
};
use lr_cli::commands::jobs::{ended_json, Ended};
use lr_cli::commands::log_cmd::{log_header, log_on, LogPrinter};
use lr_cli::commands::read_cmd::{
    hidden_long_offline_text, pool_runner_lines, runner_card, runner_lines, runners_document,
    stats_document, stats_lines, without_long_offline,
};
use lr_cli::commands::timefmt::{format_ms, format_time, parse_since, parse_time, Since};
use lr_cli::commands::view::{
    add_runners, is_plain_missing, job_lines, job_status_document, missing_job_error,
    not_serving_lines, runner_note_lines, runner_note_lines_for, runners_of, runners_up_lines,
    status_json, unknown_queue_lines,
};
use lr_cli::commands::{Cli, Command, HistoryAction, OutboxAction, RunnerAction};
use lr_cli::ipc_client::IpcClient;
use lr_cli::render::Out;
use lr_core::{Endpoint, JobId, JobState, Requirements, StepState, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, HistoryFilter, IpcChannel, IpcOpenReply,
    JobDetail, JobNeeds, JobSummary, PoolInfo, PoolLoad, ProfileStatsView, ReadReply, ReadRequest,
    RunnerInfo, RunnerKind, RunnerLiveness, SpreadView, StatsView, StatusView, StepView,
    UnmanagedInfo, UnmanagedKind, UnmanagedState, WireCapabilities, WireSource, PROTOCOL_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const H: u64 = 3_600_000;

fn summary(job: &str, queued: u64) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job.into()),
        client_label: "dev".into(),
        state: JobState::Passed,
        platform: Some("linux".into()),
        runner: Some("r1".into()),
        queued_at: Timestamp(queued),
        started_at: Some(Timestamp(queued + 1000)),
        finished_at: Some(Timestamp(queued + 63_000)),
        exit_code: Some(0),
        reason: None,
        project: Some("owner/repo".into()),
        label: Some("agent-1".into()),
        profile: Some("unit".into()),
        source: Some(WireSource::Session),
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

fn masked(job: &str, queued: u64) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        project: None,
        label: None,
        profile: None,
        source: None,
        client_label: "other-team".into(),
        ..summary(job, queued)
    }
}

fn has_cells(text: &str, words: &[&str]) -> bool {
    text.lines()
        .any(|l| cells(l).windows(words.len()).any(|w| w == words))
}

fn has_words(text: &str, words: &[&str]) -> bool {
    text.lines().any(|l| {
        let tokens: Vec<&str> = l.split_whitespace().collect();
        tokens.windows(words.len()).any(|w| w == words)
    })
}

fn cells(line: &str) -> Vec<String> {
    line.split("  ")
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn parse_time_reads_back_what_format_time_writes() {
    for ms in [0, 1_700_000_000_000, 1_796_000_123_000] {
        let text = format!("{} slot acquire ci: x", format_time(Timestamp(ms)));
        assert_eq!(
            parse_time(&text),
            Some(Timestamp(ms / 1000 * 1000)),
            "{text}"
        );
    }
    for bad in [
        "",
        "slot acquire",
        "2026-13-01 00:00:00Z x",
        "2026-11-01 24:00:00Z",
        "2026-11-01 00:00:00 x",
    ] {
        assert_eq!(parse_time(bad), None, "{bad}");
    }
}

#[test]
fn times_print_in_utc_and_since_takes_an_age_or_a_date() {
    assert_eq!(format_time(Timestamp(0)), "1970-01-01 00:00:00Z");
    assert_eq!(
        format_time(Timestamp(1_700_000_000_000)),
        "2023-11-14 22:13:20Z"
    );
    assert_eq!(format_ms(850), "850ms");
    assert_eq!(format_ms(12_400), "12.4s");
    assert_eq!(format_ms(185_000), "3m05s");
    assert_eq!(format_ms(2 * H + 7 * 60_000), "2h07m");
    assert_eq!(parse_since("90s"), Ok(Since::Ago(90_000)));
    assert_eq!(parse_since("30m"), Ok(Since::Ago(1_800_000)));
    assert_eq!(parse_since("2h"), Ok(Since::Ago(2 * H)));
    assert_eq!(parse_since("7d"), Ok(Since::Ago(7 * 24 * H)));
    let Ok(Since::At(t)) = parse_since("2026-11-01") else {
        panic!("a date");
    };
    assert_eq!(format_time(t), "2026-11-01 00:00:00Z");
    assert_eq!(
        Since::Ago(H).resolve(Timestamp(5 * H)),
        Timestamp(4 * H),
        "an age counts back from now"
    );
    for bad in [
        "",
        "d",
        "30",
        "30x",
        "-1d",
        "1.5h",
        "2026-02-30",
        "2026-1-01",
        "2026-13-01",
    ] {
        let err = parse_since(bad).expect_err(bad);
        assert!(
            err.contains("2h") && err.contains("2026-11-01"),
            "{bad}: {err}"
        );
    }
}

fn parse(args: &[&str]) -> Command {
    let mut argv = vec!["localrunner"];
    argv.extend_from_slice(args);
    Cli::try_parse_from(argv).expect("parses").command
}

#[test]
fn status_of_one_job_accepts_and_ignores_the_label() {
    let Command::Status { job, label, .. } = parse(&["status", "j1", "--as", "agent"]) else {
        panic!("status");
    };
    assert_eq!(job.as_deref(), Some("j1"));
    assert_eq!(label.as_deref(), Some("agent"));
}

#[test]
fn history_flags_become_the_brokers_filter() {
    let Command::History(h) = parse(&[
        "history",
        "--project",
        "p",
        "--source",
        "github",
        "--as",
        "a",
        "--profile",
        "unit",
        "--result",
        "failed",
        "--since",
        "2h",
        "--limit",
        "5",
        "--platform",
        "linux",
        "--runner",
        "r1",
        "--client",
        "laptop",
    ]) else {
        panic!("history");
    };
    assert!(h.action.is_none());
    let now = Timestamp(10 * H);
    assert_eq!(
        history_filter(&h.filters, now),
        HistoryFilter {
            client: Some("laptop".into()),
            project: Some("p".into()),
            source: Some(WireSource::Github),
            label: Some("a".into()),
            profile: Some("unit".into()),
            state: Some(JobState::Failed),
            platform: Some("linux".into()),
            runner: Some("r1".into()),
            since: Some(Timestamp(8 * H)),
            ran_since: None,
            ran_until: None,
            active_only: false,
            limit: Some(5),
            cursor: None,
            offset: None,
            mine: false,
            kind: None,
            moved: Some(false),
            search: None,
            jobs: None,
        }
    );
    let Command::History(own) = parse(&["history"]) else {
        panic!("history");
    };
    let f = history_filter(&own.filters, now);
    assert!(f.mine, "by default only this client's runs");
    assert_eq!(f.client, None);
    let Command::History(all) = parse(&["history", "--all"]) else {
        panic!("history");
    };
    assert!(!history_filter(&all.filters, now).mine);
    let Command::History(show) = parse(&["history", "show", "j1", "--json"]) else {
        panic!("history");
    };
    let Some(HistoryAction::Show(s)) = show.action else {
        panic!("show");
    };
    assert_eq!((s.job.as_str(), s.json), ("j1", true));
    let err = Cli::try_parse_from(["localrunner", "history", "--all", "--client", "x"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("--client"), "{err}");
    let err = Cli::try_parse_from(["localrunner", "history", "--since", "soon"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("2h"), "{err}");
}

#[test]
fn history_window_flags_are_their_own_pair_and_since_keeps_meaning_queued() {
    let Command::History(h) = parse(&[
        "history",
        "--since",
        "2h",
        "--ran-since",
        "3h",
        "--ran-until",
        "1h",
    ]) else {
        panic!("history");
    };
    let f = history_filter(&h.filters, Timestamp(10 * H));
    assert_eq!(
        f.since,
        Some(Timestamp(8 * H)),
        "--since is still the enqueue time"
    );
    assert_eq!(f.ran_since, Some(Timestamp(7 * H)));
    assert_eq!(f.ran_until, Some(Timestamp(9 * H)));
    let Command::History(bare) = parse(&["history"]) else {
        panic!("history");
    };
    let f = history_filter(&bare.filters, Timestamp(10 * H));
    assert_eq!((f.ran_since, f.ran_until), (None, None));
    let err = Cli::try_parse_from(["localrunner", "history", "--ran-since", "soon"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("2h"), "{err}");
}

#[test]
fn a_run_overlaps_the_window_when_it_started_before_its_end_and_did_not_end_before_its_start() {
    let run = |started: Option<u64>, finished: Option<u64>| JobSummary {
        zone: None,
        priority: None,
        rule: None,
        started_at: started.map(Timestamp),
        finished_at: finished.map(Timestamp),
        ..summary("j", 0)
    };
    let (from, to) = (Some(Timestamp(100)), Some(Timestamp(200)));
    assert!(
        overlaps(&run(Some(50), Some(150)), from, to),
        "starts before, ends inside"
    );
    assert!(
        overlaps(&run(Some(150), Some(250)), from, to),
        "starts inside, ends after"
    );
    assert!(
        overlaps(&run(Some(10), Some(500)), from, to),
        "spans the window"
    );
    assert!(
        overlaps(&run(Some(150), None), from, to),
        "a running run overlaps"
    );
    assert!(
        overlaps(&run(Some(200), Some(300)), from, to),
        "the end is inclusive"
    );
    assert!(
        overlaps(&run(Some(10), Some(100)), from, to),
        "the start is inclusive"
    );
    assert!(
        !overlaps(&run(Some(10), Some(99)), from, to),
        "ended before the window"
    );
    assert!(
        !overlaps(&run(Some(201), None), from, to),
        "started after the window"
    );
    assert!(!overlaps(&run(None, Some(150)), from, to), "never started");
    assert!(
        overlaps(&run(None, None), None, None),
        "no window keeps everything"
    );
    assert!(overlaps(&run(Some(5), None), from, None));
    assert!(!overlaps(&run(Some(5), Some(50)), from, None));
}

#[test]
fn the_card_names_the_client_label_and_lists_the_profile_labels() {
    let mut run = summary("j", 0);
    run.labels = vec!["release".into(), "night".into()];
    let detail = JobDetail {
        runner_os: None,
        summary: run,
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
    };
    let text = show_lines("local", &detail).join("\n");
    assert!(has_words(&text, &["client_label", "agent-1"]), "{text}");
    assert!(has_words(&text, &["labels", "release,", "night"]), "{text}");
    assert!(!text.contains("\nlabel     "), "{text}");
}

#[test]
fn history_shows_when_each_run_started_and_finished() {
    let never = JobSummary {
        zone: None,
        priority: None,
        rule: None,
        started_at: None,
        finished_at: None,
        ..summary("waiting", 5 * H)
    };
    let rows = vec![
        ("local".to_string(), summary("done", H)),
        ("local".to_string(), never),
    ];
    let lines = history_lines(&rows);
    let header = cells(&lines[0]);
    let started = header
        .iter()
        .position(|c| *c == "STARTED")
        .expect("STARTED");
    assert_eq!(header[started + 1], "FINISHED");
    let done = cells(&lines[1]);
    assert_eq!(done[started], format_time(Timestamp(H + 1000)));
    assert_eq!(done[started + 1], format_time(Timestamp(H + 63_000)));
    let waiting = cells(&lines[2]);
    assert_eq!(waiting[started], "-");
    assert_eq!(waiting[started + 1], "-");
}

#[test]
fn history_lists_newest_first_across_brokers_and_hidden_fields_stay_hidden() {
    let rows = newest_first(
        vec![
            ("local".into(), vec![summary("j3", 3 * H), summary("j1", H)]),
            ("office".into(), vec![masked("o2", 2 * H)]),
        ],
        10,
    );
    let ids: Vec<&str> = rows.iter().map(|(_, s)| s.job.0.as_str()).collect();
    assert_eq!(ids, ["j3", "o2", "j1"]);
    assert_eq!(
        newest_first(
            vec![("local".into(), vec![summary("a", 1), summary("b", 2)])],
            1
        )
        .len(),
        1
    );
    let lines = history_lines(&rows);
    assert_eq!(lines.len(), 4, "a header and one line per run: {lines:?}");
    assert!(
        cells(&lines[0])
            .windows(5)
            .any(|w| w == ["PROFILE", "PROJECT", "SOURCE", "CLIENT_LABEL", "CLIENT"]),
        "{}",
        lines[0]
    );
    assert!(
        cells(&lines[1])
            .windows(3)
            .any(|w| w == ["owner/repo", "session", "agent-1"]),
        "{}",
        lines[1]
    );
    assert!(
        lines[1].contains("j3") && lines[1].contains("owner/repo") && lines[1].contains("local")
    );
    assert!(
        lines[1].contains("passed") && lines[1].contains("1m02s"),
        "{}",
        lines[1]
    );
    let other = &lines[2];
    assert!(
        other.contains("o2") && other.contains("other-team"),
        "{other}"
    );
    assert!(
        !other.contains("owner/repo") && !other.contains("agent-1"),
        "{other}"
    );
}

fn ended_at(job: &str, queued: u64, finished: Option<u64>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        finished_at: finished.map(Timestamp),
        ..summary(job, queued)
    }
}

#[test]
fn history_sorts_by_finish_time_with_ties_by_job_and_unfinished_last() {
    let per = || {
        vec![
            (
                "local".to_string(),
                vec![
                    ended_at("first-queued", H, Some(9 * H)),
                    ended_at("late-queued", 5 * H, Some(6 * H)),
                    ended_at("tie-a", 2 * H, Some(7 * H)),
                    ended_at("waiting-1", 8 * H, None),
                ],
            ),
            (
                "office".to_string(),
                vec![
                    ended_at("tie-b", 3 * H, Some(7 * H)),
                    ended_at("waiting-2", 9 * H, None),
                ],
            ),
        ]
    };
    let rows = newest_first(per(), 10);
    let ids: Vec<&str> = rows.iter().map(|(_, s)| s.job.0.as_str()).collect();
    assert_eq!(
        ids,
        [
            "first-queued",
            "tie-b",
            "tie-a",
            "late-queued",
            "waiting-1",
            "waiting-2"
        ]
    );
    let kept = newest_first(per(), 2);
    let ids: Vec<&str> = kept.iter().map(|(_, s)| s.job.0.as_str()).collect();
    assert_eq!(
        ids,
        ["first-queued", "tie-b"],
        "a limit keeps the latest finished"
    );
    let lines = history_lines(&rows);
    let header = cells(&lines[0]);
    let col = header
        .iter()
        .position(|c| *c == "FINISHED")
        .expect("a FINISHED column");
    assert_eq!(header[col - 1], "STARTED");
    assert_eq!(header[col - 2], "QUEUED");
    let first = cells(&lines[1]);
    assert_eq!(first[col], format_time(Timestamp(9 * H)));
    let waiting = cells(&lines[5]);
    assert_eq!(waiting[col], "-");
    let json = serde_json::to_value(&rows[0].1).unwrap();
    assert_eq!(json["finished_at"], 9 * H);
}

#[test]
fn history_show_prints_the_card_with_steps_and_no_secret_values() {
    let detail = JobDetail {
        runner_os: None,
        summary: summary("j1", H),
        note: Some("why".into()),
        cwd: Some("/work/repo".into()),
        os_user: Some("alex".into()),
        source: Some(WireSource::Session),
        github_run_url: None,
        steps: vec![StepView {
            ord: 0,
            name: "build".into(),
            state: StepState::Passed,
            exit_code: Some(0),
            started_at: Some(Timestamp(H + 1000)),
            finished_at: Some(Timestamp(H + 11_000)),
            timeout_s: 600,
        }],
        secrets: vec!["registry_auth".into()],
        cancelled_by: None,
        wait_reason: None,
        cancel_text: None,
        needs: None,
    };
    let text = show_lines("local", &detail).join("\n");
    for needed in [
        "j1",
        "owner/repo",
        "agent-1",
        "why",
        "/work/repo",
        "build",
        "10.0s",
        "registry_auth",
        "local",
    ] {
        assert!(text.contains(needed), "{needed} missing:\n{text}");
    }
}

#[test]
fn log_printer_prints_job_output_that_only_looks_secret_as_it_is() {
    let mut p = LogPrinter::default();
    let text = "    key: make(\"p\"),\ntest prints command: cargo test\ntoken=abc\n";
    assert_eq!(p.push(text), text);
}

#[test]
fn log_printer_masks_secrets_even_when_a_chunk_splits_them() {
    let redactor = Arc::new(lr_obs::Redactor::new(&[]));
    redactor.protect("abcdef123");
    let mut p = LogPrinter::new(redactor);
    assert_eq!(p.push("step one\napi_token=abc"), "step one\n");
    assert_eq!(
        p.push("def123\ntail"),
        format!("api_token={}\n", lr_obs::MASK)
    );
    assert_eq!(p.finish(), "tail");
    assert_eq!(p.finish(), "");
}

#[test]
fn stats_print_declared_and_real_memory_with_a_verdict() {
    let view = |declared, max| StatsView {
        own_only: None,
        others: None,
        profiles: vec![ProfileStatsView {
            mem: Some(lr_proto::MemoryStatsView {
                declared_mb: declared,
                measured: 5,
                median_mb: Some(9000),
                max_mb: max,
            }),
            profile: "rust-test".into(),
            runs: 5,
            passed: 5,
            failed: 0,
            timeouts: 0,
            cancelled: 0,
            lost: 0,
            wait_ms: SpreadView {
                median: None,
                p95: None,
            },
            duration_ms: SpreadView {
                median: None,
                p95: None,
            },
            steps: Vec::new(),
        }],
        clients: Vec::new(),
    };
    let text = |declared, max| {
        stats_lines(&[("local".into(), view(declared, max))]).join(
            "
",
        )
    };
    let over = text(Some(8192), Some(22_000));
    assert!(
        over.contains("memory: declared 8192 MB; peak median 9000 MB, max 22000 MB over 5 runs")
            && over.contains("raise mem_mb"),
        "{over}"
    );
    let slack = text(Some(65_536), Some(22_000));
    assert!(slack.contains("can be lowered"), "{slack}");
    let fine = text(Some(24_000), Some(22_000));
    assert!(
        !fine.contains("raise") && !fine.contains("lowered"),
        "{fine}"
    );
    let none = stats_lines(&[(
        "local".into(),
        StatsView {
            own_only: None,
            others: None,
            profiles: Vec::new(),
            clients: Vec::new(),
        },
    )])
    .join(
        "
",
    );
    assert!(!none.contains("memory:"));
}

#[test]
fn stats_and_runners_print_per_broker() {
    let stats = StatsView {
        own_only: None,
        others: None,
        profiles: vec![ProfileStatsView {
            mem: None,
            profile: "unit".into(),
            runs: 4,
            passed: 3,
            failed: 1,
            timeouts: 0,
            cancelled: 0,
            lost: 0,
            wait_ms: SpreadView {
                median: Some(1500),
                p95: Some(4000),
            },
            duration_ms: SpreadView {
                median: Some(62_000),
                p95: None,
            },
            steps: Vec::new(),
        }],
        clients: Vec::new(),
    };
    let text = stats_lines(&[("local".into(), stats)]).join("\n");
    for needed in ["local", "unit", "4", "75%", "1.5s", "4.0s", "1m02s"] {
        assert!(text.contains(needed), "{needed}:\n{text}");
    }
    let runner = RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: "r1".into(),
        online: true,
        caps: WireCapabilities {
            bench: None,
            environment: None,
            os: None,
            secrets: Default::default(),
            job_env: Default::default(),
            platforms: BTreeSet::from(["linux".to_string()]),
            mem_mb: 4096,
            cpu: 4,
            disk_mb: 1000,
            programs: BTreeSet::from(["git".to_string()]),
            tags: BTreeSet::from(["gpu".to_string()]),
            max_job_timeout_s: None,
            services: BTreeMap::new(),
            machine: None,
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            cache_max_mb: None,
            cache_used_mb: None,
            cache_free_mb: None,
            service_mem_mb: Default::default(),
            commands: Default::default(),
            enforcement: None,
            version: None,
            enforce_limit: false,
            programs_missing: Default::default(),
            program_versions: Default::default(),
        },
        last_seen: Some(Timestamp(1_700_000_000_000)),
        free_mem_mb: 1024,
        free_cpu: 2,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: vec!["program docker".into()],
        liveness: Some(RunnerLiveness::Stale),
        silent_for_s: Some(40),
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
        reconnecting: false,
    };
    let text = runner_card(&runner).lines(&Out::plain()).join("\n");
    for needed in [
        "r1",
        "stale (silent 40 s)",
        "linux",
        "gpu",
        "git",
        "program docker",
        "2023-11-14",
    ] {
        assert!(text.contains(needed), "{needed}:\n{text}");
    }
    assert!(
        has_words(
            &text,
            &["mem_mb", "4096", "(4", "GB),", "free", "in", "the", "pool", "1024"]
        ),
        "{text}"
    );
    assert!(
        has_words(&text, &["cpu", "4,", "free", "in", "the", "pool", "2"]),
        "{text}"
    );
    let mut gone = runner.clone();
    gone.name = "r2".into();
    gone.online = false;
    gone.liveness = Some(RunnerLiveness::Offline);
    let mut old = runner.clone();
    old.name = "r3".into();
    old.liveness = None;
    old.silent_for_s = None;
    let text = runner_lines(&[("office".into(), vec![gone, old])]).join("\n");
    assert!(has_cells(&text, &["r2", "offline"]), "{text}");
    assert!(has_cells(&text, &["r3", "online"]), "{text}");
}

#[test]
fn runners_marks_local_and_joined() {
    let mut local = runner_info("local:r1", RunnerLiveness::Online, 0);
    local.kind = Some(RunnerKind::Local);
    let mut joined = runner_info("office", RunnerLiveness::Online, 0);
    joined.kind = Some(RunnerKind::Joined);
    let mut unknown = runner_info("odd", RunnerLiveness::Online, 0);
    unknown.kind = Some(RunnerKind::Unknown);
    let old = runner_info("old", RunnerLiveness::Online, 0);
    let text = runner_lines(&[("b".into(), vec![local, joined, unknown, old])]).join("\n");
    assert!(has_cells(&text, &["local:r1", "online", "local"]), "{text}");
    assert!(has_cells(&text, &["office", "online", "joined"]), "{text}");
    assert!(has_cells(&text, &["odd", "online", "?"]), "{text}");
    assert!(has_cells(&text, &["old", "online", "-"]), "{text}");
    let wire: RunnerInfo = serde_json::from_str(
        &serde_json::to_string(&runner_info("x", RunnerLiveness::Online, 0))
            .unwrap()
            .replace("\"unmet\"", "\"kind\":\"from_the_future\",\"unmet\""),
    )
    .unwrap();
    assert_eq!(wire.kind, Some(RunnerKind::Unknown));
}

#[test]
fn read_commands_parse_their_flags() {
    let Command::Log(l) = parse(&["log", "j1", "--step", "build", "--tail", "20", "-f"]) else {
        panic!("log");
    };
    assert_eq!(
        (l.job.as_str(), l.step.as_deref(), l.tail, l.follow),
        ("j1", Some("build"), Some(20), true)
    );
    let Command::Stats(s) = parse(&[
        "stats",
        "--project",
        "p",
        "--profile",
        "unit",
        "--client",
        "c",
        "--json",
    ]) else {
        panic!("stats");
    };
    assert_eq!(
        (
            s.project.as_deref(),
            s.profile.as_deref(),
            s.client.as_deref(),
            s.json
        ),
        (Some("p"), Some("unit"), Some("c"), true)
    );
    let Command::Runners(r) = parse(&["runners", "--broker", "office"]) else {
        panic!("runners");
    };
    assert_eq!(r.broker.as_deref(), Some("office"));
    let Command::Explain(e) = parse(&["explain", "j2", "--json"]) else {
        panic!("explain");
    };
    assert_eq!((e.job.as_str(), e.json), ("j2", true));
    let Command::Status { html, .. } = parse(&["status", "--html"]) else {
        panic!("status");
    };
    assert_eq!(html.html, Some(None));
    assert!(!html.history && !html.with_logs);
    let Command::Status { html, .. } =
        parse(&["status", "--html", "out.html", "--history", "--with-logs"])
    else {
        panic!("status");
    };
    assert_eq!(html.html, Some(Some("out.html".into())));
    assert!(html.history && html.with_logs);
    assert!(
        Cli::try_parse_from(["localrunner", "status", "--with-logs"]).is_err(),
        "--with-logs needs --html"
    );
    let Command::Up { names } = parse(&["up", "hub", "local:r1"]) else {
        panic!("up");
    };
    assert_eq!(names, vec!["hub".to_string(), "local:r1".to_string()]);
    let Command::Up { names } = parse(&["up"]) else {
        panic!("up");
    };
    assert!(names.is_empty());
}

#[test]
fn status_of_one_job_refuses_the_list_filters_it_would_ignore() {
    for filter in [
        &["--project", "owner/repo"][..],
        &["--source", "session"][..],
    ] {
        let mut argv = vec!["localrunner", "status", "j1"];
        argv.extend_from_slice(filter);
        assert!(Cli::try_parse_from(&argv).is_err(), "{argv:?}");
    }
    let Command::Status { job, broker, .. } = parse(&["status", "j1", "--broker", "office"]) else {
        panic!("status");
    };
    assert_eq!(
        (job.as_deref(), broker.as_deref()),
        (Some("j1"), Some("office"))
    );
}

#[test]
fn a_snapshot_asks_logs_of_running_and_finished_jobs_on_their_broker() {
    use lr_cli::commands::snapshot_cmd::{default_path, log_targets};
    use lr_cli::dashboard::detail_of;
    use lr_proto::{DashboardJob, DashboardList, DashboardSnapshot};
    let row = |job: &str, broker: Option<&str>, list: DashboardList| DashboardJob {
        slot: None,
        waiting_slot: None,
        broker: broker.map(String::from),
        list,
        position: None,
        detail: detail_of(summary(job, 0), Vec::new(), None),
        last_lines: Vec::new(),
        stale: false,
        wait_code: None,
        priority: None,
        requested: None,
        needs: Vec::new(),
        ending: None,
        moved_from: Vec::new(),
    };
    let snap = DashboardSnapshot {
        taken_at: Timestamp(0),
        brokers: Vec::new(),
        jobs: vec![
            row("run", Some("b1"), DashboardList::Running),
            row("queued", Some("b1"), DashboardList::Queued),
            row("outbox", None, DashboardList::Outbox),
            row("done", Some("b2"), DashboardList::History),
        ],
        runners: Vec::new(),
        history_silent: Vec::new(),
        queue_silent: Vec::new(),
        runner_cards: Vec::new(),
        history_page: None,
        queue_count: None,
    };
    assert_eq!(
        log_targets(&snap),
        vec![
            ("b1".to_string(), JobId("run".into())),
            ("b2".to_string(), JobId("done".into()))
        ]
    );
    assert!(default_path().ends_with("temp/runner/queue.html"));
}

#[test]
fn history_prints_a_dash_for_an_empty_client_label() {
    let rows = vec![(
        "local".to_string(),
        JobSummary {
            zone: None,
            priority: None,
            rule: None,
            client_label: String::new(),
            ..summary("j1", H)
        },
    )];
    let lines = history_lines(&rows);
    let cols = cells(&lines[1]);
    assert_eq!(cols[10], "-", "{}", lines[1]);
    assert!(cols.iter().all(|c| !c.is_empty()), "{}", lines[1]);
}

#[test]
fn a_cancelled_run_with_a_rejection_reason_is_shown_and_filtered_as_rejected() {
    use lr_cli::commands::history_cmd::{is_rejected, shown_state};
    use lr_proto::{ReasonCode, RejectReason};
    let mut refused = summary("j9", H);
    refused.state = lr_core::JobState::Cancelled;
    refused.reason = Some(ReasonCode::Rejected(RejectReason::PoolMemory));
    let mut plain = summary("j8", H);
    plain.state = lr_core::JobState::Cancelled;
    assert!(is_rejected(&refused));
    assert!(!is_rejected(&plain));
    assert_eq!(shown_state(&refused), "rejected");
    assert_eq!(shown_state(&plain), "cancelled");
    let lines = history_lines(&[("local".into(), refused)]);
    assert!(has_cells(&lines[1], &["rejected"]), "{}", lines[1]);
    let parsed = Cli::try_parse_from(["localrunner", "history", "--result", "rejected"]);
    assert!(parsed.is_ok());
}

#[test]
fn runner_outbox_drop_takes_a_job_and_an_optional_runner() {
    let Command::Runner {
        action:
            RunnerAction::Outbox {
                action: OutboxAction::Drop { runner, job },
            },
    } = parse(&["runner", "outbox", "drop", "j1"])
    else {
        panic!("not runner outbox drop");
    };
    assert_eq!((runner, job.as_str()), (None, "j1"));
    let Command::Runner {
        action:
            RunnerAction::Outbox {
                action: OutboxAction::Drop { runner, job },
            },
    } = parse(&["runner", "outbox", "drop", "--runner", "r1", "j2"])
    else {
        panic!("not runner outbox drop");
    };
    assert_eq!((runner.as_deref(), job.as_str()), (Some("r1"), "j2"));
}

fn runner_info(name: &str, liveness: RunnerLiveness, silent: u64) -> RunnerInfo {
    RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: name.into(),
        online: liveness != RunnerLiveness::Offline,
        caps: WireCapabilities {
            bench: None,
            environment: None,
            os: None,
            secrets: Default::default(),
            job_env: Default::default(),
            platforms: BTreeSet::new(),
            mem_mb: 4096,
            cpu: 4,
            disk_mb: 1000,
            programs: BTreeSet::new(),
            tags: BTreeSet::new(),
            max_job_timeout_s: None,
            services: BTreeMap::new(),
            machine: None,
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            cache_max_mb: None,
            cache_used_mb: None,
            cache_free_mb: None,
            service_mem_mb: Default::default(),
            commands: Default::default(),
            enforcement: None,
            version: None,
            enforce_limit: false,
            programs_missing: Default::default(),
            program_versions: Default::default(),
        },
        last_seen: Some(Timestamp(1_700_000_000_000)),
        free_mem_mb: 0,
        free_cpu: 0,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: Some(liveness),
        silent_for_s: Some(silent),
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
        reconnecting: false,
    }
}

#[test]
fn status_with_a_job_id_parses_and_prints_its_state_and_reason() {
    match parse(&["status", "j2", "--broker", "office"]) {
        Command::Status { job, broker, .. } => {
            assert_eq!(job.as_deref(), Some("j2"));
            assert_eq!(broker.as_deref(), Some("office"));
        }
        other => panic!("{other:?}"),
    }
    match parse(&["status"]) {
        Command::Status { job, .. } => assert_eq!(job, None),
        other => panic!("{other:?}"),
    }
    assert!(Cli::try_parse_from(["localrunner", "status", "j2", "--html"]).is_err());
    let mut detail = JobDetail {
        runner_os: None,
        summary: summary("j2", H),
        note: None,
        cwd: None,
        os_user: None,
        source: Some(WireSource::Session),
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: Some("the runner is busy with order j1 (3 min)".into()),
        cancel_text: None,
        needs: None,
    };
    detail.summary.state = JobState::Queued;
    let text = job_lines(
        "office",
        &JobId("j2".into()),
        "waits: the runner is busy with order j1 (3 min)",
        Some(&detail),
    )
    .join("\n");
    for needed in [
        "j2",
        "office",
        "queued",
        "the runner is busy with order j1 (3 min)",
    ] {
        assert!(text.contains(needed), "{needed} missing:\n{text}");
    }
    let bare = job_lines("office", &JobId("j2".into()), "waits in the queue", None).join("\n");
    assert!(bare.contains("waits in the queue"), "{bare}");
}

#[test]
fn status_of_a_job_has_a_top_level_state_and_finished() {
    let mut detail = JobDetail {
        runner_os: None,
        summary: summary("j2", H),
        note: None,
        cwd: None,
        os_user: None,
        source: Some(WireSource::Session),
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: None,
        cancel_text: None,
        needs: None,
    };
    for (state, name, finished) in [
        (JobState::Queued, "queued", false),
        (JobState::Running, "running", false),
        (JobState::Cancelling, "cancelling", false),
        (JobState::Passed, "passed", true),
        (JobState::Failed, "failed", true),
    ] {
        detail.summary.state = state;
        let v = job_status_document("office", "j2", "any text", Some(&detail));
        assert_eq!(
            (v["state"].as_str(), v["finished"].as_bool()),
            (Some(name), Some(finished))
        );
        assert_eq!(
            (v["broker"].as_str(), v["job"].as_str(), v["text"].as_str()),
            (Some("office"), Some("j2"), Some("any text"))
        );
        assert!(v["detail"].is_object());
    }
    let bare = job_status_document("office", "j2", "any text", None);
    assert!(bare["state"].is_null() && bare["finished"].is_null() && bare["detail"].is_null());
}

#[test]
fn a_record_moved_for_a_disk_retry_is_not_finished() {
    let mut moved = summary("j2", H);
    moved.state = JobState::Failed;
    moved.reason = Some(lr_proto::ReasonCode::Moved);
    let detail = JobDetail {
        runner_os: None,
        summary: moved.clone(),
        note: None,
        cwd: None,
        os_user: None,
        source: Some(WireSource::Session),
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: None,
        cancel_text: None,
        needs: None,
    };
    let one = job_status_document("office", "j2", "any text", Some(&detail));
    assert_eq!(one["finished"], false, "status <job> --json: {one}");

    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: Vec::new(),
        recent: vec![moved],
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let all = status_json(&[("office".to_string(), view)]);
    assert_eq!(
        all["brokers"][0]["recent"][0]["finished"], false,
        "status --json: {all}"
    );

    let ended = Ended::Exit {
        state: JobState::Failed,
        exit_code: None,
        reason: Some(lr_proto::ReasonCode::Moved),
        cpu_held: None,
    };
    let waited = ended_json(&JobId("j2".into()), &ended);
    assert_eq!(waited["finished"], false, "wait --json: {waited}");
}

#[test]
fn status_lists_offline_and_stale_runners_with_last_seen() {
    let per = vec![(
        "office".to_string(),
        vec![
            runner_info("r1", RunnerLiveness::Online, 3),
            runner_info("r2", RunnerLiveness::Stale, 40),
            runner_info("r3", RunnerLiveness::Offline, 7200),
        ],
    )];
    let text = not_serving_lines(&per).join("\n");
    assert!(!text.contains("r1"), "{text}");
    for needed in [
        "office",
        "r2",
        "stale",
        "r3",
        "offline",
        "2023-11-14",
        "2h00m",
    ] {
        assert!(text.contains(needed), "{needed} missing:\n{text}");
    }
    let healthy = vec![(
        "office".to_string(),
        vec![runner_info("r1", RunnerLiveness::Online, 3)],
    )];
    assert!(not_serving_lines(&healthy).is_empty());
}

#[test]
fn status_json_has_a_runners_key() {
    let mut doc = serde_json::json!({ "brokers": [{ "broker": "office" }, { "broker": "old" }] });
    let per = vec![(
        "office".to_string(),
        vec![
            runner_info("r1", RunnerLiveness::Online, 3),
            runner_info("r3", RunnerLiveness::Offline, 7200),
        ],
    )];
    add_runners(&mut doc, &per);
    let runners = doc["brokers"][0]["runners"].as_array().expect("runners");
    assert_eq!(runners.len(), 1);
    assert_eq!(runners[0]["name"], "r3");
    assert_eq!(runners[0]["liveness"], "offline");
    assert_eq!(runners[0]["silent_for_s"], 7200);
    assert_eq!(runners[0]["last_seen"], 1_700_000_000_000u64);
    assert!(doc["brokers"][1].get("runners").is_none());
}

#[test]
fn status_survives_a_broker_that_does_not_know_runners() {
    assert!(runners_of(ReadReply::Unknown).is_none());
    assert!(runners_of(ReadReply::Runners {
        runners: Vec::new(),
        pools: Vec::new()
    })
    .is_some());
    let mut doc = serde_json::json!({ "brokers": [{ "broker": "old" }] });
    add_runners(&mut doc, &[]);
    assert!(doc["brokers"][0].get("runners").is_none());
    assert!(not_serving_lines(&[]).is_empty());
}

#[test]
fn an_ambiguous_job_id_is_not_reported_as_missing_and_client_picks_the_run() {
    let job = JobId("j2".into());
    let said =
        "broker office: job j2: this JobId is used by several clients (a, b); name the client";
    assert!(!is_plain_missing(
        "job j2: this JobId is used by several clients (a, b)",
        &job
    ));
    assert!(is_plain_missing("job j2", &job));
    let text = missing_job_error(&job, vec![said.into()], vec!["broker x: down".into()]);
    assert!(!text.contains("not found"), "{text}");
    assert!(text.starts_with(said), "{text}");
    assert!(text.contains("broker x: down"), "{text}");
    let gone = missing_job_error(&job, Vec::new(), vec!["broker x: down".into()]);
    assert!(
        gone.starts_with("job j2 is not found on the brokers of this hub"),
        "{gone}"
    );
    assert!(gone.contains("broker x: down"), "{gone}");
    match parse(&["status", "j2", "--client", "a"]) {
        Command::Status { client, .. } => assert_eq!(client.as_deref(), Some("a")),
        other => panic!("{other:?}"),
    }
    match parse(&["explain", "j2", "--client", "a"]) {
        Command::Explain(a) => assert_eq!(a.client.as_deref(), Some("a")),
        other => panic!("{other:?}"),
    }
    assert!(Cli::try_parse_from(["localrunner", "status", "--client", "a"]).is_err());
}

#[test]
fn status_recent_parses_a_count_and_a_duration() {
    use lr_cli::commands::timefmt::Recent;
    let recent_of = |args: &[&str]| match parse(args) {
        Command::Status { recent, .. } => recent,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        recent_of(&["status", "--recent", "5"]),
        Some(Recent::Count(5))
    );
    assert_eq!(
        recent_of(&["status", "--recent", "2h"]),
        Some(Recent::Since(Since::Ago(2 * H)))
    );
    assert_eq!(
        recent_of(&["status", "--recent"]),
        Some(Recent::Count(10)),
        "--recent alone lists the last ten"
    );
    assert_eq!(recent_of(&["status"]), None);
    let err = Cli::try_parse_from(["localrunner", "status", "--recent", "soon"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("2h") && err.contains("10"), "{err}");
    assert!(Cli::try_parse_from(["localrunner", "status", "--recent", "0"]).is_err());
    let now = Timestamp(5 * H);
    assert_eq!(
        Recent::Since(Since::Ago(H)).filter(now),
        lr_proto::RecentFilter {
            count: None,
            since: Some(Timestamp(4 * H)),
        }
    );
    assert_eq!(
        Recent::Count(5).filter(now),
        lr_proto::RecentFilter {
            count: Some(5),
            since: None,
        }
    );
}

fn ended(job: &str, reason: Option<lr_proto::ReasonCode>, by: Option<&str>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        state: JobState::Cancelled,
        started_at: None,
        reason,
        cancelled_by: by.map(String::from),
        ..summary(job, H)
    }
}

#[test]
fn status_recent_lines_name_the_end_the_reason_and_who() {
    use lr_cli::commands::view::recent_lines;
    use lr_proto::{PoolLoad, ReasonCode, RejectReason, StatusView};
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: Vec::new(),
        recent: vec![
            ended("j7", Some(ReasonCode::RunnerStopped), Some("upgrade")),
            ended(
                "j6",
                Some(ReasonCode::Rejected(RejectReason::NoMatchingRunner)),
                Some("broker"),
            ),
            ended("j5", Some(ReasonCode::SenderGone), Some("agent-1")),
            summary("j4", H),
        ],
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 0,
            used_cpu: 0,
            total_cpu: 0,
        },
        next: None,
        queue_total: None,
    };
    let text = recent_lines(&[("local".into(), view.clone())]).join("\n");
    for needed in ["broker local: recent", "1970-01-01 01:01:03Z"] {
        assert!(text.contains(needed), "{needed} missing:\n{text}");
    }
    for needed in [
        ["j7", "cancelled", "cancelled by upgrade: runner_stopped"],
        ["j6", "rejected", "rejected_no_matching_runner"],
        ["j5", "cancelled", "cancelled by agent-1: sender_gone"],
        ["j4", "passed", "-"],
    ] {
        assert!(has_cells(&text, &needed), "{needed:?} missing:\n{text}");
    }
    let empty = StatusView {
        recent: Vec::new(),
        ..view
    };
    let text = recent_lines(&[("local".into(), empty)]).join("\n");
    assert!(text.contains("(none)"), "{text}");
}

#[test]
fn recent_rows_of_a_broker_that_ignores_the_filter_are_cut_on_this_side() {
    use lr_cli::commands::view::clip_recent;
    use lr_proto::{PoolLoad, RecentFilter, StatusView};
    let at = |job: &str, end: Option<u64>| JobSummary {
        zone: None,
        priority: None,
        rule: None,
        finished_at: end.map(Timestamp),
        ..summary(job, 0)
    };
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: Vec::new(),
        recent: vec![
            at("j4", Some(4 * H)),
            at("j3", Some(3 * H)),
            at("j2", None),
            at("j1", Some(H)),
        ],
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 0,
            used_cpu: 0,
            total_cpu: 0,
        },
        next: None,
        queue_total: None,
    };
    let ids = |v: &StatusView| v.recent.iter().map(|s| s.job.0.clone()).collect::<Vec<_>>();
    let mut counted = view.clone();
    clip_recent(
        &mut counted,
        &RecentFilter {
            count: Some(1),
            since: None,
        },
    );
    assert_eq!(ids(&counted), vec!["j4"]);
    let mut since = view.clone();
    clip_recent(
        &mut since,
        &RecentFilter {
            count: None,
            since: Some(Timestamp(3 * H)),
        },
    );
    assert_eq!(ids(&since), vec!["j4", "j3"]);
    let mut plain = view.clone();
    clip_recent(&mut plain, &RecentFilter::default());
    assert_eq!(ids(&plain), ids(&view));
}

#[test]
fn an_empty_actor_is_not_printed() {
    use lr_cli::commands::history_cmd::reason_text;
    use lr_proto::ReasonCode;
    let s = ended("j1", Some(ReasonCode::CancelledByUser), Some(""));
    assert_eq!(reason_text(&s), "cancelled_by_user");
    let bare = ended("j2", None, Some(""));
    assert_eq!(reason_text(&bare), "-");
}

#[test]
fn history_shows_actor_and_reason() {
    use lr_proto::{ReasonCode, RejectReason};
    let rows = vec![
        (
            "local".to_string(),
            ended("j3", Some(ReasonCode::RunnerStopped), Some("upgrade")),
        ),
        (
            "local".to_string(),
            ended(
                "j2",
                Some(ReasonCode::Rejected(RejectReason::PoolMemory)),
                Some("broker"),
            ),
        ),
        ("local".to_string(), summary("j1", H)),
    ];
    let lines = history_lines(&rows);
    assert!(has_cells(&lines[0], &["BROKER", "REASON"]), "{}", lines[0]);
    assert!(
        has_cells(
            &lines[1],
            &["local", "cancelled by upgrade: runner_stopped"]
        ),
        "{}",
        lines[1]
    );
    assert!(
        has_cells(&lines[2], &["local", "rejected_pool_memory"]),
        "{}",
        lines[2]
    );
    assert!(has_cells(&lines[3], &["local", "-"]), "{}", lines[3]);
    let v = serde_json::to_value(&rows[0].1).unwrap();
    assert_eq!(v["cancelled_by"], "upgrade");
}

fn pooled(name: &str, busy: bool, can: bool) -> RunnerInfo {
    let mut r = runner_info(name, RunnerLiveness::Online, 0);
    r.pool = Some("default".into());
    r.busy = Some(busy);
    r.can_start_now = Some(can);
    r
}

fn default_pool() -> PoolInfo {
    PoolInfo {
        reserves: Vec::new(),
        name: "default".into(),
        mem_total_mb: 32768,
        mem_free_mb: 12288,
        cpu_total: 16,
        cpu_free: 6,
        held_tags: vec![lr_proto::HeldTag {
            tag: "gradle".into(),
            job: lr_core::JobId(String::new()),
            exclusive: true,
        }],
        runners: vec!["r1".into(), "r2".into()],
    }
}

#[test]
fn runners_are_grouped_by_pool_under_one_header_with_idle_and_can_start() {
    let view = vec![(
        "office".to_string(),
        vec![pooled("r1", true, false), pooled("r2", false, false)],
        vec![default_pool()],
    )];
    let lines = pool_runner_lines(&view);
    assert_eq!(lines[0], "broker office");
    assert_eq!(
        lines[1],
        "  pool default: memory 12/32 GB free, cpu 6/16 free, tags held: gradle"
    );
    let text = lines.join("\n");
    let at = |name: &str| {
        lines
            .iter()
            .position(|l| has_cells(l, &[name, "online"]))
            .unwrap_or_else(|| panic!("{name}:\n{text}"))
    };
    assert!(1 < at("r1") && at("r1") < at("r2"), "{text}");
    assert!(lines[at("r1")].trim_end().ends_with("busy"), "{text}");
    assert!(lines[at("r2")].trim_end().ends_with("no"), "{text}");
    assert_eq!(text.matches("pool default").count(), 1, "{text}");
    assert!(lines[at("r1")].starts_with("  r1"), "{text}");

    let mut small = default_pool();
    small.mem_free_mb = 512;
    small.held_tags.push(lr_proto::HeldTag {
        tag: "android".into(),
        job: lr_core::JobId(String::new()),
        exclusive: false,
    });
    let header = pool_runner_lines(&[(
        "office".to_string(),
        vec![pooled("r1", false, true)],
        vec![small],
    )])[1]
        .clone();
    assert_eq!(
        header,
        "  pool default: memory 512 MB/32 GB free, cpu 6/16 free, tags held: android, gradle"
    );

    let mut free = default_pool();
    free.held_tags.clear();
    let view = vec![(
        "office".to_string(),
        vec![pooled("r1", false, true)],
        vec![free],
    )];
    let text = pool_runner_lines(&view).join("\n");
    assert!(text.contains("tags held: none"), "{text}");
    assert!(
        text.lines()
            .any(|l| has_cells(l, &["r1", "online"]) && l.trim_end().ends_with("yes")),
        "{text}"
    );
}

#[test]
fn a_held_tag_whose_job_is_hidden_names_no_holder() {
    let mut r = runner_info("r1", RunnerLiveness::Online, 0);
    r.held_tags = vec![
        lr_proto::HeldTag {
            tag: "gradle".into(),
            job: lr_core::JobId(String::new()),
            exclusive: true,
        },
        lr_proto::HeldTag {
            tag: "db".into(),
            job: lr_core::JobId("j7".into()),
            exclusive: false,
        },
    ];
    let text = runner_card(&r).lines(&Out::plain()).join("\n");
    assert!(
        has_words(&text, &["tag", "held", "gradle", "(exclusive)"]),
        "{text}"
    );
    assert!(
        has_words(&text, &["tag", "held", "db", "by", "j7"]),
        "{text}"
    );
    assert!(!text.contains("held by ,"), "{text}");
    assert!(!text.contains("held by \n"), "{text}");
}

#[test]
fn an_older_broker_without_pools_prints_the_flat_list() {
    let view = vec![(
        "old".to_string(),
        vec![runner_info("r1", RunnerLiveness::Online, 0)],
        Vec::new(),
    )];
    let text = pool_runner_lines(&view).join("\n");
    assert!(!text.contains("\n  pool "), "{text}");
    assert!(!text.contains("can start"), "{text}");
    assert!(has_cells(&text, &["r1", "online"]), "{text}");
    assert_eq!(
        text,
        runner_lines(&[(
            "old".into(),
            vec![runner_info("r1", RunnerLiveness::Online, 0)]
        )])
        .join("\n")
    );
}

#[test]
fn runners_json_carries_pools() {
    let view = vec![(
        "office".to_string(),
        vec![pooled("r1", true, false)],
        vec![default_pool()],
    )];
    let doc = runners_document(&view, &[]);
    let broker = &doc["brokers"][0];
    assert_eq!(broker["broker"], "office");
    assert_eq!(broker["pools"][0]["name"], "default");
    assert_eq!(broker["pools"][0]["mem_free_mb"], 12288);
    assert_eq!(broker["pools"][0]["held_tags"][0]["tag"], "gradle");
    assert_eq!(broker["runners"][0]["pool"], "default");
    assert_eq!(broker["runners"][0]["can_start_now"], false);
    let wire: ReadReply = serde_json::from_str(r#"{"type":"runners","runners":[]}"#).unwrap();
    assert!(matches!(wire, ReadReply::Runners { pools, .. } if pools.is_empty()));
}

fn without_programs(name: &str, missing: &[&str]) -> RunnerInfo {
    let mut r = runner_info(name, RunnerLiveness::Online, 3);
    r.caps.version = Some(env!("CARGO_PKG_VERSION").to_string());
    r.caps.programs_missing = missing.iter().map(|m| m.to_string()).collect();
    r
}

#[test]
fn runners_prints_programs_not_found_next_to_an_online_runner() {
    let r = without_programs("r1", &["npm", "cargo"]);
    let text = runner_lines(&[("office".into(), vec![r])]).join("\n");
    assert!(text.contains("online"), "the runner stays online:\n{text}");
    let card = runner_card(&without_programs("r1", &["npm", "cargo"]))
        .lines(&Out::plain())
        .join("\n");
    assert!(card.contains("programs not found: cargo, npm"), "{card}");
    let fine = runner_lines(&[("office".into(), vec![without_programs("r2", &[])])]).join("\n");
    assert!(!fine.contains("not found"), "{fine}");
}

#[test]
fn status_names_runners_with_programs_not_found_and_keeps_them_online() {
    let per = vec![(
        "office".to_string(),
        vec![
            without_programs("r1", &["cargo"]),
            without_programs("r2", &[]),
        ],
    )];
    let text = runner_note_lines(&per).join("\n");
    assert!(
        text.contains("office")
            && text.contains("r1")
            && text.contains("programs not found: cargo"),
        "{text}"
    );
    assert!(!text.contains("r2"), "{text}");
    assert!(
        not_serving_lines(&per).is_empty(),
        "a runner without a program still serves"
    );
    let mut doc = serde_json::json!({ "brokers": [{ "broker": "office" }] });
    add_runners(&mut doc, &per);
    let notes = doc["brokers"][0]["runner_notes"].as_array().expect("notes");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["name"], "r1");
    assert_eq!(notes[0]["programs_missing"][0], "cargo");
    assert!(runner_note_lines(&[]).is_empty());
}

fn on_version(name: &str, version: Option<&str>) -> RunnerInfo {
    let mut r = runner_info(name, RunnerLiveness::Online, 3);
    r.caps.version = version.map(str::to_string);
    r
}

#[test]
fn a_runner_on_an_older_version_is_marked_in_runners_and_status() {
    let current = env!("CARGO_PKG_VERSION");
    let old = on_version("old", Some("0.1.0"));
    let text = runner_lines(&[("office".into(), vec![old.clone()])]).join("\n");
    assert!(
        text.contains("version 0.1.0 is behind") && text.contains("localrunner upgrade"),
        "{text}"
    );
    let same = on_version("same", Some(current));
    let text = runner_lines(&[("office".into(), vec![same])]).join("\n");
    assert!(!text.contains("is behind"), "{text}");
    let per = vec![(
        "office".to_string(),
        vec![
            old,
            on_version("same", Some("0.8.0")),
            on_version("newer", Some("0.9.0")),
            on_version("unknown", None),
        ],
    )];
    let text = runner_note_lines_for(&per, "0.8.0").join("\n");
    assert!(
        text.contains("old  version 0.1.0 is behind 0.8.0"),
        "{text}"
    );
    assert!(
        text.contains("unknown  version unknown is behind 0.8.0"),
        "a runner that reports no version is an earlier one: {text}"
    );
    assert!(!text.contains("same") && !text.contains("newer"), "{text}");
    assert!(
        not_serving_lines(&per).is_empty(),
        "a lagging runner still serves"
    );
    let mut doc = serde_json::json!({ "brokers": [{ "broker": "office" }] });
    add_runners(&mut doc, &per);
    let notes = doc["brokers"][0]["runner_notes"].as_array().expect("notes");
    assert!(notes
        .iter()
        .any(|n| n["name"] == "old" && n["version_behind"] == "0.1.0"));
    assert!(notes
        .iter()
        .any(|n| n["name"] == "unknown" && n["version_behind"] == "unknown"));
}

#[test]
fn the_exit_127_hint_of_a_log_is_taken_out_of_its_markers() {
    use lr_cli::commands::read_cmd::hint_of;
    let log = "git: not found\n=== hint: exit 127: `git` was not found on runner r1; list `git` in `programs` ===\n=== result: failed ===\n";
    assert_eq!(
        hint_of(log).unwrap(),
        "exit 127: `git` was not found on runner r1; list `git` in `programs`"
    );
    assert!(hint_of("all good\n").is_none());
}

const WEEK_S: u64 = 7 * 24 * 3600;

#[test]
fn a_runner_is_long_offline_only_when_offline_and_silent_for_a_week() {
    let long = runner_info("gone", RunnerLiveness::Offline, WEEK_S);
    assert!(long.long_offline());
    assert!(!runner_info("recent", RunnerLiveness::Offline, WEEK_S - 1).long_offline());
    assert!(!runner_info("slow", RunnerLiveness::Stale, 3 * WEEK_S).long_offline());
    assert!(!runner_info("up", RunnerLiveness::Online, 3 * WEEK_S).long_offline());
    let mut old_broker = runner_info("old", RunnerLiveness::Offline, WEEK_S);
    old_broker.liveness = None;
    assert!(
        old_broker.long_offline(),
        "an older broker says only online=false"
    );
    old_broker.silent_for_s = None;
    assert!(
        !old_broker.long_offline(),
        "without the silence it cannot be told"
    );
}

#[test]
fn the_runners_list_leaves_out_the_runners_offline_for_a_week_and_says_how_many() {
    let per = vec![
        (
            "home".to_string(),
            vec![
                runner_info("up", RunnerLiveness::Online, 1),
                runner_info("recent", RunnerLiveness::Offline, WEEK_S - 1),
                runner_info("gone", RunnerLiveness::Offline, WEEK_S),
                runner_info("lost", RunnerLiveness::Offline, 30 * 86_400),
            ],
            Vec::new(),
        ),
        (
            "far".to_string(),
            vec![runner_info("far-up", RunnerLiveness::Online, 1)],
            Vec::new(),
        ),
    ];
    let (kept, hidden) = without_long_offline(per);
    let names: Vec<&str> = kept[0].1.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["up", "recent"]);
    assert_eq!(kept[1].1.len(), 1);
    assert_eq!(hidden, vec![("home".to_string(), 2)]);
    let text = hidden_long_offline_text("home", 2);
    assert!(
        text.contains("2 runners offline for more than 7 days hidden"),
        "{text}"
    );
    assert!(text.contains("runners --all"), "{text}");
    assert!(hidden_long_offline_text("home", 1).contains("1 runner offline"));
}

#[test]
fn status_leaves_the_runners_offline_for_a_week_out_and_counts_them() {
    let per = vec![(
        "home".to_string(),
        vec![
            runner_info("recent", RunnerLiveness::Offline, 3600),
            runner_info("gone", RunnerLiveness::Offline, 30 * 86_400),
        ],
    )];
    let text = not_serving_lines(&per).join("\n");
    assert!(text.contains("recent"), "{text}");
    assert!(!text.contains("  gone "), "{text}");
    assert!(
        text.contains("1 runner offline for more than 7 days hidden"),
        "{text}"
    );
    let only_gone = vec![(
        "home".to_string(),
        vec![runner_info("gone", RunnerLiveness::Offline, 30 * 86_400)],
    )];
    let lines = not_serving_lines(&only_gone);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let mut doc = serde_json::json!({"brokers": [{"broker": "home"}]});
    add_runners(&mut doc, &per);
    assert_eq!(doc["brokers"][0]["long_offline_hidden"], 1, "{doc}");
    let listed = doc["brokers"][0]["runners"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{doc}");
}

#[test]
fn status_counts_the_runners_that_take_work_and_names_them() {
    let per = vec![(
        "local".to_string(),
        vec![
            runner_info("a", RunnerLiveness::Online, 1),
            runner_info("b", RunnerLiveness::Offline, 100),
            runner_info("c", RunnerLiveness::Online, 2),
        ],
    )];
    assert_eq!(
        runners_up_lines(&per),
        vec!["broker local: runners: 2 of 3 up (a, c)".to_string()]
    );
}

#[test]
fn status_warns_when_no_runner_is_up_and_says_how_to_start_one() {
    let per = vec![(
        "local".to_string(),
        vec![runner_info("a", RunnerLiveness::Offline, 100)],
    )];
    let lines = runners_up_lines(&per);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("warn: broker local: runners: 0 of 1 up")
            && lines[0].contains("localrunner up"),
        "{lines:?}"
    );
    assert!(runners_up_lines(&[("local".to_string(), Vec::new())]).is_empty());
}

#[test]
fn an_unreachable_broker_has_an_unknown_queue_and_remembered_orders_are_last_known_state() {
    let order = |broker: Option<&str>, outbox: bool, job: &str| lr_proto::HubOrder {
        broker: broker.map(String::from),
        outbox,
        summary: summary(job, 1_700_000_000_000),
        log: None,
    };
    let orders = vec![
        order(Some("local"), false, "j1"),
        order(Some("vps"), false, "j2"),
        order(Some("local"), true, "j3"),
    ];
    let lines = unknown_queue_lines("local", Some(Timestamp(1_700_000_000_000)), &orders);
    assert_eq!(
        lines[0],
        "broker local: the queue is unknown (the broker is unreachable)"
    );
    assert!(
        lines[1].contains("1 order(s)") && lines[1].contains("last known state at"),
        "{lines:?}"
    );
    assert!(
        lines[2].contains("j1") && !lines.iter().any(|l| l.contains("j2") || l.contains("j3")),
        "{lines:?}"
    );
    let none = unknown_queue_lines("local", None, &[]);
    assert_eq!(none.len(), 1, "{none:?}");
}

#[test]
fn explain_of_a_waiting_order_names_the_runners_of_the_other_brokers() {
    use lr_cli::commands::read_cmd::other_broker_lines;
    use lr_cli::dashboard::FitRow;
    use lr_proto::{RunnerFit, RunnerLiveness};
    let row = |broker: &str, runner: &str, fits: bool, reasons: &[&str]| FitRow {
        broker: broker.into(),
        fit: RunnerFit {
            runner: runner.into(),
            fits,
            reasons: reasons.iter().map(|r| r.to_string()).collect(),
            state: RunnerLiveness::Online,
            unmanaged: false,
            speed_milli: None,
            timeout_s: None,
            cpu: None,
        },
    };
    let rows = vec![
        row("local", "a", false, &["busy"]),
        row("vps", "b", true, &[]),
        row(
            "lan",
            "c",
            false,
            &["zone remote is not declared by the profile", "no tag x"],
        ),
    ];
    let lines = other_broker_lines("local", &rows);
    assert_eq!(
        lines,
        vec![
            "broker vps, runner b: fits".to_string(),
            "broker lan, runner c: does not fit: zone remote is not declared by the profile; no tag x".to_string(),
        ]
    );
    assert!(other_broker_lines("vps", &rows[1..2]).is_empty());
}

fn waiting() -> (lr_proto::WaitParts, lr_proto::WaitDetail) {
    let parts = lr_proto::WaitParts {
        reason: "the runner is busy".into(),
        unsuited: vec!["r9: bash not found".into(), "r8: no tag x".into()],
        labels: vec!["work".into()],
        priority: Some("no rule sets a priority: 0".into()),
        runner_order: Some("rule `near`".into()),
        routing: Some("routing: default preference\n  1. local: configured order".into()),
        not_moved: None,
    };
    let ahead = |job: &str, running, elapsed_s, timeout_s| lr_proto::BlockingJob {
        job: JobId(job.into()),
        label: Some("dev".into()),
        profile: Some("unit".into()),
        running,
        elapsed_s,
        timeout_s,
        slot: None,
    };
    let detail = lr_proto::WaitDetail {
        blocking: vec![ahead("j1", true, 180, 1800), ahead("j22", false, 0, 600)],
        unnamed: 2,
        bound_s: 1860,
        typical_s: None,
    };
    (parts, detail)
}

fn asked(verbose: bool) -> lr_cli::commands::ExplainArgs {
    let args: &[&str] = match verbose {
        true => &["explain", "j3", "--verbose"],
        false => &["explain", "j3"],
    };
    let Command::Explain(asked) = parse(args) else {
        panic!("explain");
    };
    asked
}

fn fit_rows() -> Vec<lr_cli::dashboard::FitRow> {
    let row = |broker: &str, runner: &str, fits: bool| lr_cli::dashboard::FitRow {
        broker: broker.into(),
        fit: lr_proto::RunnerFit {
            runner: runner.into(),
            fits,
            reasons: if fits { vec![] } else { vec!["busy".into()] },
            state: RunnerLiveness::Online,
            unmanaged: false,
            speed_milli: None,
            timeout_s: None,
            cpu: None,
        },
    };
    vec![
        row("local", "a", false),
        row("vps", "b", true),
        row("vps", "d", false),
        row("office-lan", "c", false),
    ]
}

#[test]
fn explain_of_a_waiting_order_is_split_into_short_blocks() {
    use lr_cli::commands::explain_view::waiting_card;
    let (parts, detail) = waiting();
    let lines = waiting_card(&asked(false), "local", &parts, Some(&detail), &fit_rows())
        .lines(&Out::plain());
    assert_eq!(
        lines,
        vec![
            "why            the runner is busy",
            "job            j3",
            "broker         local",
            "queue ahead    j1   running  3 min of 30 min  profile unit, label dev",
            "               j22  queued   timeout 10 min   profile unit, label dev",
            "               2 more ahead that you may not see",
            "               no later than 31 min",
            "other brokers  vps         fits: b",
            "               office-lan  does not fit",
            "details        localrunner explain j3 --verbose",
        ]
    );
}

#[test]
fn explain_verbose_adds_the_details_of_the_wait() {
    use lr_cli::commands::explain_view::waiting_card;
    let (parts, detail) = waiting();
    let text = waiting_card(&asked(true), "local", &parts, Some(&detail), &fit_rows())
        .lines(&Out::plain())
        .join("\n");
    for line in [
        "bound           no later than 31 min: the remaining timeouts",
        "other brokers   broker vps, runner b: fits",
        "                broker office-lan, runner c: does not fit: busy",
        "not suitable    r9: bash not found",
        "                r8: no tag x",
        "profile labels  work",
        "priority        no rule sets a priority: 0",
        "runner order    rule `near`",
        "routing         default preference",
        "                  1. local: configured order",
    ] {
        assert!(text.contains(line), "{line:?} not in\n{text}");
    }
    assert!(!text.contains("--verbose"), "{text}");
}

#[test]
fn explain_of_a_waiting_order_without_a_queue_or_other_brokers_has_neither_block() {
    use lr_cli::commands::explain_view::waiting_card;
    let parts = lr_proto::WaitParts {
        reason: "no suitable runner is online".into(),
        ..Default::default()
    };
    let text = waiting_card(&asked(false), "local", &parts, None, &[])
        .lines(&Out::plain())
        .join("\n");
    assert!(!text.contains("queue ahead"), "{text}");
    assert!(!text.contains("other brokers"), "{text}");
}

#[test]
fn explain_takes_verbose() {
    let Command::Explain(e) = parse(&["explain", "j2", "--verbose"]) else {
        panic!("explain");
    };
    assert!(e.verbose);
}

#[test]
fn the_pool_line_names_the_reservations_for_load_outside_the_broker() {
    let mut pool = default_pool();
    pool.reserves = vec![lr_proto::ReserveView {
        name: "actions-ci-1".into(),
        mem_mb: 4096,
        cpu: 2,
        tags: Vec::new(),
        exclusive: vec!["android-emulator".into()],
        taken_at: lr_core::Timestamp(1),
        expires_at: lr_core::Timestamp(2),
    }];
    let header = pool_runner_lines(&[(
        "office".to_string(),
        vec![pooled("r1", false, true)],
        vec![pool],
    )])[1]
        .clone();
    assert!(
        header.ends_with(", reserved for load outside the broker: actions-ci-1 (4096 MB, 2 cpu)"),
        "{header}"
    );
}

const SEEN: u64 = 1_700_000_000_000;

fn unmanaged(name: &str, state: UnmanagedState, seen: Option<u64>) -> RunnerInfo {
    let mut r = runner_info(name, RunnerLiveness::Online, 0);
    r.kind = Some(RunnerKind::Unmanaged);
    r.pool = Some("default".into());
    r.busy = Some(state == UnmanagedState::Held);
    r.can_start_now = Some(false);
    r.caps.disk_mb = 0;
    r.unmanaged = Some(UnmanagedInfo {
        kind: UnmanagedKind::Actions,
        dir: Some("/opt/runner".into()),
        ttl_s: 7200,
        state,
        held_since: (state == UnmanagedState::Held).then_some(Timestamp(SEEN)),
        hooks_seen_at: seen.map(Timestamp),
        last_hook: seen.map(|_| "job-started".to_string()),
        label: None,
        freeze: None,
    });
    r
}

#[test]
fn runners_table_shows_an_unmanaged_runner_with_its_state() {
    let view = vec![(
        "office".to_string(),
        vec![
            unmanaged("gh-idle", UnmanagedState::Idle, Some(SEEN)),
            unmanaged("gh-wait", UnmanagedState::Waiting, Some(SEEN)),
            unmanaged("gh-held", UnmanagedState::Held, Some(SEEN)),
            unmanaged("gh-new", UnmanagedState::Idle, None),
            unmanaged("gh-odd", UnmanagedState::Unknown, Some(SEEN)),
        ],
        vec![default_pool()],
    )];
    let text = pool_runner_lines(&view).join("\n");
    assert!(
        has_cells(&text, &["gh-idle", "idle", "unmanaged"]),
        "{text}"
    );
    assert!(
        has_cells(&text, &["gh-wait", "waiting", "unmanaged"]),
        "{text}"
    );
    assert!(
        has_cells(&text, &["gh-held", "holds the pool", "unmanaged"]),
        "{text}"
    );
    assert!(
        has_cells(&text, &["gh-new", "unknown", "unmanaged"]),
        "{text}"
    );
    assert!(
        has_cells(&text, &["gh-odd", "unknown", "unmanaged"]),
        "{text}"
    );
    assert!(!text.contains("behind"), "{text}");
    assert!(!text.contains("online"), "{text}");
}

fn freezing(state: UnmanagedState, freeze: lr_proto::FreezeState) -> RunnerInfo {
    let mut r = unmanaged("gh", state, Some(SEEN));
    r.unmanaged.as_mut().unwrap().freeze = Some(freeze);
    r
}

#[test]
fn a_frozen_runner_is_shown_as_frozen_and_the_card_says_how_each_is_kept_from_work() {
    use lr_proto::FreezeState as F;
    let state = |r: RunnerInfo| {
        let view = vec![("office".to_string(), vec![r], vec![default_pool()])];
        pool_runner_lines(&view).join("\n")
    };
    for freeze in [F::Frozen, F::LeftFrozen] {
        let text = state(freezing(UnmanagedState::Idle, freeze));
        assert!(has_cells(&text, &["gh", "frozen", "unmanaged"]), "{text}");
        let text = state(freezing(UnmanagedState::Held, freeze));
        assert!(has_cells(&text, &["gh", "holds the pool"]), "{text}");
    }
    let text = state(freezing(UnmanagedState::Idle, F::Ready));
    assert!(has_cells(&text, &["gh", "idle", "unmanaged"]), "{text}");
    for (freeze, said) in [
        (F::Off, "off (--no-freeze)"),
        (F::Container, "not freezable: it runs in a container"),
        (F::NoDirectory, "not freezable: no directory is registered"),
        (F::NoHelper, "no helper runs"),
        (F::NotFound, "its listener is not seen yet"),
        (F::Ready, "ready"),
        (F::Frozen, "frozen"),
        (F::LeftFrozen, "left frozen"),
    ] {
        let card = runner_card(&freezing(UnmanagedState::Idle, freeze));
        let text = card.lines(&Out::plain()).join("\n");
        assert!(
            text.lines()
                .any(|l| l.trim_start().starts_with("freezing") && l.contains(said)),
            "{freeze:?}: {text}"
        );
    }
    let old = unmanaged("gh", UnmanagedState::Idle, Some(SEEN));
    let text = runner_card(&old).lines(&Out::plain()).join("\n");
    assert!(!text.contains("freezing"), "an older broker: {text}");
}

#[test]
fn runners_card_shows_slot_dir_ttl_and_hooks_seen() {
    let held = unmanaged("gh", UnmanagedState::Held, Some(SEEN));
    let text = runner_card(&held).lines(&Out::plain()).join("\n");
    assert!(
        has_words(&text, &["state", "holds", "the", "pool"]),
        "{text}"
    );
    assert!(has_words(&text, &["dir", "/opt/runner"]), "{text}");
    assert!(has_words(&text, &["ttl", "7200", "s"]), "{text}");
    assert!(
        text.contains(&format!("held since {}", format_time(Timestamp(SEEN)))),
        "{text}"
    );
    assert!(
        text.contains(&format!("hooks seen  {}", format_time(Timestamp(SEEN)))),
        "{text}"
    );
    assert!(has_words(&text, &["last", "hook", "job-started"]), "{text}");
    assert!(!text.contains("upgrade it"), "{text}");
    assert!(!text.contains("this binary"), "{text}");

    let fresh = unmanaged("gh", UnmanagedState::Idle, None);
    let text = runner_card(&fresh).lines(&Out::plain()).join("\n");
    assert!(has_words(&text, &["hooks", "seen", "never"]), "{text}");
    assert!(has_words(&text, &["state", "unknown"]), "{text}");
    assert!(has_words(&text, &["slot", "unknown"]), "{text}");
    assert!(!text.contains("free"), "{text}");
    assert!(!text.contains("last hook"), "{text}");
    let seen = unmanaged("gh", UnmanagedState::Idle, Some(SEEN));
    let text = runner_card(&seen).lines(&Out::plain()).join("\n");
    assert!(has_words(&text, &["slot", "free"]), "{text}");
}

#[test]
fn runners_json_has_the_unmanaged_object() {
    let view = vec![(
        "office".to_string(),
        vec![unmanaged("gh", UnmanagedState::Held, Some(SEEN))],
        vec![default_pool()],
    )];
    let doc = runners_document(&view, &[]);
    let runner = &doc["brokers"][0]["runners"][0];
    assert_eq!(runner["kind"], "unmanaged");
    let u = &runner["unmanaged"];
    assert_eq!(u["kind"], "actions");
    assert_eq!(u["dir"], "/opt/runner");
    assert_eq!(u["ttl_s"], 7200);
    assert_eq!(u["state"], "held");
    assert_eq!(u["held_since"], SEEN);
    assert_eq!(u["hooks_seen_at"], SEEN);
    assert_eq!(u["last_hook"], "job-started");
    let unseen = vec![(
        "office".to_string(),
        vec![unmanaged("gh-new", UnmanagedState::Unknown, None)],
        vec![default_pool()],
    )];
    assert_eq!(
        runners_document(&unseen, &[])["brokers"][0]["runners"][0]["unmanaged"]["state"],
        "unknown"
    );
    let text = pool_runner_lines(&unseen).join("\n");
    assert!(
        has_cells(&text, &["gh-new", "unknown", "unmanaged"]),
        "{text}"
    );
}

#[test]
fn status_names_unmanaged_runners_and_does_not_count_them_as_serving() {
    use lr_cli::commands::view::{runner_note_lines_for, runners_up_lines, unmanaged_lines};
    let per = vec![(
        "office".to_string(),
        vec![
            unmanaged("gh-held", UnmanagedState::Held, Some(SEEN)),
            unmanaged("gh-idle", UnmanagedState::Idle, Some(SEEN)),
        ],
    )];
    let text = unmanaged_lines(&per).join("\n");
    assert!(text.contains("broker office: unmanaged runners"), "{text}");
    assert!(text.contains("gh-held  holds the pool"), "{text}");
    assert!(text.contains("gh-idle  idle"), "{text}");
    assert!(runner_note_lines_for(&per, "9.9.9").is_empty());
    let mut missing = unmanaged("gh-missing", UnmanagedState::Idle, Some(SEEN));
    missing.caps.programs_missing = ["node".to_string()].into_iter().collect();
    missing.caps.version = Some("0.1.0".into());
    let with_missing = vec![("office".to_string(), vec![missing])];
    assert!(runner_note_lines_for(&with_missing, "9.9.9").is_empty());
    let mut doc = serde_json::json!({"brokers": [{"broker": "office"}]});
    lr_cli::commands::view::add_runners(&mut doc, &with_missing);
    assert!(doc["brokers"][0].get("runner_notes").is_none(), "{doc}");
    let up = runners_up_lines(&per);
    assert!(up.is_empty(), "{up:?}");
}

#[test]
fn explain_of_a_finished_order_names_the_runner_its_broker_and_the_system() {
    use lr_cli::commands::read_cmd::RanOn;
    let ran = RanOn {
        runner: Some("vps:vps-1b74".into()),
        broker: "vps".into(),
        platform: None,
        runner_os: Some("Ubuntu 26.04 LTS".into()),
    };
    assert_eq!(
        ran.line(),
        "runner vps:vps-1b74, broker vps, Ubuntu 26.04 LTS"
    );
    let bare = RanOn {
        runner: None,
        broker: "local".into(),
        platform: Some("windows".into()),
        runner_os: None,
    };
    assert_eq!(bare.line(), "runner -, broker local, windows");
}

#[test]
fn a_job_stopped_for_a_ceiling_is_named_with_the_claim_the_peak_and_the_ceiling() {
    use lr_cli::commands::read_cmd::exceeded_line;
    let text = "finished: failed, declared resources exceeded (resource_exceeded); declared mem_mb exceeded: declared 6144 MB, ceiling 7680 MB, peak 7900 MB; ceiling = mem_mb × 1.25; the peak is a lower bound: the job was stopped there; raise mem_mb in the profile; memory peak 7900 MB, disk peak 40 MB";
    assert_eq!(
        exceeded_line(text).as_deref(),
        Some("stopped: memory above the runner ceiling (claim 6144 MB, peak 7900 MB, ceiling 7680 MB); ceiling = mem_mb × 1.25; the peak is a lower bound: the job was stopped there; raise mem_mb in the profile")
    );
    let disk = "finished: failed; declared disk_mb exceeded: declared 100 MB, ceiling 125 MB, peak 130 MB; ceiling = disk_mb × 1.25; the peak is a lower bound: the job was stopped there; raise disk_mb in the profile";
    assert!(exceeded_line(disk)
        .unwrap()
        .starts_with("stopped: disk above"));
    assert_eq!(exceeded_line("finished: passed; memory peak 5804 MB"), None);
}

#[test]
fn a_job_held_at_the_ceiling_is_not_said_to_be_stopped() {
    use lr_cli::commands::read_cmd::exceeded_line;
    let held = "finished: failed; declared mem_mb exceeded: declared 4000 MB, ceiling 5000 MB, peak 5000 MB; ceiling = mem_mb × 1.25; the peak is a lower bound: the job was held at the ceiling; raise mem_mb in the profile";
    assert_eq!(
        exceeded_line(held).as_deref(),
        Some("failed: memory at the runner ceiling (claim 4000 MB, peak 5000 MB, ceiling 5000 MB); ceiling = mem_mb × 1.25; the peak is a lower bound: the job was held at the ceiling; raise mem_mb in the profile")
    );
}

#[test]
fn a_ceiling_text_of_an_earlier_runner_claims_neither_a_stop_nor_a_hold() {
    use lr_cli::commands::read_cmd::exceeded_line;
    let earlier = "finished: failed; declared mem_mb exceeded: declared 1000 MB, ceiling 1001 MB, peak 1001 MB; raise mem_mb in the profile";
    assert_eq!(
        exceeded_line(earlier).as_deref(),
        Some("failed: memory at the runner ceiling (claim 1000 MB, peak 1001 MB, ceiling 1001 MB); ceiling ≈ mem_mb × 1.00 (rounded); the peak is a lower bound; raise mem_mb in the profile")
    );
}

#[test]
fn history_show_labels_a_held_job_as_failed_and_not_as_stopped() {
    let detail = JobDetail {
        runner_os: None,
        summary: summary("j", 0),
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
    };
    let lines = |line| {
        lr_cli::commands::history_cmd::show_lines_full(
            "local",
            &detail,
            &Out::plain(),
            None,
            Some(line),
            &[],
        )
        .join("\n")
    };
    let held = lines("failed: memory at the runner ceiling");
    assert!(has_words(&held, &["failed", "memory", "at"]), "{held}");
    assert!(!held.contains("stopped"), "{held}");
    let stopped = lines("memory above the runner ceiling");
    assert!(
        has_words(&stopped, &["stopped", "memory", "above"]),
        "{stopped}"
    );
}

#[test]
fn the_details_hint_keeps_the_broker_and_the_client() {
    use lr_cli::commands::explain_view::waiting_card;
    let Command::Explain(asked) = parse(&["explain", "j3", "--broker", "vps", "--client", "k1"])
    else {
        panic!("explain");
    };
    let parts = lr_proto::WaitParts::default();
    let lines = waiting_card(&asked, "vps", &parts, None, &[]).lines(&Out::plain());
    let hint = lines.last().unwrap();
    assert!(
        hint.ends_with("localrunner explain j3 --broker vps --client k1 --verbose"),
        "{hint}"
    );
}

#[test]
fn a_runner_is_found_by_its_name_with_or_without_the_local_prefix() {
    use lr_cli::commands::read_cmd::{listed_name, same_runner};
    assert!(same_runner("local:r1", "r1"));
    assert!(same_runner("r1", "local:r1"));
    assert!(same_runner("local:r1", "local:r1"));
    assert!(!same_runner("local:r1", "r2"));
    let per = vec![(
        "local".to_string(),
        vec![runner_info("local:r1", RunnerLiveness::Online, 0)],
        Vec::new(),
    )];
    assert_eq!(listed_name(&per, "r1"), "local:r1");
    assert_eq!(listed_name(&per, "other"), "other");
    let lines = lr_cli::commands::read_cmd::runner_cards(&per, "r1", &[], &Out::plain());
    assert!(!lines.is_empty(), "{lines:?}");
}

#[test]
fn a_runner_whose_process_runs_and_is_not_online_is_starting() {
    use lr_cli::commands::read_cmd::{starting_runners, starting_text};
    let online = vec![(
        "local".to_string(),
        vec![runner_info("local:r1", RunnerLiveness::Online, 0)],
        Vec::new(),
    )];
    let alive: BTreeSet<String> = ["r1".to_string(), "r2".to_string()].into();
    assert_eq!(starting_runners(&online, &alive), ["r2".to_string()]);
    let offline = vec![(
        "local".to_string(),
        vec![runner_info("local:r1", RunnerLiveness::Offline, 0)],
        Vec::new(),
    )];
    assert_eq!(
        starting_runners(&offline, &alive),
        ["r1".to_string(), "r2".to_string()]
    );
    assert!(starting_text("r2").contains("starting"));
}

fn requirements() -> Requirements {
    Requirements {
        platform: None,
        timeout_s: 60,
        mem_mb: 128,
        cpu: 1,
        disk_mb: 0,
        programs: Vec::new(),
        tags: Default::default(),
        exclusive: Default::default(),
        services: Vec::new(),
        secrets: Default::default(),
        cache: Vec::new(),
        zones: None,
        commands: Default::default(),
        variant_gate: Default::default(),
        variant_programs: Vec::new(),
        exclusive_dir: None,
        env: Default::default(),
        hub_values: Vec::new(),
        scaling: None,
    }
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
}

fn record(given: &[(&str, &str)], bound: &[(&str, &str)]) -> JobDetail {
    JobDetail {
        runner_os: None,
        summary: summary("j1", H),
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
        needs: Some(JobNeeds {
            requirements: requirements(),
            args: pairs(given).into_iter().collect(),
            bound_args: pairs(bound),
            zones_default: false,
            ran_with: None,
        }),
    }
}

async fn log_hub(detail: JobDetail) -> IpcClient {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match &req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: vec![BrokerStatus {
                        name: "office".into(),
                        zone: Some(Zone::Lan),
                        available: true,
                        outbox: 0,
                        since: None,
                        version: None,
                    }],
                },
                CliRequest::Read(CliRead {
                    request: ReadRequest::HistoryShow { .. },
                    ..
                }) => CliReply::Read {
                    broker: "office".into(),
                    reply: ReadReply::Job(Box::new(detail.clone())),
                },
                CliRequest::Read(CliRead {
                    request: ReadRequest::Log { .. },
                    ..
                }) => CliReply::LogChunk {
                    broker: "office".into(),
                    text: "=== step build ===\nb1\n".into(),
                    end: true,
                },
                other => panic!("log asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

async fn printed_log(detail: JobDetail, flags: &[&str]) -> String {
    printed_log_with(Arc::new(lr_obs::Redactor::new(&[])), detail, flags).await
}

async fn printed_log_with(
    redactor: Arc<lr_obs::Redactor>,
    detail: JobDetail,
    flags: &[&str],
) -> String {
    let client = log_hub(detail).await;
    let mut argv = vec!["log", "j1"];
    argv.extend_from_slice(flags);
    let Command::Log(a) = parse(&argv) else {
        panic!("log");
    };
    let mut printed = String::new();
    log_on(&client, &a, &redactor, &mut |text| printed.push_str(text))
        .await
        .expect("the log is printed");
    printed
}

#[tokio::test]
async fn a_log_starts_with_the_job_the_profile_and_the_arguments() {
    let bound = [("ref", "main"), ("abis", "x86 arm64")];
    for flags in [&[][..], &["--full"], &["--tail", "1"], &["-f"]] {
        assert_eq!(
            printed_log(record(&[], &bound), flags).await,
            "=== job j1 | profile unit | args ref=main abis=x86 arm64 ===\n=== step build ===\nb1\n",
            "{flags:?}"
        );
    }
    let printed = printed_log(record(&[], &bound), &["--json"]).await;
    assert!(!printed.contains("=== job "), "{printed}");
    let last: serde_json::Value = serde_json::from_str(printed.lines().last().unwrap()).unwrap();
    assert_eq!(
        last,
        serde_json::json!({"job": "j1", "broker": "office", "end": true,
            "profile": "unit", "args": {"ref": "main", "abis": "x86 arm64"}})
    );
}

#[tokio::test]
async fn the_header_masks_secrets_and_stays_one_line() {
    let bound = [
        ("token", "abc def"),
        ("password", "first\nsecond third"),
        ("note", "a\nb"),
    ];
    let printed = printed_log(record(&[], &bound), &[]).await;
    assert_eq!(
        printed,
        "=== job j1 | profile unit | args token=***(name: token) password=***(name: password) note=a b ===\n=== step build ===\nb1\n"
    );
    let json = printed_log(record(&[], &bound), &["--json"]).await;
    let last: serde_json::Value = serde_json::from_str(json.lines().last().unwrap()).unwrap();
    assert_eq!(
        last["args"],
        serde_json::json!({"token": "***", "password": "***", "note": "a\nb"})
    );
    for leaked in ["abc", "def", "first", "second", "third"] {
        assert!(!json.contains(leaked), "{leaked}: {json}");
    }
}

#[tokio::test]
async fn a_registered_secret_in_any_part_of_the_header_is_masked() {
    let redactor = Arc::new(lr_obs::Redactor::new(&[]));
    redactor.protect("zzprofilezz");
    redactor.protect("zznamezz");
    let mut detail = record(&[], &[("zznamezz", "v"), ("token", "abc def")]);
    detail.summary.profile = Some("zzprofilezz".into());
    let printed = printed_log_with(redactor, detail, &[]).await;
    assert_eq!(
        printed,
        "=== job j1 | profile *** | args ***=v token=***(name: token) ===\n=== step build ===\nb1\n"
    );
}

#[tokio::test]
async fn the_name_appended_to_a_mask_is_masked_too() {
    let redactor = Arc::new(lr_obs::Redactor::new(&[]));
    redactor.protect("name: token");
    let detail = record(&[], &[("token", "abc def")]);
    let printed = printed_log_with(redactor, detail, &[]).await;
    assert_eq!(
        printed,
        "=== job j1 | profile unit | args token=***(***) ===\n=== step build ===\nb1\n"
    );
}

#[tokio::test]
async fn the_header_without_arguments_or_record() {
    let job = JobId("j1".into());
    assert_eq!(
        log_header(&job, Some("unit"), &[]),
        "=== job j1 | profile unit ===\n"
    );
    assert_eq!(log_header(&job, None, &[]), "=== job j1 ===\n");
    assert_eq!(
        printed_log(record(&[], &[]), &["--grep", "b1"]).await,
        "b1\n"
    );
}

#[tokio::test]
async fn a_regex_filters_the_log_without_the_header() {
    let flags = ["--regex", "^b[0-9]$"];
    assert_eq!(printed_log(record(&[], &[]), &flags).await, "b1\n");
}

#[tokio::test]
async fn the_last_json_line_of_a_search_names_the_profile_and_the_arguments() {
    let bound = [("ref", "main"), ("token", "abc def")];
    for search in [["--regex", "^b"], ["--grep", "b1"], ["--grep", "nothing"]] {
        let flags = [search[0], search[1], "--json"];
        let json = printed_log(record(&[], &bound), &flags).await;
        assert!(!json.contains("=== job "), "{json}");
        let last: serde_json::Value = serde_json::from_str(json.lines().last().unwrap()).unwrap();
        assert_eq!(
            last,
            serde_json::json!({"job": "j1", "broker": "office", "end": true,
                "profile": "unit", "args": {"ref": "main", "token": "***"}}),
            "{search:?}"
        );
    }
}

#[tokio::test]
async fn the_header_falls_back_to_the_given_args() {
    let printed = printed_log(record(&[("ref", "x")], &[]), &[]).await;
    assert!(
        printed.starts_with("=== job j1 | profile unit | args ref=x ===\n"),
        "{printed}"
    );
}

#[test]
fn explain_of_a_waiting_order_says_why_it_is_not_moved() {
    use lr_cli::commands::explain_view::waiting_card;
    let parts = lr_proto::WaitParts {
        reason: "slot of ci".into(),
        not_moved: Some("vps: would wait".into()),
        ..Default::default()
    };
    let lines = waiting_card(&asked(false), "local", &parts, None, &[]).lines(&Out::plain());
    assert!(
        lines.contains(&"not moved  vps: would wait".to_string()),
        "{lines:?}"
    );
}

fn matching_runs() -> Vec<JobSummary> {
    let mut runs: Vec<JobSummary> = (0..8)
        .map(|i| summary(&format!("j{i}"), 10 * H + i))
        .collect();
    for run in runs.iter_mut().take(6) {
        run.state = JobState::Cancelled;
    }
    for run in runs.iter_mut().take(4) {
        run.reason = Some(lr_proto::ReasonCode::Rejected(
            lr_proto::RejectReason::NoMatchingRunner,
        ));
    }
    runs
}

fn runs_outside_the_window() -> Vec<JobSummary> {
    [H, H + 1, 15 * H, 15 * H + 1]
        .into_iter()
        .enumerate()
        .map(|(i, at)| summary(&format!("outside{i}"), at))
        .collect()
}

async fn history_hub(search_known: bool, counts: bool) -> IpcClient {
    fake_history_hub(search_known, counts, true).await
}

async fn history_hub_ignoring_the_window() -> IpcClient {
    fake_history_hub(true, true, false).await
}

async fn fake_history_hub(search_known: bool, counts: bool, window_known: bool) -> IpcClient {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match &req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: vec![BrokerStatus {
                        name: "office".into(),
                        zone: Some(Zone::Lan),
                        available: true,
                        outbox: 0,
                        since: None,
                        version: None,
                    }],
                },
                CliRequest::Read(CliRead {
                    broker,
                    request: ReadRequest::History(f),
                }) => {
                    let name = broker.clone().unwrap();
                    let mut jobs = match name.as_str() {
                        "hub" => {
                            let mut refused = summary("refused", 9 * H);
                            refused.started_at = None;
                            refused.state = JobState::Cancelled;
                            refused.reason = Some(lr_proto::ReasonCode::Rejected(
                                lr_proto::RejectReason::NoMatchingRunner,
                            ));
                            match f.ran_since.is_some() || f.ran_until.is_some() {
                                true => vec![refused],
                                false => Vec::new(),
                            }
                        }
                        _ => {
                            let mut all = matching_runs();
                            all.extend(runs_outside_the_window());
                            all
                        }
                    };
                    jobs.retain(|s| {
                        f.state.is_none_or(|state| s.state == state)
                            && f.since.is_none_or(|t| s.queued_at >= t)
                            && (!window_known || overlaps(s, f.ran_since, f.ran_until))
                    });
                    let selects = search_known
                        && f.search
                            .as_ref()
                            .is_some_and(|s| s.result.as_deref() == Some("rejected"));
                    if selects {
                        jobs.retain(lr_proto::is_rejected);
                    }
                    let total = (name != "hub" && counts).then_some(jobs.len() as u64);
                    jobs.truncate(f.effective_limit() as usize);
                    CliReply::Read {
                        broker: name,
                        reply: ReadReply::History {
                            jobs,
                            next: None,
                            total,
                            moved: None,
                            selected: selects,
                        },
                    }
                }
                CliRequest::Read(CliRead { broker, .. }) => CliReply::Read {
                    broker: broker.clone().unwrap(),
                    reply: ReadReply::Unknown,
                },
                other => panic!("history asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

async fn counted(search_known: bool, flags: &[&str]) -> (u64, u64, bool) {
    counted_by(history_hub(search_known, true).await, flags).await
}

async fn counted_by(client: IpcClient, flags: &[&str]) -> (u64, u64, bool) {
    let (jobs, total, truncated) = listed_by(client, flags).await;
    (jobs.len() as u64, total, truncated)
}

async fn listed_by(client: IpcClient, flags: &[&str]) -> (Vec<String>, u64, bool) {
    let mut argv = vec!["history", "--json", "--all"];
    argv.extend_from_slice(flags);
    let Command::History(a) = parse(&argv) else {
        panic!("history");
    };
    let answer = history_json(&client, &a.filters, Timestamp(20 * H))
        .await
        .expect("the history is read");
    (
        answer["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|j| j["job"].as_str().unwrap().to_string())
            .collect(),
        answer["total"].as_u64().unwrap(),
        answer["truncated"].as_bool().unwrap(),
    )
}

#[tokio::test]
async fn a_cut_history_counts_every_match_and_says_so() {
    for (flags, total) in [
        (&["--since", "11h"][..], 10),
        (&["--ran-since", "11h"], 10),
        (&["--ran-until", "9h"], 10),
        (&["--result", "rejected"], 4),
    ] {
        let mut argv = flags.to_vec();
        argv.extend_from_slice(&["--limit", "3"]);
        let answer = listed_by(history_hub(true, true).await, &argv).await;
        let newest = ["j2", "j1", "j0"].map(String::from).to_vec();
        assert_eq!(answer, (newest, total, true), "{flags:?}");
    }
}

#[tokio::test]
async fn a_cut_history_narrowed_here_is_truncated() {
    let answer = counted(false, &["--result", "rejected", "--limit", "5"]).await;
    assert_eq!(answer, (4, 4, true));
    let answer = counted(false, &["--result", "rejected"]).await;
    assert_eq!(answer, (4, 4, false));
}

#[tokio::test]
async fn a_page_with_rows_outside_the_window_does_not_vouch_for_the_total() {
    let client = history_hub_ignoring_the_window().await;
    let answer = counted_by(client, &["--ran-since", "11h", "--limit", "9"]).await;
    assert_eq!(answer, (8, 8, true));
}

#[tokio::test]
async fn a_page_of_matches_does_not_vouch_for_the_total_of_a_broker_without_the_search() {
    let answer = counted(false, &["--result", "rejected", "--limit", "3"]).await;
    assert_eq!(answer, (3, 3, true));
}

#[tokio::test]
async fn a_full_page_of_a_broker_without_a_total_is_truncated() {
    let client = history_hub(false, false).await;
    let answer = counted_by(client, &["--since", "11h", "--limit", "3"]).await;
    assert_eq!(answer, (3, 3, true));
}

#[test]
fn a_limit_above_the_maximum_is_warned_about() {
    assert_eq!(
        limit_warning(Some(10_000)).as_deref(),
        Some("--limit above 500: showing at most 500")
    );
    assert_eq!(limit_warning(Some(500)), None);
    assert_eq!(limit_warning(None), None);
}

fn history_command(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("history")
        .args(args)
        .env_remove("GITHUB_ACTIONS")
        .env(
            "LOCALRUNNER_STATE_DIR",
            std::env::temp_dir().join("lr-cli-no-state"),
        )
        .output()
        .expect("the binary runs")
}

#[test]
fn history_warns_about_a_limit_above_the_maximum() {
    let warning = "--limit above 500: showing at most 500";
    let above = history_command(&["--all", "--limit", "501"]);
    let err = String::from_utf8_lossy(&above.stderr);
    assert!(err.contains(warning), "{err}");
    let within = history_command(&["--all", "--limit", "500"]);
    let err = String::from_utf8_lossy(&within.stderr);
    assert!(!err.contains("--limit above"), "{err}");
}

#[test]
fn history_help_names_the_maximum_of_limit() {
    let help = history_command(&["--help"]);
    let out = String::from_utf8_lossy(&help.stdout);
    assert!(out.contains("500 at most"), "{out}");
}

#[test]
fn stats_say_that_others_are_left_out_and_add_them_up() {
    let view = |own_only, others| StatsView {
        own_only,
        others,
        profiles: Vec::new(),
        clients: Vec::new(),
    };
    let text = |own_only, others| stats_lines(&[("vps".into(), view(own_only, others))]).join("\n");
    let others = Some(lr_proto::Others {
        runs: 162,
        busy_ms: 62_000,
    });
    let both = text(Some(true), others);
    assert!(both.contains("only your own runs are counted"), "{both}");
    assert!(both.contains("others: 162 runs, busy 1m02s"), "{both}");
    let hidden = text(Some(true), None);
    assert!(
        hidden.contains("only your own runs are counted"),
        "{hidden}"
    );
    assert!(!hidden.contains("others:"), "{hidden}");
    for unmarked in [text(Some(false), None), text(None, None)] {
        assert!(!unmarked.contains("your own"), "{unmarked}");
        assert!(!unmarked.contains("others:"), "{unmarked}");
    }
}

#[test]
fn stats_json_carries_the_own_only_mark_and_the_others() {
    let view = |own_only, others| StatsView {
        own_only,
        others,
        profiles: Vec::new(),
        clients: Vec::new(),
    };
    let others = Some(lr_proto::Others {
        runs: 162,
        busy_ms: 62_000,
    });
    let doc = stats_document(
        &[
            ("vps".into(), view(Some(true), others)),
            ("old".into(), view(None, None)),
        ],
        &[],
    );
    let vps = &doc["brokers"][0]["stats"];
    assert_eq!(vps["own_only"], true, "{doc}");
    assert_eq!(
        vps["others"],
        serde_json::json!({"runs": 162, "busy_ms": 62_000}),
        "{doc}"
    );
    let old = &doc["brokers"][1]["stats"];
    assert!(
        old.get("own_only").is_none() && old.get("others").is_none(),
        "{doc}"
    );
}

fn reconnecting(name: &str) -> RunnerInfo {
    let mut r = runner_info(name, RunnerLiveness::Offline, 5);
    r.busy = Some(true);
    r.reconnecting = true;
    r
}

fn settled(runners: Vec<RunnerInfo>, alive: &[&str]) -> (Vec<RunnerInfo>, Vec<String>) {
    use lr_cli::commands::read_cmd::{settle_runners, starting_runners};
    let alive: BTreeSet<String> = alive.iter().map(|n| n.to_string()).collect();
    let per = vec![("local".to_string(), runners, Vec::new())];
    let starting = starting_runners(&per, &alive);
    let mut runners = per.into_iter().next().unwrap().1;
    settle_runners(vec![&mut runners], &alive);
    (runners, starting)
}

fn shown(runners: &[RunnerInfo]) -> String {
    let per = vec![("local".to_string(), runners.to_vec())];
    let mut lines = runner_lines(&per);
    lines.extend(not_serving_lines(&per));
    lines.join("\n")
}

#[test]
fn runners_shows_busy_not_offline_for_a_reconnecting_runner() {
    let (runners, starting) = settled(vec![reconnecting("local:r1")], &["r1"]);
    assert!(starting.is_empty(), "{starting:?}");
    let text = shown(&runners);
    assert!(text.contains("busy") && !text.contains("offline"), "{text}");
    let card = runner_card(&runners[0]).lines(&Out::plain()).join("\n");
    assert!(card.contains("busy") && !card.contains("offline"), "{card}");
    let up = runners_up_lines(&[("local".to_string(), runners)]).join("\n");
    assert!(!up.contains("warn"), "{up}");
}

#[test]
fn a_busy_runner_whose_process_runs_is_not_shown_offline() {
    let mut r = runner_info("local:r1", RunnerLiveness::Offline, 100);
    r.busy = Some(true);
    let (runners, starting) = settled(vec![r.clone()], &["r1"]);
    assert!(starting.is_empty(), "{starting:?}");
    let text = shown(&runners);
    assert!(text.contains("busy") && !text.contains("offline"), "{text}");
    let (runners, _) = settled(vec![r], &[]);
    assert!(
        shown(&runners).contains("offline"),
        "a dead process stays offline"
    );
}

#[test]
fn status_shows_starting_not_offline() {
    let row = runner_info("local:r1", RunnerLiveness::Offline, 5);
    let (runners, starting) = settled(vec![row], &["r1"]);
    assert_eq!(starting, ["r1".to_string()]);
    assert!(runners.is_empty(), "{runners:?}");
}

#[test]
fn a_runner_drained_under_the_upgrade_lock_is_never_shown_offline() {
    let offline = || {
        let mut r = runner_info("local:r1", RunnerLiveness::Offline, 1);
        r.busy = Some(false);
        r
    };
    let online = || runner_info("local:r1", RunnerLiveness::Online, 0);
    for rows in [vec![], vec![online()], vec![offline()], vec![online()]] {
        let (runners, starting) = settled(rows, &["r1"]);
        let text = shown(&runners);
        assert!(!text.contains("offline"), "{text}");
        assert!(
            starting.len() == 1 || text.contains("online"),
            "{text} {starting:?}"
        );
    }
}

#[test]
fn the_runner_table_shows_the_speed_of_each_runner() {
    let with = |name: &str, speed_milli: Option<u32>, speed_manual: bool| RunnerInfo {
        speed_milli,
        speed_manual,
        other_machine: false,
        ..runner_info(name, RunnerLiveness::Online, 0)
    };
    let view = vec![(
        "office".to_string(),
        vec![
            with("measured", Some(1250), false),
            with("by-hand", Some(500), true),
            with("old", None, false),
        ],
        vec![default_pool()],
    )];
    let text = pool_runner_lines(&view).join("\n");
    assert!(has_cells(&text, &["CPU", "SPEED", "DISK"]), "{text}");
    let line = |name: &str| text.lines().find(|l| l.contains(name)).unwrap().to_string();
    assert!(line("measured").contains(" 1.25 "), "{text}");
    assert!(line("by-hand").contains(" 0.50 set "), "{text}");
    let at = line("SPEED").find("SPEED").unwrap();
    assert!(line("old")[at..].starts_with("- "), "{text}");
}

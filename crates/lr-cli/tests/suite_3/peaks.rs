use lr_cli::commands::history_cmd::{history_lines, show_lines, show_lines_on};
use lr_cli::commands::jobs::mine_line;
use lr_cli::commands::read_cmd::runner_card;
use lr_cli::commands::view::{add_ages, status_json};
use lr_cli::render::Out;
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::{
    JobDetail, JobSummary, PoolLoad, ReasonCode, RunnerInfo, StatusView, WireCapabilities,
    WireSource,
};
use std::collections::{BTreeMap, BTreeSet};

fn summary(peaks: Option<(u64, u64)>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId("j1".into()),
        client_label: "dev".into(),
        state: JobState::Failed,
        platform: None,
        runner: Some("r1".into()),
        queued_at: Timestamp(1000),
        started_at: Some(Timestamp(2000)),
        finished_at: Some(Timestamp(9000)),
        exit_code: None,
        reason: Some(ReasonCode::ResourceExceeded),
        project: Some("owner/repo".into()),
        label: Some("agent".into()),
        profile: Some("unit".into()),
        source: Some(WireSource::Session),
        note: None,
        cwd: None,
        timeout_s: None,
        github_run_url: None,
        peak_mem_mb: peaks.map(|p| p.0),
        peak_disk_mb: peaks.map(|p| p.1),
        cpu_held: None,
        labels: Vec::new(),
        cancelled_by: None,
    }
}

fn detail(s: JobSummary) -> JobDetail {
    JobDetail {
        runner_os: None,
        summary: s,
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
    }
}

fn has_run(line: &str, words: &[&str]) -> bool {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    tokens.windows(words.len()).any(|w| w == words)
}

#[test]
fn history_has_peak_columns_with_dashes_for_unknown_values() {
    let rows = vec![
        ("local".to_string(), summary(Some((900, 40)))),
        ("local".to_string(), summary(None)),
    ];
    let lines = history_lines(&rows);
    assert!(
        has_run(
            &lines[0],
            &[
                "RUNNER",
                "ZONE",
                "PRIORITY",
                "PEAK_MEM_MB",
                "PEAK_DISK_MB",
                "BROKER",
                "REASON"
            ]
        ),
        "{}",
        lines[0]
    );
    assert!(
        has_run(&lines[1], &["r1", "-", "-", "900", "40", "local"]),
        "{}",
        lines[1]
    );
    assert!(
        has_run(&lines[2], &["r1", "-", "-", "-", "-", "local"]),
        "{}",
        lines[2]
    );
}

#[test]
fn the_card_shows_the_reason_and_peaks_only_when_known() {
    let text = show_lines("local", &detail(summary(Some((900, 40))))).join("\n");
    assert!(text.contains("resource_exceeded"), "{text}");
    assert!(
        text.lines()
            .any(|l| has_run(l, &["peak", "mem", "900", "MB"])),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| has_run(l, &["peak", "disk", "40", "MB"])),
        "{text}"
    );
    let bare = show_lines("local", &detail(summary(None))).join("\n");
    assert!(!bare.contains("peak"), "{bare}");
}

#[test]
fn the_card_names_the_os_of_the_runner_and_a_dash_without_it() {
    let d = detail(summary(None));
    let with = show_lines_on("local", &d, &Out::plain(), Some("Ubuntu 24.04")).join("\n");
    assert!(
        with.lines()
            .any(|l| has_run(l, &["runner", "os", "Ubuntu", "24.04"])),
        "{with}"
    );
    let without = show_lines("local", &d).join("\n");
    assert!(
        without.lines().any(|l| has_run(l, &["runner", "os", "-"])),
        "{without}"
    );
}

#[test]
fn the_card_and_the_json_of_a_run_name_the_time_at_the_cpu_quota() {
    let mut s = summary(None);
    let bare = show_lines("local", &detail(s.clone())).join("\n");
    assert!(!bare.contains("quota"), "{bare}");
    let json = serde_json::to_value(detail(s.clone())).unwrap();
    assert!(!json.to_string().contains("cpu_held"), "{json}");
    s.cpu_held = Some(lr_core::CpuHeld {
        held_ms: 4_600,
        run_ms: 12_000,
        cores: 6.0,
    });
    let text = show_lines("local", &detail(s.clone())).join("\n");
    let words = "at the CPU quota (6 cores) for 4.6 s of 12 s";
    assert!(
        text.lines()
            .any(|l| l.starts_with("cpu ") && l.ends_with(words)),
        "{text}"
    );
    let json = serde_json::to_value(detail(s)).unwrap();
    assert_eq!(json["summary"]["cpu_held"]["held_ms"], 4_600);
}

#[test]
fn jobs_line_adds_peaks_only_when_known() {
    assert!(mine_line(&summary(Some((900, 40)))).ends_with("\tpeak mem 900 MB, disk 40 MB"));
    assert!(!mine_line(&summary(None)).contains("peak"));
}

#[test]
fn status_json_carries_peaks_of_recent_jobs() {
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: Vec::new(),
        recent: vec![summary(Some((900, 40))), summary(None)],
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let mut json = status_json(&[("local".to_string(), view)]);
    add_ages(&mut json, Timestamp(10_000));
    let recent = &json["brokers"][0]["recent"];
    assert_eq!(recent[0]["peak_mem_mb"], 900);
    assert_eq!(recent[0]["peak_disk_mb"], 40);
    assert_eq!(recent[0]["reason"], "resource_exceeded");
    assert!(recent[1].get("peak_mem_mb").is_none());
}

#[test]
fn runners_list_shows_enforcement() {
    let caps = |enforcement: Option<&str>| WireCapabilities {
        bench: None,
        environment: None,
        os: None,
        secrets: Default::default(),
        job_env: Default::default(),
        platforms: BTreeSet::from(["linux".to_string()]),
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
        enforcement: enforcement.map(str::to_string),
        version: None,
        enforce_limit: false,
        programs_missing: Default::default(),
        program_versions: Default::default(),
    };
    let runner = |name: &str, enforcement: Option<&str>| RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: name.into(),
        online: true,
        caps: caps(enforcement),
        last_seen: None,
        free_mem_mb: 1,
        free_cpu: 1,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: None,
        silent_for_s: None,
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
        reconnecting: false,
    };
    let mut current = runner("r3", Some("os"));
    current.caps.enforce_limit = true;
    let value = |r: &RunnerInfo| {
        let lines = runner_card(r).lines(&Out::plain());
        let line = lines
            .iter()
            .find(|l| l.starts_with("enforcement"))
            .unwrap_or_else(|| panic!("{lines:?}"))
            .clone();
        line.trim_start_matches("enforcement").trim().to_string()
    };
    assert_eq!(
        value(&runner("r1", Some("watcher"))),
        "watcher (limit mode not supported: runs as warn; no systemd here, so the memory of a job is not limited; in a container the total limit is set by Docker: mem_limit, cpus)"
    );
    assert_eq!(
        value(&runner("r2", None)),
        "unknown (limit mode not supported: runs as warn; an earlier version, or the runner has not reported it yet)"
    );
    assert_eq!(value(&current), "os");
}

#[test]
fn history_shows_the_zone_and_priority_of_a_run_and_whose_local_runner_it_was() {
    let mut own = summary(None);
    own.runner = Some("local:r1".into());
    own.zone = Some(lr_core::Zone::Local);
    own.priority = Some(10);
    let mut foreign = summary(None);
    foreign.runner = Some("local:r1".into());
    foreign.zone = Some(lr_core::Zone::Remote);
    foreign.priority = Some(-3);
    let rows = vec![("local".to_string(), own), ("vps".to_string(), foreign)];
    let lines = history_lines(&rows);
    assert!(
        has_run(&lines[1], &["local:r1", "local", "10", "-", "-", "local"]),
        "{}",
        lines[1]
    );
    assert!(
        has_run(&lines[2], &["vps:r1", "remote", "-3", "-", "-", "vps"]),
        "{}",
        lines[2]
    );
}

#[test]
fn the_json_of_a_history_row_carries_zone_priority_and_rule() {
    let mut row = summary(None);
    row.zone = Some(lr_core::Zone::Remote);
    row.priority = Some(-3);
    row.rule = Some("label ci".into());
    let value = serde_json::to_value(&row).unwrap();
    assert_eq!(value["zone"], "remote");
    assert_eq!(value["priority"], -3);
    assert_eq!(value["rule"], "label ci");
}

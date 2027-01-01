use lr_cli::commands::read_cmd::{runner_card, runner_card_with};
use lr_cli::render::Out;
use lr_cli::runner_rows::{runner_jobs, runner_rows, RunnerJob, FINISHED_JOBS};
use lr_core::{JobId, JobState, MachineRef, Timestamp, Zone};
use lr_proto::{
    CardRow, CardTone, HeldTag, JobSummary, RunnerInfo, RunnerKind, RunnerLiveness, ServiceReport,
    ServiceState, WireCapabilities, WireSecret, WireServiceStatus,
};
use std::collections::{BTreeMap, BTreeSet};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn runner() -> RunnerInfo {
    RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        name: "dev-win".into(),
        online: true,
        caps: WireCapabilities {
            core_score: None,
            bench: None,
            platforms: set(&["windows"]),
            mem_mb: 32768,
            cpu: 16,
            disk_mb: 184320,
            programs: set(&["git", "cargo"]),
            tags: set(&["gradle"]),
            max_job_timeout_s: Some(3600),
            services: BTreeMap::from([("postgres".to_string(), WireServiceStatus::Unavailable)]),
            machine: Some(MachineRef("my-pc".into())),
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            cache_max_mb: Some(2048),
            cache_used_mb: Some(512),
            cache_free_mb: None,
            service_mem_mb: BTreeMap::new(),
            commands: set(&["deploy"]),
            enforcement: Some("os".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            enforce_limit: true,
            programs_missing: BTreeSet::new(),
            program_versions: Default::default(),
            environment: None,
            os: Some("Windows 11".into()),
            secrets: BTreeMap::from([
                (
                    "NPM_TOKEN".to_string(),
                    WireSecret {
                        source: "env".into(),
                        set: false,
                        checked_at: Some(1_700_000_000_000),
                    },
                ),
                (
                    "VAULT".to_string(),
                    WireSecret {
                        source: "keychain".into(),
                        set: false,
                        checked_at: None,
                    },
                ),
            ]),
            job_env: set(&["CI", "HOME"]),
        },
        last_seen: Some(Timestamp(1_700_000_000_000)),
        free_mem_mb: 19456,
        free_cpu: 12,
        held_tags: vec![HeldTag {
            tag: "gradle".into(),
            job: JobId("j4f2a".into()),
            exclusive: true,
        }],
        services: Vec::<ServiceReport>::new(),
        unmet: Vec::new(),
        liveness: Some(RunnerLiveness::Online),
        silent_for_s: Some(3),
        kind: Some(RunnerKind::Local),
        pool: Some("default".into()),
        can_start_now: Some(true),
        busy: Some(false),
        unmanaged: None,
        reconnecting: false,
        zone: Some(Zone::Local),
    }
}

fn row<'a>(rows: &'a [CardRow], label: &str) -> &'a CardRow {
    rows.iter()
        .find(|r| r.label == label)
        .unwrap_or_else(|| panic!("no row {label}: {rows:?}"))
}

fn labels(rows: &[CardRow]) -> Vec<String> {
    rows.iter().map(|r| r.label.clone()).collect()
}

#[test]
fn rows_use_the_config_keys_as_labels() {
    let mut r = runner();
    r.caps.accept_min_mem_mb = Some(1024);
    r.caps.accept_min_free_disk_mb = Some(2048);
    let found = labels(&runner_rows(&r, &[]));
    for key in [
        "mem_mb",
        "cpu",
        "max_job_timeout_s",
        "min_mem_mb",
        "min_free_disk_mb",
        "commands",
        "secrets",
        "job_env",
    ] {
        assert!(found.contains(&key.to_string()), "{key}: {found:?}");
    }
    assert!(!found.contains(&"memory".to_string()), "{found:?}");
}

#[test]
fn memory_is_in_mb_with_gb_in_brackets() {
    let rows = runner_rows(&runner(), &[]);
    assert_eq!(
        row(&rows, "mem_mb").value,
        "32768 (32 GB), free in the pool 19456"
    );
    assert_eq!(row(&rows, "disk").value, "184320 MB free (180 GB)");
}

#[test]
fn min_rows_appear_only_when_set() {
    let none = labels(&runner_rows(&runner(), &[]));
    assert!(!none.contains(&"min_mem_mb".to_string()));
    assert!(!none.contains(&"min_free_disk_mb".to_string()));
    let mut r = runner();
    r.caps.accept_min_mem_mb = Some(1024);
    r.caps.accept_min_free_disk_mb = Some(2048);
    let rows = runner_rows(&r, &[]);
    assert!(row(&rows, "min_mem_mb").value.starts_with("1024"));
    let disk = &row(&rows, "min_free_disk_mb").value;
    assert!(
        disk.starts_with("2048") && disk.contains("180 GB free now"),
        "{disk}"
    );
}

#[test]
fn programs_row_says_only_declared_programs_are_listed() {
    let rows = runner_rows(&runner(), &[]);
    let programs = &row(&rows, "programs").value;
    assert!(programs.starts_with("cargo, git"), "{programs}");
    assert!(
        programs.contains("only the programs declared"),
        "{programs}"
    );
}

#[test]
fn not_found_programs_are_a_warn_row() {
    let mut r = runner();
    r.caps.programs_missing = set(&["npm"]);
    let rows = runner_rows(&r, &[]);
    let missing = rows
        .iter()
        .find(|x| x.value.starts_with("programs not found"))
        .expect("a row");
    assert_eq!(missing.tone, CardTone::Warn);
    assert!(missing.value.contains("npm"));
}

#[test]
fn services_show_name_and_state_word() {
    let rows = runner_rows(&runner(), &[]);
    let s = row(&rows, "services");
    assert_eq!(s.value, "postgres: unavailable");
    assert_eq!(s.tone, CardTone::Warn);
    let mut live = runner();
    live.services = vec![ServiceReport {
        name: "postgres".into(),
        state: ServiceState::Idle,
        mem_mb: 100,
        remaining_s: None,
    }];
    assert_eq!(
        row(&runner_rows(&live, &[]), "services").value,
        "postgres: idle"
    );
}

#[test]
fn secrets_and_job_env_show_names_never_values() {
    let rows = runner_rows(&runner(), &[]);
    assert_eq!(
        row(&rows, "secrets").value,
        "NPM_TOKEN: env, not set, checked 2023-11-14 22:13:20Z; VAULT: keychain, not checked"
    );
    let env = &row(&rows, "job_env").value;
    assert!(env.starts_with("CI, HOME"), "{env}");
}

#[test]
fn unmet_row_keeps_the_low_disk_reason() {
    let mut r = runner();
    r.unmet = vec!["free disk 900 MB is below min_free_disk_mb 2048".into()];
    let rows = runner_rows(&r, &[]);
    let u = row(&rows, "unmet");
    assert_eq!(u.value, "free disk 900 MB is below min_free_disk_mb 2048");
    assert_eq!(u.tone, CardTone::Bad);
}

#[test]
fn jobs_row_lists_the_jobs_of_the_runner() {
    let jobs = vec![RunnerJob {
        job: JobId("j1".into()),
        state: "running".into(),
        profile: "rust-unit".into(),
    }];
    let rows = runner_rows(&runner(), &jobs);
    assert_eq!(row(&rows, "jobs").value, "j1 running (rust-unit)");
    assert!(!labels(&runner_rows(&runner(), &[])).contains(&"jobs".to_string()));
}

#[test]
fn cli_card_prints_the_same_labels_as_the_rows() {
    let mut r = runner();
    r.caps.accept_min_mem_mb = Some(1024);
    r.caps.accept_min_free_disk_mb = Some(2048);
    r.caps.programs_missing = set(&["npm"]);
    r.unmet = vec!["x".into()];
    let rows = runner_rows(&r, &[]);
    let card = runner_card(&r).lines(&Out::plain());
    assert_eq!(card.len(), rows.len());
    for (line, row) in card.iter().zip(&rows) {
        if row.label.is_empty() {
            assert!(line.trim_start().starts_with(&row.value), "{line}");
        } else {
            assert!(line.starts_with(&row.label), "{line} vs {}", row.label);
            assert!(line.ends_with(&row.value), "{line}");
        }
    }
}

fn summary(job: &str, state: JobState, runner: &str, finished: Option<u64>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job.into()),
        client_label: "laptop".into(),
        state,
        platform: Some("windows".into()),
        runner: Some(runner.into()),
        queued_at: Timestamp(1_700_000_000_000),
        started_at: Some(Timestamp(1_700_000_000_000)),
        finished_at: finished.map(Timestamp),
        exit_code: None,
        reason: None,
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
fn the_jobs_row_has_running_first_then_at_most_five_finished() {
    let mut all = Vec::new();
    for i in 0..7u64 {
        let state = if i == 3 {
            JobState::Failed
        } else {
            JobState::Passed
        };
        all.push(summary(
            &format!("done-{i}"),
            state,
            "dev-win",
            Some(1_700_000_001_000 + i * 1000),
        ));
    }
    all.push(summary("run-1", JobState::Running, "dev-win", None));
    all.push(summary("other", JobState::Running, "box-2", None));
    all.push(summary(
        "late",
        JobState::Passed,
        "box-2",
        Some(1_800_000_000_000),
    ));
    let mut waiting = summary("wait", JobState::Queued, "dev-win", None);
    waiting.started_at = None;
    all.push(waiting);
    let jobs = runner_jobs("dev-win", &all);
    let ids: Vec<&str> = jobs.iter().map(|j| j.job.0.as_str()).collect();
    assert_eq!(
        ids,
        ["run-1", "done-6", "done-5", "done-4", "done-3", "done-2"],
        "running first, then the newest finished"
    );
    assert_eq!(FINISHED_JOBS, 5);
    let rows = runner_rows(&runner(), &jobs);
    assert_eq!(
        row(&rows, "jobs").value,
        "run-1 running (unit), done-6 passed (unit), done-5 passed (unit), \
         done-4 passed (unit), done-3 failed (unit), done-2 passed (unit)"
    );
    assert_eq!(labels(&rows)[..2], ["name", "jobs"]);
    let card = runner_card_with(&runner(), &jobs).lines(&Out::plain());
    let line = card
        .iter()
        .find(|l| l.starts_with("jobs"))
        .unwrap_or_else(|| panic!("{card:?}"));
    assert!(line.ends_with(&row(&rows, "jobs").value), "{line}");
    assert!(!line.contains("<a"), "the CLI prints no links: {line}");
}

#[test]
fn a_runner_that_reports_no_names_says_so_and_a_current_one_says_nothing() {
    let current = runner_rows(&runner(), &[]);
    assert!(current
        .iter()
        .all(|r| r.label != "names of secrets and variables"));
    let mut old = runner();
    old.caps.version = Some("0.17.0".into());
    let rows = runner_rows(&old, &[]);
    assert_eq!(
        row(&rows, "names of secrets and variables").value,
        "not reported by this runner: upgrade it"
    );
}

fn versioned() -> RunnerInfo {
    let mut r = runner();
    r.caps.programs = set(&["git", "tool"]);
    r.caps.program_versions = BTreeMap::from([(
        "tool".to_string(),
        vec!["0.5.0".to_string(), "0.6.0".to_string()],
    )]);
    r
}

#[test]
fn the_programs_row_shows_the_versions_in_the_order_of_the_runner() {
    let programs = &row(&runner_rows(&versioned(), &[]), "programs")
        .value
        .clone();
    assert!(
        programs.starts_with("git; tool 0.5.0, 0.6.0 ("),
        "{programs}"
    );
}

#[test]
fn the_wide_table_and_the_json_show_the_versions() {
    let r = versioned();
    let table = lr_cli::commands::read_cmd::runner_table(&[&r], true)
        .lines(&Out::plain())
        .join("\n");
    assert!(table.contains("git; tool 0.5.0, 0.6.0"), "{table}");
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(
        json["caps"]["program_versions"]["tool"],
        serde_json::json!(["0.5.0", "0.6.0"])
    );
}

mod common;

use common::*;
use lr_abstractions::fakes::{JobScript, MemoryFiles, StepScript};
use lr_abstractions::{
    CacheEntry, CacheKey, DiskSpace, Enforce, Exceeded, Files, LimitedResource, RunnerStore, Usage,
};
use lr_core::{JobState, Timestamp};
use lr_proto::{AssignSpec, ReasonCode, WireEnforce, WireLimits};
use lr_runner::{CacheLayout, CleanupOn, Retention, RunnerSettings};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SEC: Duration = Duration::from_secs(1);

fn parse(text: &str) -> Result<RunnerSettings, lr_runner::SettingsError> {
    RunnerSettings::from_toml(&format!("name = \"r\"\n{text}"), PathBuf::from("/s"))
}

fn refused(text: &str) -> String {
    parse(text).unwrap_err().0
}

fn job(mem: u64, disk: u64) -> AssignSpec {
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 600)], 600);
    spec.requirements.mem_mb = mem;
    spec.requirements.cpu = 2;
    spec.requirements.disk_mb = disk;
    spec
}

fn kill_policy() -> WireLimits {
    WireLimits {
        mode: WireEnforce::Kill,
        mem_headroom_pct: 125,
        disk_headroom_pct: 150,
    }
}

fn hook(name: &str, command: &str) -> String {
    format!("[[cleanup]]\nname = \"{name}\"\ncommand = \"{command}\"\n")
}

#[test]
fn limits_keys_are_parsed() {
    let s = parse("[limits]\nenforce = \"kill\"\nmem_headroom = 1.5\ndisk_headroom = 2\n").unwrap();
    assert_eq!(s.enforce, Some(Enforce::Kill));
    assert_eq!(
        (s.mem_headroom_pct, s.disk_headroom_pct),
        (Some(150), Some(200))
    );
    let none = parse("").unwrap();
    assert_eq!(
        (none.enforce, none.mem_headroom_pct, none.disk_headroom_pct),
        (None, None, None)
    );
    assert!(none.cleanup.is_empty() && none.job_env.is_empty());
}

#[test]
fn the_limit_mode_is_parsed() {
    let s = parse("[limits]\nenforce = \"limit\"\n").unwrap();
    assert_eq!(s.enforce, Some(Enforce::Limit));
}

#[test]
fn the_runner_announces_limit_only_where_the_os_can_hold_memory() {
    let mut s = parse("").unwrap();
    assert!(
        !s.capabilities(None).enforce_limit,
        "not before the assembly has determined the enforcement"
    );
    s.enforcement = Some("os".into());
    assert!(s.capabilities(None).enforce_limit);
    s.enforcement = Some("watcher".into());
    assert!(!s.capabilities(None).enforce_limit);
}

#[test]
fn bad_limits_keys_are_refused() {
    assert!(refused("[limits]\nenforce = \"stop\"\n").contains("enforce"));
    let hold = refused("[limits]\nenforce = \"hold\"\n");
    assert!(
        hold.contains("\"off\", \"warn\", \"limit\" or \"kill\""),
        "{hold}"
    );
    assert!(refused("[limits]\nmem_headroom = 0.5\n").contains("mem_headroom"));
    assert!(refused("[limits]\ndisk_headroom = 1000.0\n").contains("disk_headroom"));
}

#[test]
fn cleanup_entries_get_defaults_and_are_validated() {
    let s = parse(&hook("docker", "stop-containers")).unwrap();
    let h = &s.cleanup[0];
    assert_eq!((h.timeout_s, h.on.len()), (60, 5));
    let s = parse("[[cleanup]]\nname = \"a\"\ncommand = \"x\"\ntimeout_s = 5\non = [\"killed\", \"timeout\"]\n").unwrap();
    assert_eq!(s.cleanup[0].timeout_s, 5);
    assert!(
        s.cleanup[0].on.contains(&CleanupOn::Killed)
            && !s.cleanup[0].on.contains(&CleanupOn::Passed)
    );
    assert!(refused(&format!("{}{}", hook("a", "x"), hook("a", "y"))).contains("twice"));
    assert!(refused(&hook("a", " ")).contains("empty command"));
    assert!(
        refused("[[cleanup]]\nname = \"a\"\ncommand = \"x\"\ntimeout_s = 0\n")
            .contains("timeout_s")
    );
    assert!(
        refused("[[cleanup]]\nname = \"a\"\ncommand = \"x\"\non = [\"never\"]\n").contains("never")
    );
    assert!(refused("[[cleanup]]\nname = \"a\"\ncommand = \"x\"\non = []\n").contains("`on`"));
}

#[test]
fn job_env_is_validated() {
    let s = parse("[job_env]\nGRADLE_OPTS = \"-Dorg.gradle.daemon=false\"\n").unwrap();
    assert_eq!(s.job_env["GRADLE_OPTS"], "-Dorg.gradle.daemon=false");
    assert_eq!(
        parse("[job_env]\nHOME = \"/data/home\"\n").unwrap().job_env["HOME"],
        "/data/home"
    );
    assert_eq!(
        parse("[job_env]\n\"ProgramFiles(x86)\" = 'C:\\Program Files (x86)'\n")
            .unwrap()
            .job_env["ProgramFiles(x86)"],
        "C:\\Program Files (x86)"
    );
    for bad in [
        "(X)",
        "PATH",
        "path",
        "TEMP",
        "tmp",
        "TMPDIR",
        "LOCALRUNNER_JOB_ID",
        "1X",
        "A-B",
    ] {
        let text = format!("[job_env]\n\"{bad}\" = \"v\"\n");
        assert!(refused(&text).contains("[job_env]"), "{bad}");
    }
}

#[test]
fn cleanup_outcome_follows_state_and_reason() {
    use JobState::*;
    let on = |s, r: Option<ReasonCode>| CleanupOn::of(s, r.as_ref());
    assert_eq!(on(Passed, None), CleanupOn::Passed);
    assert_eq!(on(Failed, None), CleanupOn::Failed);
    assert_eq!(
        on(Failed, Some(ReasonCode::ResourceExceeded)),
        CleanupOn::Killed
    );
    assert_eq!(
        on(Cancelled, Some(ReasonCode::BrokerUnavailable)),
        CleanupOn::Killed
    );
    assert_eq!(
        on(Cancelled, Some(ReasonCode::CancelledByUser)),
        CleanupOn::Cancelled
    );
    assert_eq!(on(Timeout, None), CleanupOn::Timeout);
}

#[test]
fn owner_env_wins_over_existing_variables() {
    let mut env = vec![
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "2".to_string()),
    ];
    let owner = [
        ("B".to_string(), "9".to_string()),
        ("C".to_string(), "3".to_string()),
    ]
    .into();
    lr_runner::apply_owner_env(&mut env, &owner);
    assert_eq!(env.iter().filter(|(n, _)| n == "B").count(), 1);
    assert!(env.contains(&("B".into(), "9".into())) && env.contains(&("C".into(), "3".into())));
}

const QUOTA: lr_core::CpuHeld = lr_core::CpuHeld {
    held_ms: 4_600,
    run_ms: 12_000,
    cores: 2.0,
};

#[tokio::test]
async fn limits_reach_the_process_runner_and_peaks_are_reported() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100_000);
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0)]).usage(Usage {
            peak_mem_mb: Some(3000),
            peak_disk_mb: Some(700),
            cpu_held: Some(QUOTA),
        }),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = job(4000, 1000);
    spec.limits = Some(kill_policy());
    b.assign("job-1", 1, spec).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Passed);
    assert_eq!((r.peak_mem_mb, r.peak_disk_mb), (Some(3000), Some(700)));
    assert_eq!(r.cpu_held, Some(QUOTA));
    let l = &rig.process.runs()[0].limits;
    assert_eq!(l.mode, Enforce::Kill);
    assert_eq!(
        (l.mem_mb, l.disk_mb, l.cpu_millis),
        (Some(5000), Some(1500), Some(2000))
    );
    assert_eq!(l.procs, Some(512));
}

async fn cpu_run(held_ms: u64) -> (lr_proto::JobResult, String) {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let done = StepScript::new(Duration::ZERO, 0).output(b"no newline");
    rig.script(
        "job-1",
        JobScript::new(vec![done]).usage(Usage {
            cpu_held: Some(lr_core::CpuHeld { held_ms, ..QUOTA }),
            ..Usage::default()
        }),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 1000)).await;
    let msgs = b.until_result().await;
    (result_of(&msgs), chunks_text(&msgs))
}

#[tokio::test]
async fn a_noticeable_time_at_the_cpu_quota_ends_the_log_with_one_line() {
    let (result, text) = cpu_run(4_600).await;
    assert_eq!(result.cpu_held, Some(QUOTA));
    let (_, line) = text.split_once("no newline\n").expect(&text);
    assert!(line.starts_with("localrunner: "), "{text}");
    assert!(
        line.contains("CPU quota (2 cores) for 4.6 s of 12 s"),
        "{text}"
    );
    assert!(line.ends_with('\n') && line.lines().count() == 1, "{text}");
}

#[tokio::test]
async fn a_time_below_the_threshold_is_neither_printed_nor_reported() {
    let (result, text) = cpu_run(900).await;
    assert_eq!(result.cpu_held, None);
    assert!(!text.contains("CPU quota"), "{text}");
}

#[tokio::test]
async fn with_enforce_off_nothing_is_limited() {
    let mut rig = Rig::new();
    rig.settings.enforce = Some(Enforce::Off);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100_000);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 1000)).await;
    assert_eq!(result_of(&b.until_result().await).state, JobState::Passed);
    let l = &rig.process.runs()[0].limits;
    assert_eq!(l.mode, Enforce::Off);
    assert_eq!(
        (l.mem_mb, l.disk_mb, l.cpu_millis, l.procs),
        (None, None, None, None)
    );
}

#[tokio::test]
async fn a_job_gets_a_private_temp_that_is_measured_and_removed() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100_000);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 1000)).await;
    assert_eq!(result_of(&b.until_result().await).state, JobState::Passed);
    let run = &rig.process.runs()[0];
    let temp = state_dir().join("tmp").join("lr-job-1");
    assert!(run.limits.disk_dirs.contains(&temp));
    let dir = temp.to_string_lossy().into_owned();
    assert!(run.env.contains(&("TEMP".into(), dir.clone())));
    assert!(run.env.contains(&("TMPDIR".into(), dir)));
    assert!(!rig.files.is_dir(&temp));
}

#[tokio::test]
async fn temp_directories_left_by_a_crash_are_removed_at_start() {
    let rig = Rig::new();
    let left = state_dir().join("tmp").join("lr-dead-job");
    rig.files.mkdir(&left);
    assert!(rig.files.is_dir(&left));
    let (_c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    assert!(!rig.files.is_dir(&left));
}

#[tokio::test]
async fn runner_toml_mode_replaces_the_broker_mode() {
    let mut rig = Rig::new();
    rig.settings.enforce = Some(Enforce::Off);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100_000);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = job(4000, 0);
    spec.limits = Some(kill_policy());
    b.assign("job-1", 1, spec).await;
    b.until_result().await;
    assert_eq!(rig.process.runs()[0].limits.mode, Enforce::Off);
}

#[tokio::test]
async fn exceeded_job_fails_with_the_resource_reason() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0)])
            .usage(Usage {
                peak_mem_mb: Some(5200),
                peak_disk_mb: None,
                cpu_held: None,
            })
            .exceeded(Exceeded {
                resource: LimitedResource::Memory,
                limit_mb: 5000,
                declared_mb: Some(4000),
                peak_mb: 5200,
            }),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, Some(ReasonCode::ResourceExceeded));
    assert_eq!(
        r.detail.as_deref(),
        Some("declared mem_mb exceeded: declared 4000 MB, ceiling 5000 MB, peak 5200 MB; ceiling = mem_mb × 1.25; the peak is a lower bound: the job was stopped there; raise mem_mb in the profile")
    );
    assert_eq!(r.peak_mem_mb, Some(5200));
}

#[tokio::test]
async fn a_job_held_at_the_ceiling_is_not_said_to_be_stopped() {
    let mut rig = Rig::new();
    rig.settings.enforce = Some(Enforce::Limit);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0)]).exceeded(Exceeded {
            resource: LimitedResource::Memory,
            limit_mb: 5000,
            declared_mb: Some(4000),
            peak_mb: 5000,
        }),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(
        r.detail.as_deref(),
        Some("declared mem_mb exceeded: declared 4000 MB, ceiling 5000 MB, peak 5000 MB; ceiling = mem_mb × 1.25; the peak is a lower bound: the job was held at the ceiling; raise mem_mb in the profile")
    );
}

#[tokio::test]
async fn disk_admission_requires_the_headroom() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 1200);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 1000)).await;
    assert_eq!(result_of(&b.until_result().await).state, JobState::Passed);
    let mut spec = job(0, 1000);
    spec.limits = Some(kill_policy());
    b.assign("job-2", 1, spec).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.reason, Some(ReasonCode::DiskInsufficient));
    assert!(r.detail.unwrap().contains("needs 1500 MB"));
}

fn with_hooks(rig: &mut Rig, hooks: &str) {
    let text = format!("name = \"runner-a\"\n{hooks}");
    let parsed = RunnerSettings::from_toml(&text, rig.settings.state_dir.clone()).unwrap();
    rig.settings.cleanup = parsed.cleanup;
    rig.settings.job_env = parsed.job_env;
    rig.files.mkdir(Path::new("/w/tree"));
}

fn hook_runs(rig: &Rig) -> Vec<lr_abstractions::JobSpec> {
    rig.process
        .runs()
        .into_iter()
        .filter(|r| r.job.0.contains(".cleanup."))
        .collect()
}

#[tokio::test]
async fn cleanup_runs_after_pass_and_fail_with_the_job_label() {
    for (code, expect) in [(0, JobState::Passed), (3, JobState::Failed)] {
        let mut rig = Rig::new();
        with_hooks(
            &mut rig,
            &format!(
                "{}[job_env]\nGRADLE_OPTS = \"-Dx\"\n",
                hook("docker", "remove-labelled")
            ),
        );
        rig.script(
            "job-1",
            JobScript::new(vec![StepScript::new(Duration::ZERO, code)]),
        );
        let (_c, _h) = rig.start();
        let b = Broker::accept(&rig).await;
        b.assign("job-1", 1, job(0, 0)).await;
        let msgs = b.until_result().await;
        assert_eq!(result_of(&msgs).state, expect);
        let runs = hook_runs(&rig);
        assert_eq!(runs.len(), 1);
        let h = &runs[0];
        assert_eq!(h.steps[0].spec.command, "remove-labelled");
        assert_eq!(h.timeout_s, 60);
        assert_eq!(
            h.header,
            vec![("cleanup".to_string(), "docker".to_string())]
        );
        assert!(h
            .env
            .contains(&("LOCALRUNNER_JOB_LABEL".into(), "lr-job-1".into())));
        assert!(h
            .env
            .contains(&("LOCALRUNNER_JOB_ID".into(), "job-1".into())));
        assert!(h.env.contains(&("GRADLE_OPTS".into(), "-Dx".into())));
        let job_run = &rig.process.runs()[0];
        assert!(job_run.env.contains(&("GRADLE_OPTS".into(), "-Dx".into())));
        assert!(job_run
            .env
            .contains(&("LOCALRUNNER_JOB_LABEL".into(), "lr-job-1".into())));
    }
}

#[tokio::test]
async fn failing_hook_is_logged_and_does_not_change_the_result() {
    let mut rig = Rig::new();
    with_hooks(&mut rig, &hook("flaky", "boom"));
    rig.script(
        "job-1.cleanup.flaky",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 7)]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 0)).await;
    let msgs = b.until_result().await;
    assert_eq!(result_of(&msgs).state, JobState::Passed);
    assert!(chunks_text(&msgs).contains("warning: cleanup flaky ended failed (exit code 7)"));
    assert!(rig.logs_text().contains("cleanup hook failed"));
}

#[tokio::test]
async fn hooks_follow_their_on_list() {
    let mut rig = Rig::new();
    with_hooks(
        &mut rig,
        "[[cleanup]]\nname = \"only-failed\"\ncommand = \"x\"\non = [\"failed\"]\n",
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 0)).await;
    b.until_result().await;
    assert!(hook_runs(&rig).is_empty());
}

#[tokio::test]
async fn cleanup_runs_after_cancel() {
    let mut rig = Rig::new();
    with_hooks(&mut rig, &hook("any", "x"));
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 0)).await;
    b.next_job_msg().await.unwrap();
    b.cancel("job-1", 2, ReasonCode::CancelledByUser).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Cancelled);
    assert_eq!(hook_runs(&rig).len(), 1);
}

#[tokio::test]
async fn cleanup_runs_after_a_resource_kill_and_a_timeout() {
    let mut rig = Rig::new();
    with_hooks(
        &mut rig,
        "[[cleanup]]\nname = \"k\"\ncommand = \"x\"\non = [\"killed\"]\n[[cleanup]]\nname = \"t\"\ncommand = \"x\"\non = [\"timeout\"]\n",
    );
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0)]).exceeded(Exceeded {
            resource: LimitedResource::Disk,
            limit_mb: 10,
            declared_mb: Some(8),
            peak_mb: 11,
        }),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.reason, Some(ReasonCode::ResourceExceeded));
    let names: Vec<String> = hook_runs(&rig).iter().map(|r| r.job.0.clone()).collect();
    assert_eq!(names, vec!["job-1.cleanup.k".to_string()]);
}

#[tokio::test]
async fn a_job_cut_short_by_a_runner_restart_gets_its_cleanup_hooks_at_the_next_start() {
    let mut rig = Rig::new();
    with_hooks(
        &mut rig,
        &format!(
            "{}[[cleanup]]
name = \"after-pass\"
command = \"x\"
on = [\"passed\"]
",
            hook("docker", "remove-labelled")
        ),
    );
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (_c, h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(0, 0)).await;
    b.next_job_msg().await.unwrap();
    rig.settle().await;
    assert!(hook_runs(&rig).is_empty(), "nothing ran yet");
    h.abort();
    rig.settle().await;
    rig.net.cut(BROKER);
    let (_c2, _h2) = rig.start();
    let b2 = Broker::accept(&rig).await;
    let msgs = b2.until_result().await;
    assert_eq!(result_of(&msgs).reason, Some(ReasonCode::RunnerRestarted));
    let runs = hook_runs(&rig);
    assert_eq!(runs.len(), 1, "only the hooks that apply to a killed job");
    assert_eq!(runs[0].job.0, "job-1.cleanup.docker");
    assert!(runs[0]
        .env
        .contains(&("LOCALRUNNER_JOB_LABEL".into(), "lr-job-1".into())));
    assert!(runs[0]
        .env
        .contains(&("LOCALRUNNER_JOB_ID".into(), "job-1".into())));
}

#[tokio::test]
async fn a_failed_step_that_ran_out_of_disk_is_an_environment_failure() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 1).output(
            b"error: failed to write: No space left on device (os error 28)\n",
        )]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, Some(ReasonCode::DiskInsufficient));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("ran out of disk")),
        "{:?}",
        r.detail
    );
}

#[tokio::test]
async fn a_failed_step_without_a_disk_message_stays_an_ordinary_failure() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![
            StepScript::new(Duration::ZERO, 1).output(b"2 tests failed\n")
        ]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, None);
}

#[tokio::test]
async fn a_disk_message_of_an_earlier_passing_step_does_not_blame_a_later_failure() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![
            StepScript::new(Duration::ZERO, 0).output(b"retrying after: No space left on device\n"),
            StepScript::new(Duration::ZERO, 1).output(b"2 tests failed\n"),
        ]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = job(4000, 0);
    spec.steps = vec![step("a", "make", 600), step("b", "make test", 600)];
    b.assign("job-1", 1, spec).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, None);
}

#[tokio::test]
async fn a_message_about_disk_in_a_passing_job_changes_nothing() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![
            StepScript::new(Duration::ZERO, 0).output(b"retrying after: No space left on device\n")
        ]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, job(4000, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Passed);
    assert_eq!(r.reason, None);
}

const GB: u64 = 1024 * 1024 * 1024;
const DAY: u64 = 86_400_000;

fn key(name: &str) -> CacheKey {
    CacheKey {
        client: "client-1".into(),
        project: "acme/app".into(),
        name: name.into(),
    }
}

fn cache_dir(name: &str) -> PathBuf {
    CacheLayout::new(state_dir()).path(&key(name))
}

fn stray() -> PathBuf {
    state_dir().join("cache").join("stray")
}

fn put_stray(rig: &Rig) {
    rig.files
        .put(&stray().join("p").join("n").join("f"), b"0123456789");
}

async fn index(rig: &Rig, name: &str, bytes: u64, last_used: u64) {
    let dir = cache_dir(name);
    rig.files.put(&dir.join("f"), b"12345");
    rig.store
        .upsert_cache(CacheEntry {
            key: key(name),
            path: dir.display().to_string(),
            bytes,
            last_used: Timestamp(last_used),
        })
        .await
        .unwrap();
}

async fn indexed(rig: &Rig) -> Vec<String> {
    let entries = rig.store.cache_entries().await.unwrap();
    entries.into_iter().map(|e| e.key.name).collect()
}

fn limited_to_one_gb() -> Rig {
    let mut rig = Rig::new();
    rig.settings.cache = Retention {
        max_size_gb: Some(1),
        retention_days: None,
    };
    rig.files.mkdir(Path::new("/w/tree"));
    rig
}

fn cached_job(cache: &str) -> AssignSpec {
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 600)], 600);
    spec.requirements.cache = vec![cache.to_string()];
    spec
}

async fn run_one_job(b: &Broker, spec: AssignSpec) {
    b.assign("job-1", 1, spec).await;
    assert_eq!(result_of(&b.until_result().await).state, JobState::Passed);
}

#[tokio::test]
async fn unindexed_content_goes_before_an_indexed_entry() {
    let rig = limited_to_one_gb();
    index(&rig, "kept", GB, START - 15 * DAY).await;
    put_stray(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(!rig.files.exists(&stray()).await.unwrap());
    assert!(rig.files.is_dir(&cache_dir("kept")));
    assert_eq!(indexed(&rig).await, ["kept"]);
}

#[tokio::test]
async fn unindexed_content_stays_while_the_cache_is_within_the_limit() {
    let rig = limited_to_one_gb();
    put_stray(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(rig.files.file(&stray().join("p/n/f")).is_some());
}

#[tokio::test]
async fn unindexed_content_of_a_cache_in_use_is_never_removed() {
    let rig = limited_to_one_gb();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    index(&rig, "old", 2 * GB, START).await;
    let used = cache_dir("target");
    rig.files.put(&used.join("f"), b"in use");
    let sibling = used.parent().unwrap().join("leftover");
    rig.files.put(&sibling.join("f"), b"x");
    let beside = used.parent().unwrap().join("note");
    rig.files.put(&beside, b"x");
    run_one_job(&b, cached_job("target")).await;
    assert!(rig.files.file(&used.join("f")).is_some());
    assert!(!rig.files.exists(&sibling).await.unwrap());
    assert!(!rig.files.exists(&beside).await.unwrap());
}

#[tokio::test]
async fn unindexed_content_is_removed_only_inside_the_cache_folder() {
    let rig = limited_to_one_gb();
    let outside = [
        state_dir().join("runner.toml"),
        state_dir().join("workspace/own/x/f"),
        state_dir().join("cache-other/f"),
        PathBuf::from("/w/tree/f"),
    ];
    for path in &outside {
        rig.files.put(path, b"keep");
    }
    index(&rig, "big", 2 * GB, START).await;
    put_stray(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(!rig.files.exists(&stray()).await.unwrap());
    for path in &outside {
        assert!(rig.files.file(path).is_some(), "{path:?}");
    }
}

#[tokio::test]
async fn unindexed_content_is_counted_and_cleaned_but_not_a_cache_in_use() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script("job-1", JobScript::new(vec![StepScript::new(600 * SEC, 0)]));
    let (c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, cached_job("target")).await;
    b.next_job_msg().await.unwrap();
    rig.settle().await;
    let used = cache_dir("target");
    rig.files.put(&used.join("f"), b"in use");
    put_stray(&rig);
    assert_eq!(c.clean_cache(Some(1), false).await.unwrap(), (0, 0));
    assert_eq!(c.clean_cache(None, true).await.unwrap(), (1, 10));
    assert!(rig.files.exists(&stray()).await.unwrap());
    assert_eq!(c.clean_cache(None, false).await.unwrap(), (1, 10));
    assert!(!rig.files.exists(&stray()).await.unwrap());
    assert!(rig.files.file(&used.join("f")).is_some());
}

#[tokio::test]
async fn an_undeletable_directory_does_not_stop_the_sweep() {
    let rig = limited_to_one_gb();
    index(&rig, "big", 2 * GB, START).await;
    let locked = state_dir().join("cache").join("a-locked");
    rig.files.put(&locked.join("f"), b"x");
    rig.files.refuse_removal(&locked);
    put_stray(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(rig.files.is_dir(&locked));
    assert!(!rig.files.exists(&stray()).await.unwrap());
    assert!(indexed(&rig).await.is_empty());
}

async fn after_a_job_with_free_space(free_mb: Option<u64>) -> Rig {
    let mut rig = Rig::new();
    rig.settings.cache_min_free_gb = Some(1);
    rig.files.mkdir(Path::new("/w/tree"));
    if let Some(mb) = free_mb {
        rig.disk.set(Path::new("/"), mb);
    }
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    index(&rig, "unused", 5, START).await;
    put_stray(&rig);
    run_one_job(&b, cached_job("target")).await;
    rig
}

#[tokio::test]
async fn low_free_space_evicts_unused_cache() {
    let rig = after_a_job_with_free_space(Some(100)).await;
    assert!(!rig.files.exists(&cache_dir("unused")).await.unwrap());
    assert!(!rig.files.exists(&stray()).await.unwrap());
    assert!(rig.files.is_dir(&cache_dir("target")));
    assert_eq!(indexed(&rig).await, ["target"]);
}

#[tokio::test]
async fn low_free_space_is_not_assumed_when_enough_is_free_or_unmeasured() {
    for free in [Some(5000), None] {
        let rig = after_a_job_with_free_space(free).await;
        assert!(rig.files.is_dir(&cache_dir("unused")), "{free:?}");
        assert!(rig.files.exists(&stray()).await.unwrap(), "{free:?}");
    }
}

#[tokio::test]
async fn a_disk_failure_cleans_the_cache_before_the_result_is_sent() {
    let mut rig = Rig::new();
    rig.settings.accept_min_free_disk_mb = Some(1000);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100);
    rig.script(
        "job-1",
        JobScript::new(vec![
            StepScript::new(Duration::ZERO, 1).output(b"write: No space left on device\n")
        ]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    index(&rig, "unused", 5, START).await;
    b.assign("job-1", 1, job(0, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.reason, Some(ReasonCode::DiskInsufficient));
    assert!(!rig.files.exists(&cache_dir("unused")).await.unwrap());
    assert!(indexed(&rig).await.is_empty());
}

struct FreeWhileThere {
    files: MemoryFiles,
    watched: PathBuf,
}

impl DiskSpace for FreeWhileThere {
    fn free_mb(&self, _path: &Path) -> Option<u64> {
        Some(if self.files.is_dir(&self.watched) {
            100
        } else {
            5000
        })
    }
}

#[tokio::test]
async fn low_free_space_eviction_stops_once_enough_is_free() {
    let mut rig = Rig::new();
    rig.settings.cache_min_free_gb = Some(1);
    rig.files.mkdir(Path::new("/w/tree"));
    index(&rig, "older", 5, START - 2 * DAY).await;
    index(&rig, "newer", 5, START - DAY).await;
    let mut deps = rig.deps();
    deps.disk = std::sync::Arc::new(FreeWhileThere {
        files: rig.files.clone(),
        watched: cache_dir("older"),
    });
    let _h = tokio::spawn(lr_runner::RunnerAgent::new(deps).run());
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert_eq!(indexed(&rig).await, ["newer"]);
}

#[tokio::test]
async fn a_linked_cache_folder_keeps_its_unindexed_content() {
    let rig = limited_to_one_gb();
    rig.files.link(&state_dir().join("cache"));
    index(&rig, "big", 2 * GB, START).await;
    put_stray(&rig);
    let (c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(rig.files.exists(&stray()).await.unwrap());
    assert!(!rig.files.exists(&cache_dir("big")).await.unwrap());
    assert!(indexed(&rig).await.is_empty());
    assert_eq!(c.clean_cache(None, false).await.unwrap(), (0, 0));
    assert!(rig.files.exists(&stray()).await.unwrap());
    assert!(rig.logs_text().contains("cache folder is a link"));
}

async fn foreign_entries(rig: &Rig) -> Vec<PathBuf> {
    let root = state_dir().join("cache");
    rig.files.link(&root.join("linked"));
    let paths = [
        PathBuf::from("/old-root/cache/c/p/n"),
        root.join("x").join("..").join("..").join("workspace"),
        root.join("linked").join("p").join("n"),
        root.clone(),
    ];
    for (i, path) in paths.iter().enumerate() {
        rig.files.put(&path.join("f"), b"keep");
        rig.store
            .upsert_cache(CacheEntry {
                key: key(&format!("foreign-{i}")),
                path: path.display().to_string(),
                bytes: 4,
                last_used: Timestamp(START - 15 * DAY),
            })
            .await
            .unwrap();
    }
    paths.iter().map(|p| p.join("f")).collect()
}

#[tokio::test]
async fn an_entry_not_inside_the_cache_folder_is_forgotten_and_its_files_stay() {
    let mut rig = Rig::new();
    rig.settings.cache = Retention {
        max_size_gb: None,
        retention_days: Some(14),
    };
    let files = foreign_entries(&rig).await;
    let (_c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.settle().await;
    assert!(indexed(&rig).await.is_empty());
    for path in &files {
        assert!(rig.files.file(path).is_some(), "{path:?}");
    }
    assert!(rig.logs_text().contains("cache entry forgotten"));
}

#[tokio::test]
async fn cache_clean_forgets_an_entry_not_inside_the_cache_folder() {
    let rig = Rig::new();
    let (c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.settle().await;
    let files = foreign_entries(&rig).await;
    assert_eq!(c.clean_cache(Some(1), true).await.unwrap(), (0, 0));
    assert_eq!(c.clean_cache(Some(1), false).await.unwrap(), (0, 0));
    assert!(indexed(&rig).await.is_empty());
    for path in &files {
        assert!(rig.files.file(path).is_some(), "{path:?}");
    }
}

#[tokio::test]
async fn empty_unindexed_leftovers_are_counted_and_removed() {
    let rig = Rig::new();
    let (c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.settle().await;
    let dir = state_dir().join("cache").join("empty");
    let note = state_dir().join("cache").join("note");
    rig.files.mkdir(&dir);
    rig.files.put(&note, b"");
    assert_eq!(c.clean_cache(None, true).await.unwrap(), (2, 0));
    assert_eq!(c.clean_cache(None, false).await.unwrap(), (2, 0));
    assert!(!rig.files.exists(&dir).await.unwrap());
    assert!(!rig.files.exists(&note).await.unwrap());
}

#[tokio::test]
async fn a_stale_entry_that_cannot_be_removed_still_counts_against_the_limit() {
    let mut rig = limited_to_one_gb();
    rig.settings.cache.retention_days = Some(14);
    index(&rig, "stale", 2 * GB, START - 15 * DAY).await;
    rig.files.refuse_removal(&cache_dir("stale"));
    index(&rig, "fresh", 5, START).await;
    put_stray(&rig);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    run_one_job(&b, job(0, 0)).await;
    assert!(!rig.files.exists(&stray()).await.unwrap());
    assert_eq!(indexed(&rig).await, ["stale"]);
}

#[tokio::test]
async fn a_foreign_entry_that_cannot_be_forgotten_still_counts_against_the_limit() {
    let rig = limited_to_one_gb();
    rig.store
        .upsert_cache(CacheEntry {
            key: key("foreign"),
            path: "/old-root/cache/c/p/n".into(),
            bytes: 2 * GB,
            last_used: Timestamp(START - DAY),
        })
        .await
        .unwrap();
    index(&rig, "mine", GB, START).await;
    rig.fail_remove_cache
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (_c, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.settle().await;
    assert!(!rig.files.exists(&cache_dir("mine")).await.unwrap());
}

async fn after_a_job_with_a_separate_cache_volume(job_mb: u64, cache_mb: u64) -> Rig {
    let mut rig = Rig::new();
    rig.settings.cache_min_free_gb = Some(1);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), job_mb);
    rig.disk.set(&state_dir().join("cache"), cache_mb);
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    index(&rig, "unused", 5, START).await;
    run_one_job(&b, cached_job("target")).await;
    rig
}

#[tokio::test]
async fn low_free_space_is_measured_on_the_volume_of_the_cache_folder() {
    let rig = after_a_job_with_a_separate_cache_volume(5000, 100).await;
    assert!(!rig.files.exists(&cache_dir("unused")).await.unwrap());
}

#[tokio::test]
async fn a_full_job_volume_does_not_evict_the_cache_of_another_volume() {
    let rig = after_a_job_with_a_separate_cache_volume(100, 5000).await;
    assert!(rig.files.is_dir(&cache_dir("unused")));
}

#[tokio::test]
async fn a_disk_failure_on_the_job_volume_keeps_the_cache_of_another_volume() {
    let mut rig = Rig::new();
    rig.settings.accept_min_free_disk_mb = Some(10_000);
    rig.files.mkdir(Path::new("/w/tree"));
    rig.disk.set(Path::new("/"), 100);
    rig.disk.set(&state_dir().join("cache"), 5000);
    rig.script(
        "job-1",
        JobScript::new(vec![
            StepScript::new(Duration::ZERO, 1).output(b"write: No space left on device\n")
        ]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    index(&rig, "unused", 5, START).await;
    b.assign("job-1", 1, job(0, 0)).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.reason, Some(ReasonCode::DiskInsufficient));
    assert!(rig.files.is_dir(&cache_dir("unused")));
}

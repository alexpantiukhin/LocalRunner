mod common;

use common::*;
use lr_abstractions::fakes::{JobScript, StepScript};
use lr_abstractions::{CacheEntry, CacheKey, RunnerStore};
use lr_core::{cache_env_var, JobState, Timestamp};
use lr_proto::{ReasonCode, RunnerToBroker, SHARED_CACHE_CLIENT};
use lr_runner::{plan_sweep, CacheLayout, Retention};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

const DAY: u64 = 86_400_000;
const GB: u64 = 1024 * 1024 * 1024;

fn env_of(spec: &lr_abstractions::JobSpec) -> Vec<(String, String)> {
    spec.env.clone()
}

#[tokio::test]
async fn job_environment_is_built_from_scratch() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    b.until_result().await;
    let env = env_of(&rig.process.runs()[0]);
    let names: BTreeSet<&str> = env.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "PATH",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LOCALRUNNER_JOB_ID"
        ])
    );
    assert!(env.contains(&("PATH".into(), "/usr/bin:/bin".into())));
    assert!(env.contains(&("LOCALRUNNER_JOB_ID".into(), "job-1".into())));
    let temp = |n: &str| env.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    assert!(temp("TEMP").unwrap().ends_with("lr-job-1"));
    assert_eq!(temp("TEMP"), temp("TMP"));
    assert_eq!(temp("TEMP"), temp("TMPDIR"));
}

#[tokio::test]
async fn variables_of_the_job_env_section_reach_the_job_and_may_replace_home() {
    let mut rig = Rig::new();
    rig.settings
        .job_env
        .insert("JAVA_HOME".into(), "/jdk".into());
    rig.settings
        .job_env
        .insert("HOME".into(), "/data/home".into());
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    b.until_result().await;
    let env = env_of(&rig.process.runs()[0]);
    assert!(
        env.contains(&("JAVA_HOME".into(), "/jdk".into())),
        "{env:?}"
    );
    assert!(
        env.contains(&("HOME".into(), "/data/home".into())),
        "{env:?}"
    );
    assert!(
        !env.contains(&("HOME".into(), "/home/runner".into())),
        "{env:?}"
    );
    assert!(env.contains(&("PATH".into(), "/usr/bin:/bin".into())));
}

#[tokio::test]
async fn variables_of_the_job_env_section_reach_every_phase_of_the_job() {
    let mut rig = Rig::new();
    rig.settings
        .job_env
        .insert("GIT_CONFIG_COUNT".into(), "1".into());
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign("job-1", 1, own_spec(vec![step("b", "make", 60)], 60))
        .await;
    b.until_result().await;
    let runs = rig.process.runs();
    assert!(!runs.is_empty());
    for run in &runs {
        assert!(
            env_of(run).contains(&("GIT_CONFIG_COUNT".into(), "1".into())),
            "{:?}",
            run.steps
                .iter()
                .map(|s| s.spec.command.clone())
                .collect::<Vec<_>>()
        );
    }
}

async fn homes_of(job_env_home: Option<&str>, job_home: bool) -> Vec<(String, String)> {
    let mut rig = Rig::new();
    rig.settings.job_home = job_home;
    if let Some(h) = job_env_home {
        rig.settings.job_env.insert("HOME".into(), h.into());
    }
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    b.until_result().await;
    env_of(&rig.process.runs()[0])
}

fn var(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

#[tokio::test]
async fn job_home_gives_each_job_a_home_inside_its_private_directory() {
    let env = homes_of(None, true).await;
    let temp = var(&env, "TEMP").unwrap();
    let home = var(&env, "HOME").unwrap();
    assert!(home.starts_with(&temp) && home.ends_with("home"), "{env:?}");
    assert_eq!(var(&env, "USERPROFILE"), Some(home));
}

#[tokio::test]
async fn without_job_home_the_home_is_left_as_it_was() {
    let env = homes_of(None, false).await;
    assert_eq!(var(&env, "HOME").as_deref(), Some("/home/runner"));
    assert_eq!(var(&env, "USERPROFILE"), None);
}

#[tokio::test]
async fn job_env_home_still_wins_over_job_home() {
    let env = homes_of(Some("/data/home"), true).await;
    assert_eq!(var(&env, "HOME").as_deref(), Some("/data/home"));
}

#[tokio::test]
async fn secrets_reach_only_the_steps_that_requested_them() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    rig.secrets.insert("signing_key", "s3cr3t-value");
    rig.secrets.insert("registry_auth", "tok-123");
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0).output(b"done\n")]),
    );
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut publish = step("publish", "sign", 60);
    publish.secrets = vec!["signing_key".into()];
    let mut spec = worktree_spec("/w/tree", vec![step("build", "make", 60), publish], 60);
    spec.secrets = vec!["signing_key".into(), "registry_auth".into()];
    b.assign("job-1", 1, spec).await;
    assert_eq!(result_of(&b.until_result().await).state, JobState::Passed);
    let run = &rig.process.runs()[0];
    let names = |i: usize| -> Vec<String> {
        run.steps[i]
            .secrets
            .iter()
            .map(|(n, _)| n.clone())
            .collect()
    };
    assert_eq!(names(0), vec!["REGISTRY_AUTH".to_string()]);
    assert_eq!(
        names(1),
        vec!["SIGNING_KEY".to_string(), "REGISTRY_AUTH".to_string()]
    );
    assert_eq!(run.steps[1].secrets[0].1.expose(), "s3cr3t-value");
    assert!(run
        .env
        .iter()
        .all(|(_, v)| v != "s3cr3t-value" && v != "tok-123"));
    let logs = rig.logs_text();
    assert!(!logs.contains("s3cr3t-value") && !logs.contains("tok-123"));
}

#[tokio::test]
async fn unavailable_secret_ends_the_job_with_secret_missing() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 60)], 60);
    spec.secrets = vec!["signing_key".into()];
    b.assign("job-1", 1, spec).await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(r.reason, Some(ReasonCode::SecretMissing));
    assert_eq!(r.detail.as_deref(), Some("secret not found: signing_key"));
    assert!(
        rig.process.runs().is_empty(),
        "never run without the secret"
    );
    let logs = rig.logs_text();
    assert!(
        logs.contains("missing") && logs.contains("signing_key"),
        "the log names the secret that is missing: {logs}"
    );
}

#[tokio::test]
async fn named_cache_is_a_persistent_directory_passed_by_variable() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 60)], 60);
    spec.requirements.cache = vec!["deps".into()];
    b.assign("job-1", 1, spec).await;
    b.until_result().await;
    let key = CacheKey {
        client: "client-1".into(),
        project: "acme/app".into(),
        name: "deps".into(),
    };
    let path = CacheLayout::new(state_dir()).path(&key);
    assert!(path.starts_with(state_dir().join("cache")));
    let env = env_of(&rig.process.runs()[0]);
    assert!(env.contains(&(cache_env_var("deps"), path.display().to_string())));
    assert_eq!(cache_env_var("deps"), "LOCALRUNNER_CACHE_DEPS");
    assert!(rig.files.is_dir(&path));
    rig.settle().await;
    let entries = rig.store.cache_entries().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key, key);
    assert_eq!(entries[0].last_used, Timestamp(START));
}

#[tokio::test]
async fn caches_of_two_clients_never_share_a_directory() {
    let l = CacheLayout::new(state_dir());
    let k = |client: &str| CacheKey {
        client: client.into(),
        project: "acme/app".into(),
        name: "deps".into(),
    };
    assert_ne!(l.path(&k("client-1")), l.path(&k("client-2")));
}

async fn cache_path_of(client: &str, project: &str, cache_client: Option<&str>) -> String {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 60)], 60);
    spec.client = client.into();
    spec.project = project.into();
    spec.cache_client = cache_client.map(str::to_string);
    spec.requirements.cache = vec!["deps".into()];
    b.assign("job-1", 1, spec).await;
    b.until_result().await;
    let env = env_of(&rig.process.runs()[0]);
    env.into_iter()
        .find(|(n, _)| *n == cache_env_var("deps"))
        .map(|(_, v)| v)
        .expect("cache variable")
}

#[tokio::test]
async fn project_shared_cache_is_one_directory_for_two_clients() {
    let shared = Some(SHARED_CACHE_CLIENT);
    let first = cache_path_of("client-1", "acme/app", shared).await;
    assert_eq!(first, cache_path_of("client-2", "acme/app", shared).await);
    assert_ne!(first, cache_path_of("client-2", "acme/other", shared).await);
    assert_ne!(first, cache_path_of("client-1", "acme/app", None).await);
    assert_ne!(
        cache_path_of("client-1", "acme/app", None).await,
        cache_path_of("client-2", "acme/app", None).await
    );
}

#[tokio::test]
async fn runner_reports_cache_limit_and_fill() {
    let mut rig = Rig::new();
    rig.settings.cache = Retention {
        max_size_gb: Some(40),
        retention_days: Some(14),
    };
    let key = CacheKey {
        client: "c".into(),
        project: "p".into(),
        name: "n".into(),
    };
    let path = CacheLayout::new(state_dir()).path(&key);
    rig.files
        .put(&path.join("blob"), &vec![0u8; 3 * 1024 * 1024]);
    rig.store
        .upsert_cache(CacheEntry {
            key,
            path: path.display().to_string(),
            bytes: 3 * 1024 * 1024,
            last_used: Timestamp(START),
        })
        .await
        .unwrap();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let caps = b.hello.capabilities.clone().unwrap();
    assert_eq!(caps.cache_max_mb, Some(40 * 1024));
    assert_eq!(caps.cache_used_mb, Some(3));
}

#[tokio::test]
async fn cache_fill_is_reported_after_a_job() {
    let rig = Rig::new();
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let mut spec = worktree_spec("/w/tree", vec![step("b", "make", 60)], 60);
    spec.requirements.cache = vec!["deps".into()];
    b.assign("job-1", 1, spec).await;
    b.until_result().await;
    let m = b
        .until(|m| matches!(m, RunnerToBroker::CapabilitiesUpdate(_)))
        .await;
    let RunnerToBroker::CapabilitiesUpdate(u) = m else {
        unreachable!()
    };
    assert_eq!(u.capabilities.cache_used_mb, Some(0));
}

fn entry(name: &str, bytes: u64, last_used: u64) -> CacheEntry {
    CacheEntry {
        key: CacheKey {
            client: "c".into(),
            project: "p".into(),
            name: name.into(),
        },
        path: state_dir().join("cache").join(name).display().to_string(),
        bytes,
        last_used: Timestamp(last_used),
    }
}

#[test]
fn sweep_drops_entries_unused_longer_than_retention() {
    let now = 100 * DAY;
    let entries = vec![
        entry("old", 1, now - 15 * DAY),
        entry("fresh", 1, now - 13 * DAY),
    ];
    let r = Retention {
        max_size_gb: None,
        retention_days: Some(14),
    };
    let doomed = plan_sweep(&entries, Timestamp(now), &r, &[]);
    assert_eq!(
        doomed.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(),
        ["old"]
    );
}

#[test]
fn sweep_evicts_least_recently_used_down_to_the_limit() {
    let now = 100 * DAY;
    let entries = vec![
        entry("a", GB, now - 3 * DAY),
        entry("b", GB, now - 2 * DAY),
        entry("c", GB, now - DAY),
    ];
    let r = Retention {
        max_size_gb: Some(2),
        retention_days: None,
    };
    let doomed = plan_sweep(&entries, Timestamp(now), &r, &[]);
    assert_eq!(
        doomed.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(),
        ["a"]
    );
}

#[test]
fn sweep_never_removes_a_cache_in_use() {
    let now = 100 * DAY;
    let entries = vec![entry("a", 3 * GB, now - 30 * DAY), entry("b", GB, now)];
    let r = Retention {
        max_size_gb: Some(1),
        retention_days: Some(14),
    };
    let in_use = [entries[0].key.clone()];
    let doomed = plan_sweep(&entries, Timestamp(now), &r, &in_use);
    assert_eq!(
        doomed.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(),
        ["b"]
    );
}

#[tokio::test]
async fn stale_cache_is_removed_before_a_job() {
    let mut rig = Rig::new();
    rig.settings.cache = Retention {
        max_size_gb: None,
        retention_days: Some(14),
    };
    rig.files.mkdir(Path::new("/w/tree"));
    let old = entry("old", 5, START - 15 * DAY);
    rig.files.put(&Path::new(&old.path).join("f"), b"12345");
    rig.store.upsert_cache(old.clone()).await.unwrap();
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    b.until_result().await;
    assert!(rig.store.cache_entries().await.unwrap().is_empty());
    assert!(!rig.files.is_dir(Path::new(&old.path)));
}

#[tokio::test]
async fn idle_runner_sweeps_the_cache_every_hour() {
    let mut rig = Rig::new();
    rig.settings.cache = Retention {
        max_size_gb: None,
        retention_days: Some(14),
    };
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    let old = entry("old", 5, START - 15 * DAY);
    rig.store.upsert_cache(old.clone()).await.unwrap();
    for _ in 0..3599 {
        rig.clock.advance(Duration::from_secs(1));
    }
    rig.settle().await;
    assert_eq!(rig.store.cache_entries().await.unwrap().len(), 1);
    rig.advance(Duration::from_secs(1)).await;
    assert!(rig.store.cache_entries().await.unwrap().is_empty());
    drop(b);
}

#[tokio::test]
async fn runner_without_env_path_refuses_the_job_instead_of_running_it_without_path() {
    let mut rig = Rig::new();
    rig.settings.path = None;
    rig.files.mkdir(Path::new("/w/tree"));
    let (_c, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    let r = result_of(&b.until_result().await);
    assert_eq!(r.state, JobState::Failed);
    assert_eq!(
        r.detail.as_deref(),
        Some("runner.toml has no [env] path, so the job would get no PATH; set [env] path (spec 13.4)")
    );
    assert!(rig.process.runs().is_empty());
}

async fn within<T>(what: &str, fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut)
        .await
        .unwrap_or_else(|_| panic!("stuck at: {what}"))
}

#[tokio::test]
async fn a_running_job_keeps_the_settings_it_started_with() {
    let mut rig = Rig::new();
    rig.settings.job_env.insert("MODE".into(), "old".into());
    rig.files.mkdir(Path::new("/w/tree"));
    rig.script(
        "job-1",
        JobScript::new(vec![StepScript::new(Duration::from_secs(5), 0)]),
    );
    rig.script(
        "job-2",
        JobScript::new(vec![StepScript::new(Duration::ZERO, 0)]),
    );
    let (control, _h) = rig.start();
    let b = within("accept", Broker::accept(&rig)).await;
    b.assign(
        "job-1",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    within("job-1 started", b.next_job_msg()).await.unwrap();
    let mut next = rig.settings.clone();
    next.job_env.insert("MODE".into(), "new".into());
    control.apply_settings(next);
    rig.advance(Duration::from_secs(5)).await;
    within("job-1 result", b.until_result()).await;
    b.assign(
        "job-2",
        1,
        worktree_spec("/w/tree", vec![step("b", "make", 60)], 60),
    )
    .await;
    within("job-2 result", b.until_result()).await;
    let runs = rig.process.runs();
    let mode = |i: usize| env_of(&runs[i]).into_iter().find(|(k, _)| k == "MODE");
    assert_eq!(mode(0), Some(("MODE".into(), "old".into())));
    assert_eq!(mode(1), Some(("MODE".into(), "new".into())));
}

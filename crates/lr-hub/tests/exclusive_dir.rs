mod common;

use common::broker::{OnOrder, Script};
use common::*;
use lr_core::Zone;
use lr_proto::{CliReply, CliRequest, SubmitRequest};

const PROFILE: &str = "one-at-a-time";
const WARNING: &str = "warning: broker local is older than the profile key `exclusive_dir`";

fn from_dir(profile: &str, dir: &str) -> SubmitRequest {
    let mut req = submit(profile, None);
    req.identity.cwd = repo_root().join(dir);
    req
}

fn warned(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w.starts_with(WARNING))
}

#[tokio::test]
async fn the_key_of_the_directory_is_the_worktree_root_not_the_current_directory() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    for dir in ["crates", "docs"] {
        cli.submit(from_dir(PROFILE, dir)).await;
    }
    cli.submit(from_dir("local-only", "docs")).await;
    until(&local, "orders sent", || local.orders().len() == 3).await;
    let keys: Vec<Option<String>> = local
        .orders()
        .iter()
        .map(|o| o.spec.requirements.exclusive_dir.clone())
        .collect();
    assert!(keys[0].is_some(), "{keys:?}");
    assert_eq!(keys[0], keys[1]);
    assert_eq!(keys[2], None);
}

#[cfg(windows)]
#[tokio::test]
async fn one_directory_written_in_two_ways_has_one_key() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    let profiles = std::path::Path::new("c:/Work/Repo/.localrunner").join("profiles.toml");
    rig.files.put(&profiles, PROFILES.as_bytes());
    rig.start();
    let cli = rig.cli().await;
    cli.submit(submit(PROFILE, None)).await;
    let mut other = submit(PROFILE, None);
    other.identity.worktree_root = Some("c:/Work/Repo".into());
    cli.submit(other).await;
    until(&local, "orders sent", || local.orders().len() == 2).await;
    let key = |i: usize| local.orders()[i].spec.requirements.exclusive_dir.clone();
    assert_eq!(key(0), key(1));
}

#[tokio::test]
async fn a_submit_to_an_older_broker_warns_that_the_directory_is_not_held() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner().without_exclusive_dir());
    rig.start();
    let cli = rig.cli().await;
    let mut req = submit(PROFILE, None);
    req.intake_wait_s = Some(5);
    cli.send(CliRequest::Submit(req)).await;
    let CliReply::Submitted { job, warnings } = cli.reply().await else {
        panic!("the order is taken")
    };
    assert!(warned(&warnings), "{warnings:?}");
    assert_eq!(local.orders().len(), 1);
    let log = String::from_utf8(rig.store.file(&log_path(&job)).unwrap()).unwrap();
    assert!(log.contains(WARNING), "{log}");
}

#[tokio::test]
async fn a_follower_of_an_order_at_an_older_broker_reads_the_warning() {
    let mut rig = Rig::new();
    let local = rig.local_broker(
        Script::local_runner()
            .without_exclusive_dir()
            .on_order(OnOrder::Silent),
    );
    rig.start();
    let cli = rig.cli().await;
    let mut req = submit(PROFILE, None);
    req.wait = true;
    let job = cli.submit(req).await;
    until(&local, "order sent", || local.orders().len() == 1).await;
    match cli.reply().await {
        CliReply::Output { job: of, text } => {
            assert_eq!(of, job);
            assert!(text.contains(WARNING), "{text}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn only_an_order_with_the_key_at_an_older_broker_of_this_machine_is_warned_about() {
    for (profile, old, expected) in [
        (PROFILE, true, true),
        (PROFILE, false, false),
        ("local-only", true, false),
    ] {
        let mut rig = Rig::new();
        let script = Script::local_runner();
        let script = if old {
            script.without_exclusive_dir()
        } else {
            script
        };
        let _local = rig.local_broker(script);
        rig.start();
        let mut req = submit(profile, None);
        req.dry_run = true;
        let cli = rig.cli().await;
        cli.send(CliRequest::Submit(req)).await;
        let CliReply::DryRun { warnings, .. } = cli.reply().await else {
            panic!("a dry run")
        };
        assert_eq!(warned(&warnings), expected, "{profile} {old}: {warnings:?}");
    }
}

#[tokio::test]
async fn an_older_broker_of_another_machine_is_warned_about_only_for_a_shared_directory() {
    for (runners, expected) in [(Zone::Lan, false), (Zone::Shared, true)] {
        let warnings = submitted_to_an_older_far_broker(runners).await;
        let text = "warning: broker far is older than the profile key";
        let found = warnings.iter().any(|w| w.starts_with(text));
        assert_eq!(found, expected, "{runners}: {warnings:?}");
    }
}

async fn submitted_to_an_older_far_broker(runners: Zone) -> Vec<String> {
    let mut rig = Rig::new();
    let profiles = repo_root().join(".localrunner").join("profiles.toml");
    let text = PROFILES.replacen(
        "[profile.remote]\n",
        "[profile.remote]\nexclusive_dir = true\n",
        1,
    );
    rig.files.put(&profiles, text.as_bytes());
    let _far = rig.broker(
        "far",
        Zone::Lan,
        Script::linux(runners).without_exclusive_dir(),
    );
    rig.join("far").await;
    rig.start();
    let cli = rig.cli().await;
    let mut req = submit("remote", None);
    req.intake_wait_s = Some(5);
    cli.send(CliRequest::Submit(req)).await;
    match cli.reply().await {
        CliReply::Submitted { warnings, .. } => warnings,
        other => panic!("{other:?}"),
    }
}

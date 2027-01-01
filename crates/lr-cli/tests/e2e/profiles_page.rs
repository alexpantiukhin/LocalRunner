use crate::common::{self, TempDir};
use crate::support::*;
use lr_abstractions::{DataError, DataSource, ProfileEdit};
use lr_cli::commands::{args::ProfileAction, profile_cmd};
use lr_cli::dashboard::HubSource;
use lr_cli::paths::Layout;
use lr_cli::roles::{start_broker, start_hub, start_runners};
use serde_json::Value;
use std::path::Path;

const PROFILES: &str = r#"
[profile.quick]
zones = ["local"]
command = "echo hi"
timeout_s = 60
mem_mb = 64
cpu = 1

[profile.stranded]
zones = ["local"]
command = "echo hi"
timeout_s = 60
mem_mb = 64
cpu = 1
tags = ["nowhere"]
"#;

fn row<'a>(page: &'a Value, name: &str) -> &'a Value {
    page["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("no rows: {page}"))
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no {name}: {page}"))
}

fn change(page: &Value, key: &str, value: Option<&str>) -> ProfileEdit {
    ProfileEdit {
        project: page["project"].as_str().unwrap().into(),
        profile: "quick".into(),
        key: key.into(),
        value: value.map(str::to_string),
    }
}

fn set_mem(page: &Value, value: Option<u64>) -> ProfileEdit {
    let value = value.map(|v| v.to_string());
    change(page, "mem_mb", value.as_deref())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_profiles_of_a_seen_project_are_listed_with_their_fit_and_changed() {
    let dir = TempDir::new("e2e-profiles");
    let main = layout(&dir, "main", "");
    add_runner(&main, "r1");
    let repo = repo(&dir, PROFILES);
    let broker = start_broker(&main, false).await.expect("broker starts");
    let hub = start_hub(&main, false).await.expect("hub starts");
    let runner = start_runners(&main, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    runner_online(&main, "r1").await;
    let (client, job) = submit(&main, &repo, "quick", None).await;
    until_exit(client, &job, HANG).await;

    let source = HubSource::new(main.clone());
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(page["projects"].as_array().unwrap().len(), 1, "{page}");
    let project = page["project"].as_str().unwrap();
    let quick = source.profile_fits(project, "quick").await.expect("fits");
    let quick = quick.fits.expect("the broker answers");
    assert!(quick[0].fit.fits, "{quick:?}");
    let stranded = source
        .profile_fits(project, "stranded")
        .await
        .expect("fits");
    let stranded = stranded.fits.expect("the broker answers");
    assert!(!stranded[0].fit.fits, "{stranded:?}");
    assert!(
        stranded[0].fit.reasons[0].contains("nowhere"),
        "{stranded:?}"
    );

    until_hub(&main, "the run of the profile", || async {
        let runs = source.profile_runs(project, "quick", 0, None).await.ok()?;
        let told = |j: &lr_proto::DashboardJob| j.detail.summary.job == job;
        (runs.jobs.len() == 1 && told(&runs.jobs[0])).then_some(())
    })
    .await;
    until_hub(&main, "that the other profile has no run", || async {
        let runs = source.profile_runs(project, "stranded", 0, None).await;
        let page = runs.ok()?.history_page?;
        (page.total == 0 && !page.partial).then_some(())
    })
    .await;

    let folder = repo.display().to_string();
    let listed = lr_cli::commands::profile_cmd::listing(&main, Some(&folder), false)
        .await
        .expect("listing");
    let of = |name: &str| {
        listed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("no {name}: {listed}"))
            .clone()
    };
    assert_eq!(of("quick")["fits"]["ok"], true, "{listed}");
    assert_eq!(of("stranded")["fits"]["ok"], false, "{listed}");

    source
        .set_profile_value(set_mem(&page, Some(32)))
        .await
        .expect("set");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(row(&page, "quick")["mem_mb"]["value"], 32, "{page}");
    assert_eq!(row(&page, "quick")["mem_mb"]["hub"], true, "{page}");

    source
        .set_profile_value(set_mem(&page, None))
        .await
        .expect("reset");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(row(&page, "quick")["mem_mb"]["value"], 64, "{page}");
    assert_eq!(
        row(&page, "quick")["commands"][0]["steps"][0]["command"],
        "echo hi",
        "{page}"
    );

    source
        .set_profile_value(set_mem(&page, Some(32)))
        .await
        .expect("set");
    std::fs::remove_dir_all(&repo).unwrap();
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(page["root"], Value::Null, "{page}");
    assert_eq!(row(&page, "quick")["mem_mb"]["value"], 32, "{page}");

    runner.stopped().await;
    hub.stopped().await;
    broker.stopped().await;
}

/// `profile list` of the project in `folder`, which the hub remembers.
async fn called_from(layout: &Layout, folder: &Path) {
    let action = ProfileAction::List {
        project: Some(folder.display().to_string()),
        repo_only: false,
        json: true,
        filter: Default::default(),
    };
    assert_eq!(profile_cmd::run(layout, action).await, Ok(0));
}

fn names(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    list.iter().map(|r| r["name"].as_str().unwrap()).collect()
}

const DRAFT: &str = r#"
[profile.draft]
zones = ["local"]
command = "echo draft"
timeout_s = 60
mem_mb = 64
cpu = 1
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_page_reads_the_main_folder_after_a_call_from_a_worktree() {
    let dir = TempDir::new("e2e-profiles-main");
    let main = layout(&dir, "main", "");
    let repo = repo(&dir, PROFILES);
    let tree = dir.path().join("tree");
    let tree_arg = tree.display().to_string();
    common::git(&repo, &["worktree", "add", "-q", "--detach", &tree_arg]);
    std::fs::write(tree.join(".localrunner").join("profiles.toml"), DRAFT).unwrap();
    let root = common::session(LABEL, None, &repo)
        .unwrap()
        .repo_root
        .unwrap();
    let broker = start_broker(&main, false).await.expect("broker starts");
    let hub = start_hub(&main, false).await.expect("hub starts");
    until_hub(&main, "the broker is available", || broker_available(&main)).await;

    called_from(&main, &tree).await;

    let page = HubSource::new(main.clone())
        .profiles(None)
        .await
        .expect("profiles");
    assert_eq!(names(&page["rows"]), ["quick", "stranded"], "{page}");
    assert_eq!(
        page["caption"],
        format!(
            "Profiles are read from the main folder: {} (worktrees are not shown)",
            root.display()
        ),
        "{page}"
    );
    let listed = profile_cmd::listing(&main, Some(&tree_arg), false)
        .await
        .expect("listing");
    assert_eq!(names(&listed["profiles"]), ["draft"], "{listed}");

    std::fs::remove_dir_all(repo.join(".localrunner")).unwrap();
    let page = HubSource::new(main.clone())
        .profiles(None)
        .await
        .expect("profiles");
    assert_eq!(names(&page["rows"]), Vec::<&str>::new(), "{page}");
    let caption = page["caption"].as_str().unwrap_or_default();
    assert!(
        caption.starts_with("No .localrunner/profiles.toml in the main folder: "),
        "{page}"
    );

    hub.stopped().await;
    broker.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_git_the_page_names_the_folder_of_the_profiles_file() {
    let dir = TempDir::new("e2e-profiles-plain");
    let main = layout(&dir, "main", "");
    let folder = dir.path().join("plain");
    std::fs::create_dir_all(folder.join(".localrunner")).unwrap();
    std::fs::write(folder.join(".localrunner").join("profiles.toml"), DRAFT).unwrap();
    let broker = start_broker(&main, false).await.expect("broker starts");
    let hub = start_hub(&main, false).await.expect("hub starts");
    until_hub(&main, "the broker is available", || broker_available(&main)).await;

    called_from(&main, &folder).await;

    let page = HubSource::new(main.clone())
        .profiles(None)
        .await
        .expect("profiles");
    assert_eq!(names(&page["rows"]), ["draft"], "{page}");
    assert_eq!(
        page["caption"],
        format!("Profiles are read from the folder: {}", folder.display()),
        "{page}"
    );

    hub.stopped().await;
    broker.stopped().await;
}

async fn cli(layout: &Layout, cwd: &Path, args: &[&str]) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("the binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_project_is_gone_with_its_values_until_the_next_call_from_it() {
    let dir = TempDir::new("e2e-profiles-forget");
    let main = layout(&dir, "main", "");
    let repo = repo(&dir, PROFILES);
    common::git(
        &repo,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let broker = start_broker(&main, false).await.expect("broker starts");
    let hub = start_hub(&main, false).await.expect("hub starts");
    until_hub(&main, "the broker is available", || broker_available(&main)).await;
    let source = HubSource::new(main.clone());

    let (ok, text) = cli(&main, &repo, &["profile", "set", "quick", "--mem", "32"]).await;
    assert!(ok, "{text}");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(page["project"], "o/r", "{page}");
    let question = page["forget"].as_str().unwrap_or_default();
    assert!(
        question.contains("o/r") && question.contains("quick (mem_mb 32)"),
        "{page}"
    );

    let forget = ["profile", "forget", "--project", "o/r"];
    let (ok, text) = cli(&main, &repo, &forget).await;
    assert!(!ok && text.contains("confirm with --yes"), "{text}");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(row(&page, "quick")["mem_mb"]["value"], 32, "{page}");

    let folder = repo.display().to_string();
    let by_folder = ["profile", "forget", "--project", &folder, "--yes"];
    let (ok, text) = cli(&main, &repo, &by_folder).await;
    assert!(ok, "{text}");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(page["projects"].as_array().unwrap().len(), 0, "{page}");

    called_from(&main, &repo).await;
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(row(&page, "quick")["mem_mb"]["value"], 64, "{page}");

    source.forget_project("o/r").await.expect("forgotten");
    let page = source.profiles(None).await.expect("profiles");
    assert_eq!(page["projects"].as_array().unwrap().len(), 0, "{page}");
    assert!(repo.join(".localrunner").join("profiles.toml").is_file());

    hub.stopped().await;
    broker.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_runners_of_a_profile_show_the_values_a_formula_gives_each() {
    let dir = TempDir::new("e2e-profile-speed");
    let main = layout(&dir, "main", "");
    add_runner(&main, "r1");
    let repo = repo(&dir, PROFILES);
    let broker = start_broker(&main, false).await.expect("broker starts");
    let hub = start_hub(&main, false).await.expect("hub starts");
    let runner = start_runners(&main, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    runner_online(&main, "r1").await;
    let (client, job) = submit(&main, &repo, "quick", None).await;
    until_exit(client, &job, HANG).await;

    let source = HubSource::new(main.clone());
    let page = source.profiles(None).await.expect("profiles");
    let project = page["project"].as_str().unwrap();

    let refused = source
        .set_profile_value(change(&page, "timeout_s", Some("600 / sped")))
        .await;
    let Err(DataError::Refused(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(why.contains("unknown name `sped`"), "{why}");

    source
        .set_profile_value(change(&page, "timeout_s", Some("200 + 400 / speed")))
        .await
        .expect("set");
    let page = source.profiles(None).await.expect("profiles");
    let cell = &row(&page, "quick")["timeout_s"];
    assert_eq!(cell["value"], 600, "{page}");
    assert_eq!(cell["formula"], "200 + 400 / speed", "{page}");

    for (speed, timeout_s) in [(0.5, 1000), (2.0, 400)] {
        lr_cli::speed_store::set(&main.root, "local:r1", Some(speed)).unwrap();
        let told = source.profile_fits(project, "quick").await.expect("fits");
        let rows = told.fits.expect("the broker answers");
        let fit = &rows[0].fit;
        assert_eq!(fit.speed_milli, Some((speed * 1000.0) as u32), "{rows:?}");
        assert_eq!(fit.timeout_s, Some(timeout_s), "{rows:?}");
        assert_eq!(fit.cpu, Some(1), "{rows:?}");
    }

    runner.stopped().await;
    hub.stopped().await;
    broker.stopped().await;
}

use crate::common::TempDir;
use crate::support::*;
use lr_abstractions::{DataSource, ProfileEdit};
use lr_cli::dashboard::HubSource;
use lr_cli::roles::{start_broker, start_hub, start_runners};
use serde_json::Value;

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

fn set_mem(page: &Value, value: Option<u64>) -> ProfileEdit {
    ProfileEdit {
        project: page["project"].as_str().unwrap().into(),
        profile: "quick".into(),
        key: "mem_mb".into(),
        value,
    }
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
    assert_eq!(row(&page, "quick")["fits"]["ok"], true, "{page}");
    let stranded = &row(&page, "stranded")["fits"];
    assert_eq!(stranded["ok"], false, "{page}");
    assert!(
        stranded["reason"].as_str().unwrap().contains("nowhere"),
        "{page}"
    );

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
        row(&page, "quick")["steps"],
        serde_json::json!(["run: echo hi"]),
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

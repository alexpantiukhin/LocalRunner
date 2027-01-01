use crate::common::hub_events::HubEvents;
use crate::common::TempDir;
use crate::kit::*;
use crate::support::*;
use lr_cli::commands::join_cmd::hub_join;
use lr_cli::commands::secret_cmd::list_lines;
use lr_cli::paths::Layout;
use lr_cli::roles::start_hub;
use lr_proto::QueueEvent;

const OWN_SECRET: &str = "laptop_secret";

async fn cli(layout: &Layout, dir: &TempDir, args: &[&str]) -> (bool, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["--state-dir"])
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args(args)
        .current_dir(dir.path())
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

async fn listed_until(layout: &Layout, wanted: &[&str]) -> String {
    until_hub(layout, &format!("secret list shows {wanted:?}"), || async {
        let listed = list_lines(layout, None, None).await;
        eprintln!("secret list: {listed:?}");
        let text = listed.ok()?.join("\n");
        wanted.iter().all(|w| text.contains(w)).then_some(text)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_list_shows_the_secrets_a_remote_runner_reports_and_filters_by_broker() {
    let dir = TempDir::new("e2e-secret-list");
    let (main, main_roles) = machine(&dir, "main", "", &["r1"], &runner_toml()).await;
    let own_toml = runner_toml().replace(
        &format!("[secret.{SECRET_NAME}]"),
        &format!("[secret.{OWN_SECRET}]"),
    );
    let (laptop, mut laptop_roles) = machine(&dir, "laptop", "", &["r1"], &own_toml).await;
    let (address, code) = join_code(&main, Some("laptop"), None, None).await;
    laptop_roles.take_hub().stopped().await;
    assert_eq!(
        hub_join(&laptop, &address, &code, Some("main".into())).await,
        Ok(0)
    );
    laptop_roles.push(
        start_hub(&laptop, false)
            .await
            .expect("the hub starts again"),
    );
    until_hub(&laptop, "the hub reaches both brokers", || async {
        let known = brokers(&laptop).await;
        let both = ["local", "main"]
            .iter()
            .all(|n| known.iter().any(|b| &b.name == n && b.available));
        both.then_some(())
    })
    .await;

    let both = listed_until(&laptop, &[SECRET_NAME, OWN_SECRET]).await;
    assert!(both.contains("r1 (local)  laptop_secret"), "{both}");
    assert!(both.contains("r1 (main)  e2e_token"), "{both}");

    let (ok, only_main) = cli(&laptop, &dir, &["secret", "list", "--broker", "main"]).await;
    assert!(ok, "{only_main}");
    assert!(only_main.contains("e2e_token"), "{only_main}");
    assert!(!only_main.contains(OWN_SECRET), "{only_main}");
    let (ok, only_local) = cli(&laptop, &dir, &["secret", "list", "--broker", "local"]).await;
    assert!(ok, "{only_local}");
    assert!(only_local.contains(OWN_SECRET), "{only_local}");
    assert!(!only_local.contains("e2e_token"), "{only_local}");

    let (ok, unknown) = cli(&laptop, &dir, &["secret", "list", "--broker", "nope"]).await;
    assert!(!ok, "{unknown}");
    assert!(
        unknown.contains("broker nope is not known to this hub"),
        "{unknown}"
    );
    assert!(
        !unknown.contains(OWN_SECRET) && !unknown.contains("e2e_token"),
        "no fallback to the files of this machine: {unknown}"
    );

    laptop_roles.stopped().await;
    main_roles.stopped().await;
    remove(dir).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_list_marks_a_runner_that_stopped_answering() {
    let dir = TempDir::new("e2e-secret-silent");
    let (layout, mut roles) = machine(&dir, "machine", "", &["r1"], &runner_toml()).await;
    listed_until(&layout, &["r1  e2e_token"]).await;
    let mut events = HubEvents::open(&layout).await;
    roles.take_last().stopped().await;
    let offline = async {
        while !matches!(events.next().await.event, QueueEvent::RunnerOffline { .. }) {}
    };
    tokio::time::timeout(HANG, offline)
        .await
        .expect("the broker reports the runner offline");
    events.close().await;
    let text = listed_until(&layout, &["r1  not responding"]).await;
    assert!(!text.contains("e2e_token"), "{text}");
    roles.stopped().await;
    remove(dir).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_list_without_a_hub_fails_and_does_not_read_runner_toml() {
    let dir = TempDir::new("e2e-secret-nohub");
    let layout = layout(&dir, "machine", "");
    add_runner(&layout, "r1");
    let (ok, text) = cli(&layout, &dir, &["secret", "list"]).await;
    assert!(!ok, "{text}");
    assert!(
        text.contains("the hub is not running; start it: localrunner up"),
        "{text}"
    );
    assert!(!text.contains("e2e_token"), "{text}");
    remove(dir).await;
}

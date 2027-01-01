use crate::common::TempDir;
use crate::support::*;
use lr_cli::roles::{start_broker, start_hub};

const PROFILES: &str = "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 60\nmem_mb = 64\ncpu = 1\nplatforms = [\"linux\"]\n[profile.p.platform.ios]\ncommand = \"true\"\n";

async fn refused(verb: &str) {
    let dir = TempDir::new(&format!("e2e-platform-{verb}"));
    let layout = layout(&dir, "machine", "");
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub_role = start_hub(&layout, false).await.expect("hub starts");
    let repo = repo(&dir, PROFILES);
    until_hub(&layout, "the broker", || broker_available(&layout)).await;
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["--state-dir"])
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args([verb, "p", "--as", "e2e", "--platform", "bogus"])
        .current_dir(&repo)
        .output()
        .await
        .expect("the binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("does not support platform `bogus`") && text.contains("it lists ios, linux"),
        "{text}"
    );
    assert!(history(&layout).await.is_empty(), "a job was placed");
    let queue = status(&layout).await.expect("status").queue;
    assert!(queue.is_empty(), "{queue:?}");
    hub_role.stopped().await;
    broker.stopped().await;
    remove(dir).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_refuses_an_unlisted_platform_and_places_no_job() {
    refused("submit").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_refuses_an_unlisted_platform_and_places_no_job() {
    refused("run").await;
}

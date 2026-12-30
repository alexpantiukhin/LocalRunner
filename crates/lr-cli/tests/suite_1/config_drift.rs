use crate::common::loopback::{layout, until_ready};
use crate::common::TempDir;
use lr_cli::commands::down_cmd::{IpcRoles, Roles};
use lr_cli::commands::reload_cmd::reload_all;
use lr_cli::commands::upgrade_pool::LinkAnswer;
use lr_cli::commands::RoleArg;
use lr_cli::config_drift::{disk_differs, drift_line, hash_text, lines};
use lr_cli::roles::{start_broker, start_hub, start_runners};
use lr_cli::runner_channel;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::ControlReply;

const NOBODY: &str = match cfg!(windows) {
    true => "S-1-5-21-9-9-9-1001",
    false => "4000000001",
};

#[tokio::test]
async fn a_service_channel_that_another_account_serves_is_not_trusted() {
    let dir = TempDir::new("service-channel");
    let layout = layout(&dir);
    layout.prepare_own_ipc().unwrap();
    let _squatter = IpcListener::bind(&layout.runner_ipc(NOBODY, "r1"), IpcAccess::OwnerOnly)
        .await
        .unwrap();
    let service = std::future::ready(Some(NOBODY.to_string()));
    let opened = runner_channel::connect(&layout, "nobody-here", service, "r1").await;
    let error = opened.err().expect("the server is not the service account");
    assert!(error.contains("untrusted_server"), "{error}");
}

#[test]
fn the_control_channel_of_a_service_admits_the_user_it_was_installed_for() {
    let known = |name: &str| Ok(format!("id of {name}"));
    let of_user = runner_channel::control_access(None, known);
    assert_eq!(of_user, (IpcAccess::OwnerOnly, None));
    let of_service = runner_channel::control_access(Some(r"PC\alex"), known);
    assert_eq!(
        of_service,
        (IpcAccess::OwnerAnd(r"id of PC\alex".into()), None)
    );
    let unknown = |_: &str| Err("no such account".to_string());
    let (access, warning) = runner_channel::control_access(Some(r"PC\gone"), unknown);
    assert_eq!(access, IpcAccess::OwnerOnly);
    let warning = warning.expect("the refusal is named");
    assert!(
        warning.contains(r"PC\gone") && warning.contains("no such account"),
        "{warning}"
    );
}

fn link(config_hash: Option<String>) -> ControlReply {
    ControlReply::Link {
        connected: true,
        since: None,
        config_hash,
        running_job: None,
        running_profile: None,
        running_client_label: None,
        running_since: None,
        version: None,
        secrets: Default::default(),
    }
}

#[test]
fn an_unchanged_file_is_not_reported_and_a_changed_one_is() {
    let hash = hash_text("tags = []\n");
    assert_eq!(hash.len(), 64);
    assert!(hash
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert!(!disk_differs("tags = []\n", &hash));
    assert!(disk_differs("tags = [\"x\"]\n", &hash));
    assert_eq!(
        drift_line("r1", "tags = []\n", &link(Some(hash.clone()))),
        None
    );
    assert_eq!(
        drift_line("r1", "tags = [\"x\"]\n", &link(Some(hash))).as_deref(),
        Some("runner r1 runs with an older runner.toml: localrunner reload")
    );
}

#[test]
fn a_role_that_does_not_report_a_hash_is_skipped_without_a_warning() {
    assert_eq!(drift_line("r1", "anything", &link(None)), None);
    assert_eq!(drift_line("r1", "anything", &ControlReply::Ok), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_changed_after_load_is_reported_until_reload() {
    let dir = TempDir::new("config-drift");
    let layout = layout(&dir);
    let toml = layout.runner_dir("r1").join("runner.toml");
    let mut text = std::fs::read_to_string(&toml).unwrap();
    text.push_str("\n[secret.absent]\nfrom = \"env:LR_TEST_VARIABLE_NOT_SET\"\n");
    std::fs::write(&toml, text).unwrap();
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub = start_hub(&layout, false).await.expect("hub starts");
    let runners = start_runners(&layout, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    until_ready(&layout).await;
    assert!(lines(&layout).await.is_empty(), "nothing changed yet");
    let roles = IpcRoles {
        layout: &layout,
        principal: lr_net::current_os_principal().unwrap(),
        no_elevate: true,
        elevated_child: false,
        services: true,
    };
    let me = roles.principal.clone();
    let reached = |principal: &'static str, service: Option<String>| {
        let layout = &layout;
        async move {
            let service = std::future::ready(service);
            match runner_channel::connect(layout, principal, service, "r1").await {
                Ok(c) => {
                    c.close().await;
                    true
                }
                Err(_) => false,
            }
        }
    };
    assert!(
        reached(NOBODY, Some(me)).await,
        "a runner that works as its service account is reached there"
    );
    assert!(!reached(NOBODY, None).await);
    assert!(!reached(NOBODY, Some(NOBODY.into())).await);
    assert_eq!(
        roles.runner_link("r1").await,
        LinkAnswer::Link {
            connected: true,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            unset_secrets: vec![("absent".into(), "env".into())],
        },
        "what `upgrade` asks on a node without a hub"
    );

    let file = layout.runner_dir("r1").join("runner.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("tags = [\"new\"]\n{text}")).unwrap();
    assert_eq!(
        lines(&layout).await,
        ["runner r1 runs with an older runner.toml: localrunner reload"]
    );

    reload_all(&layout, Some(RoleArg::Runner), None)
        .await
        .unwrap();
    assert!(lines(&layout).await.is_empty(), "reload clears the warning");

    runners.stop();
    hub.stop();
    broker.stop();
}

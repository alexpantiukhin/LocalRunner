use crate::common::fake_roles::{FakeControl, FakeElevator};
use crate::common::hub_events::{until_hub, until_online};
use crate::common::loopback::layout;
use crate::common::{env_path_toml, TempDir};
use lr_cli::commands::config_cmd::{edit, get, Edit, EditArgs};
use lr_cli::commands::down_cmd::Target as Role;
use lr_cli::commands::runner_config_cmd::{diff, show};
use lr_cli::commands::secret_cmd::{list_lines, set_with, SetArgs, ValueSource};
use lr_cli::commands::up_cmd::left_config_warning;
use lr_cli::config_drift::lines;
use lr_cli::config_edit::{restart_plan, RestartPlan, RoleProcesses, Target};
use lr_cli::doctor::Status;
use lr_cli::paths::Layout;
use lr_cli::roles::{start_broker, start_hub, start_runners, Running};
use lr_cli::runner_file::{record_start, started_with, text_in_use};
use std::io::Cursor;
use std::path::{Path, PathBuf};

fn text(tag: &str) -> String {
    format!(
        "allow_elevated = true\nmem_mb = 1024\ncpu = 1\ntags = [\"{tag}\"]\n{}",
        env_path_toml()
    )
}

fn files(dir: &TempDir) -> (Layout, PathBuf) {
    let layout = layout(dir);
    std::fs::write(layout.config_file("runner.toml"), text("template")).unwrap();
    let light = dir.path().join("runner-light.toml");
    std::fs::write(&light, text("light")).unwrap();
    (layout, light)
}

async fn start(layout: &Layout, config: Option<&Path>) -> Running {
    start_runners(layout, Some("light"), 1, config, false)
        .await
        .expect("runner starts")
}

fn set_tags(value: &str) -> EditArgs {
    EditArgs {
        target: Target::Runner("light".into()),
        edit: Edit::Set {
            key: "tags".into(),
            value: value.into(),
            string: false,
        },
        dry_run: false,
        restart: false,
        expected_before: None,
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_settings_commands_use_the_file_a_runner_was_started_with() {
    let dir = TempDir::new("started-config");
    let (layout, light) = files(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub = start_hub(&layout, false).await.expect("hub starts");
    let runner = start(&layout, Some(&light)).await;
    until_online(&layout, "light").await;

    let shown = show(&layout, "light").unwrap();
    assert!(shown.contains(&light.display().to_string()), "{shown}");
    assert!(shown.contains("--config"), "{shown}");
    assert!(shown.contains("tags = [\"light\"]"), "{shown}");
    let differs = diff(&layout, "light").unwrap();
    assert!(differs.contains("+tags = [\"light\"]"), "{differs}");
    assert!(lines(&layout).await.is_empty(), "nothing changed yet");

    let template = read(&layout.config_file("runner.toml"));
    assert_eq!(edit(&layout, set_tags("[\"gpu\"]"), false).await, Ok(0));
    assert!(read(&light).contains("tags = [\"gpu\"]"));
    assert!(lines(&layout).await.is_empty(), "the edit reloaded it");
    let target = Target::Runner("light".into());
    assert_eq!(
        get(&layout, &target, "tags").as_deref(),
        Ok("[\"gpu\"]"),
        "the file of the runner is read back"
    );

    let args = SetArgs {
        runner: "light".into(),
        name: "TOKEN".into(),
        source: ValueSource::Stdin,
        dry_run: false,
        restart: false,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = set_with(
        &layout,
        args,
        false,
        &FakeElevator::new(Ok(0)),
        &FakeControl::new(false, true),
        &mut Cursor::new(b"s3cret".to_vec()),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, Ok(0), "{}", String::from_utf8_lossy(&err));
    assert!(read(&light).contains("[secret.TOKEN]"), "{}", read(&light));
    assert_eq!(read(&layout.config_file("runner.toml")), template);
    assert!(!layout.runner_dir("light").join("runner.toml").exists());

    runner.stopped().await;
    let runner = start(&layout, Some(&light)).await;
    until_hub(&layout, "secret list shows the secret", || async {
        let listed = list_lines(&layout, Some("light"), None).await.ok()?;
        listed
            .iter()
            .any(|l| l.contains("TOKEN") && l.contains("available"))
            .then_some(())
    })
    .await;

    runner.stopped().await;
    hub.stop();
    broker.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_file_is_remembered_after_the_stop_and_forgotten_by_a_start_without_it() {
    let dir = TempDir::new("started-config-stop");
    let (layout, light) = files(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    start(&layout, Some(&light)).await.stopped().await;
    assert!(show(&layout, "light")
        .unwrap()
        .contains(&light.display().to_string()));

    start(&layout, None).await.stopped().await;
    let shown = show(&layout, "light").unwrap();
    assert!(!shown.contains(&light.display().to_string()), "{shown}");
    assert!(shown.contains("the template"), "{shown}");
    broker.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_started_file_that_cannot_be_read_is_an_error_that_names_it() {
    let dir = TempDir::new("started-config-gone");
    let (layout, light) = files(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let runner = start(&layout, Some(&light)).await;
    std::fs::remove_file(&light).unwrap();
    let template = read(&layout.config_file("runner.toml"));
    let name = light.display().to_string();

    let e = show(&layout, "light").unwrap_err();
    assert!(e.contains(&name), "{e}");
    let e = edit(&layout, set_tags("[\"gpu\"]"), false)
        .await
        .unwrap_err();
    assert!(e.contains(&name), "{e}");
    assert!(!light.exists(), "the file is not made anew");
    assert_eq!(read(&layout.config_file("runner.toml")), template);
    let drift = lines(&layout).await;
    assert!(drift.iter().any(|l| l.contains(&name)), "{drift:?}");
    let checks = lr_cli::doctor::checks_with(&layout, false).await;
    assert!(
        checks
            .iter()
            .any(|c| c.status == Status::Fail && c.detail.contains(&name)),
        "{checks:?}"
    );

    runner.stopped().await;
    broker.stop();
}

#[test]
fn a_restart_keeps_the_file_the_runner_was_started_with() {
    let file = Path::new("/etc/light box.toml");
    let plan = restart_plan(&Role::Runner("light".into()), None, Some(file));
    let RestartPlan::Process { start, .. } = plan else {
        panic!("a user process: {plan:?}");
    };
    let shown = file.display().to_string();
    assert_eq!(
        start,
        [
            "runner",
            "run",
            "--name",
            "light",
            "--config",
            shown.as_str(),
            "--background"
        ]
    );
}

#[test]
fn a_restart_of_a_runner_started_by_hand_beside_its_service_keeps_the_file() {
    let file = Path::new("/etc/light.toml");
    let role = Role::Runner("light".into());
    let service = || Some("systemctl restart light".to_string());
    let plan = restart_plan(&role, service(), Some(file));
    assert_eq!(plan, restart_plan(&role, None, Some(file)));
    assert!(matches!(
        restart_plan(&role, service(), None),
        RestartPlan::Service(_)
    ));
}

#[test]
fn a_started_file_that_is_not_text_is_an_error_that_names_it() {
    let dir = TempDir::new("started-config-bytes");
    let (layout, light) = files(&dir);
    std::fs::create_dir_all(layout.runner_dir("light")).unwrap();
    record_start(&layout, "light", Some(&light)).unwrap();
    std::fs::write(&light, [0xff, 0xfe, 0x00]).unwrap();
    let e = text_in_use(&layout, "light").unwrap_err();
    assert!(
        e.contains(&light.display().to_string()) && e.contains("--config"),
        "{e}"
    );
}

#[test]
fn the_restart_check_reads_the_file_the_runner_was_started_with() {
    let dir = TempDir::new("started-config-check");
    let (layout, light) = files(&dir);
    std::fs::create_dir_all(layout.runner_dir("light")).unwrap();
    record_start(&layout, "light", Some(&light)).unwrap();
    let role = Role::Runner("light".into());
    let procs = lr_cli::config_edit::LiveProcesses;
    assert_eq!(procs.start_verdict(&layout, &role), Ok(None));
    std::fs::remove_file(&light).unwrap();
    let e = procs.start_verdict(&layout, &role).unwrap_err();
    assert!(e.contains(&light.display().to_string()), "{e}");
}

#[test]
fn up_warns_that_it_starts_a_runner_without_the_file_it_had() {
    let dir = TempDir::new("started-config-up");
    let (layout, light) = files(&dir);
    std::fs::create_dir_all(layout.runner_dir("light")).unwrap();
    assert_eq!(left_config_warning(&layout, "light"), None);
    record_start(&layout, "light", Some(&light)).unwrap();
    let template = layout.config_file("runner.toml");
    let said = left_config_warning(&layout, "light").expect("a warning");
    assert!(
        said.contains(&light.display().to_string())
            && said.contains(&template.display().to_string())
            && said.contains("runner run --name light --config"),
        "{said}"
    );
    record_start(&layout, "light", Some(&template)).unwrap();
    assert_eq!(
        left_config_warning(&layout, "light"),
        None,
        "up reads the same file"
    );
}

#[test]
fn a_relative_file_is_recorded_as_an_absolute_path() {
    let dir = TempDir::new("started-config-relative");
    let (layout, _) = files(&dir);
    std::fs::create_dir_all(layout.runner_dir("light")).unwrap();
    record_start(&layout, "light", Some(Path::new("light.toml"))).unwrap();
    let recorded = started_with(&layout, "light").unwrap().unwrap();
    assert_eq!(
        recorded,
        std::env::current_dir().unwrap().join("light.toml")
    );
    record_start(&layout, "light", None).unwrap();
    assert_eq!(started_with(&layout, "light"), Ok(None));
}

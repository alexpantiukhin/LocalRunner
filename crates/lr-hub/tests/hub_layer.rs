mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_proto::{CliReply, CliRequest, SubmitRequest};

fn put_layer(rig: &Rig, file: &str, text: &str) {
    rig.files.put(&layers_dir().join(file), text.as_bytes());
}

fn layer(project: &str, values: &str) -> String {
    format!("project = \"{project}\"\n[profile.unit]\n{values}\n")
}

async fn sent(rig: &mut Rig, local: &FakeBroker, req: SubmitRequest) -> lr_core::Requirements {
    let cli = rig.cli().await;
    cli.submit(req).await;
    until(local, "order sent", || local.orders().len() == 1).await;
    local.orders()[0].spec.requirements.clone()
}

fn started() -> (Rig, FakeBroker) {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    (rig, local)
}

async fn refusal(rig: &Rig, req: SubmitRequest) -> String {
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(req)).await;
    match cli.reply().await {
        CliReply::Error(e) => e.message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_hub_value_reaches_the_order() {
    let (mut rig, local) = started();
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 4096"));
    let needs = sent(&mut rig, &local, submit("unit", None)).await;
    assert_eq!(needs.mem_mb, 4096);
    assert_eq!(needs.hub_values, ["mem_mb"]);
}

#[tokio::test]
async fn a_run_flag_beats_the_hub_value() {
    let (mut rig, local) = started();
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 4096"));
    let mut req = submit("unit", None);
    req.mem_mb = Some(2048);
    assert_eq!(sent(&mut rig, &local, req).await.mem_mb, 2048);
}

#[tokio::test]
async fn a_run_timeout_only_lowers_from_the_hub_value() {
    let (mut rig, local) = started();
    put_layer(&rig, "a.toml", &layer("acme/app", "timeout_s = 500"));
    let mut req = submit("unit", None);
    req.timeout_s = Some(550);
    let message = refusal(&rig, req.clone()).await;
    assert!(message.contains("500"), "{message}");
    req.timeout_s = Some(400);
    assert_eq!(sent(&mut rig, &local, req).await.timeout_s, 400);
}

#[tokio::test]
async fn repo_only_ignores_the_layer() {
    let (mut rig, local) = started();
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 4096"));
    let mut req = submit("unit", None);
    req.repo_only = true;
    let needs = sent(&mut rig, &local, req).await;
    assert_eq!(needs.mem_mb, 1024);
    assert!(needs.hub_values.is_empty());
}

#[tokio::test]
async fn another_project_is_not_touched() {
    let (mut rig, local) = started();
    put_layer(&rig, "a.toml", &layer("acme/other", "mem_mb = 4096"));
    let needs = sent(&mut rig, &local, submit("unit", None)).await;
    assert_eq!(needs.mem_mb, 1024);
}

#[tokio::test]
async fn a_broken_layer_file_refuses_the_order() {
    let (mut rig, local) = started();
    put_layer(&rig, "bad.toml", "nonsense");
    let message = refusal(&rig, submit("unit", None)).await;
    let path = layers_dir().join("bad.toml").display().to_string();
    assert!(message.contains(&path), "{message}");
    let mut req = submit("unit", None);
    req.repo_only = true;
    assert_eq!(sent(&mut rig, &local, req).await.mem_mb, 1024);
}

#[tokio::test]
async fn a_changed_file_applies_to_the_next_order() {
    let (rig, local) = started();
    let cli = rig.cli().await;
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 2000"));
    cli.submit(submit("unit", None)).await;
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 3000"));
    cli.submit(submit("unit", None)).await;
    until(&local, "orders sent", || local.orders().len() == 2).await;
    let mem: Vec<u64> = local
        .orders()
        .iter()
        .map(|o| o.spec.requirements.mem_mb)
        .collect();
    assert_eq!(mem, [2000, 3000]);
}

#[tokio::test]
async fn the_policy_names_another_folder() {
    let mut rig = Rig::new();
    let other = layers_dir().join("other");
    rig.policy =
        lr_hub::parse_hub_policy(&format!("profiles_dir = '{}'", other.display())).unwrap();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    rig.files.put(
        &other.join("a.toml"),
        layer("acme/app", "mem_mb = 4096").as_bytes(),
    );
    let needs = sent(&mut rig, &local, submit("unit", None)).await;
    assert_eq!(needs.mem_mb, 4096);
}

#[test]
fn a_relative_profiles_dir_is_refused() {
    let err = lr_hub::parse_hub_policy("profiles_dir = 'layers'").unwrap_err();
    assert!(err.0.contains("profiles_dir"), "{}", err.0);
}

#[tokio::test]
async fn a_dry_run_shows_the_hub_values() {
    let (rig, _local) = started();
    put_layer(&rig, "a.toml", &layer("acme/app", "mem_mb = 4096"));
    let mut req = submit("unit", None);
    req.dry_run = true;
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(req)).await;
    match cli.reply().await {
        CliReply::DryRun { spec, .. } => assert_eq!(spec.requirements.mem_mb, 4096),
        other => panic!("{other:?}"),
    }
}

async fn projects(rig: &Rig) -> Vec<(String, String)> {
    let cli = rig.cli().await;
    cli.send(CliRequest::Projects).await;
    match cli.reply().await {
        CliReply::Projects { projects } => {
            projects.into_iter().map(|p| (p.project, p.root)).collect()
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_submit_records_the_project() {
    let (mut rig, local) = started();
    let req = submit("unit", None);
    let root = req.identity.worktree_root.clone().unwrap();
    sent(&mut rig, &local, req).await;
    assert_eq!(
        projects(&rig).await,
        [("acme/app".to_string(), root.display().to_string())]
    );
}

#[tokio::test]
async fn a_dry_run_records_nothing() {
    let (rig, _local) = started();
    let cli = rig.cli().await;
    let mut req = submit("unit", None);
    req.dry_run = true;
    cli.send(CliRequest::Submit(req)).await;
    cli.reply().await;
    assert_eq!(projects(&rig).await, []);
}

#[tokio::test]
async fn a_profile_command_records_the_project() {
    let (rig, _local) = started();
    let cli = rig.cli().await;
    cli.send(CliRequest::SeeProject {
        project: "o/r".into(),
        root: "/r".into(),
    })
    .await;
    assert_eq!(cli.reply().await, CliReply::Seen);
    assert_eq!(
        projects(&rig).await,
        [("o/r".to_string(), "/r".to_string())]
    );
}

#[tokio::test]
async fn a_forgotten_project_is_back_after_the_next_order() {
    let (mut rig, local) = started();
    let req = submit("unit", None);
    let root = req.identity.worktree_root.clone().unwrap();
    sent(&mut rig, &local, req.clone()).await;
    let cli = rig.cli().await;
    cli.send(CliRequest::ForgetProject {
        project: "acme/app".into(),
    })
    .await;
    assert_eq!(cli.reply().await, CliReply::Forgotten);
    assert_eq!(projects(&rig).await, []);
    cli.submit(req).await;
    assert_eq!(
        projects(&rig).await,
        [("acme/app".to_string(), root.display().to_string())]
    );
}

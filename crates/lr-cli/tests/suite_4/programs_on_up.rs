use crate::common::hub_events::{until_hub, HANG};
use crate::common::TempDir;
use lr_cli::commands::jobs::hub;
use lr_cli::commands::view::{known_brokers, read};
use lr_cli::paths::Layout;
use lr_cli::roles::{start_broker, start_hub, start_runners};
use lr_core::JobState;
use lr_proto::{CliReply, CliRequest, ReadReply, ReadRequest, SubmitRequest};
use std::collections::BTreeSet;

fn runner_toml(layout: &Layout, programs: &str) {
    let dir = layout.root.join("runner").join("r1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("runner.toml"),
        format!(
            "allow_elevated = true\nmem_mb = 1024\ncpu = 1\n\n[programs]\n{programs}\n{}",
            crate::common::env_path_toml()
        ),
    )
    .unwrap();
}

fn layout(dir: &TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let user = lr_net::current_os_user().unwrap();
    let policy = format!("[listen]\naddress = []\n\n[[local_user]]\nname = {user:?}\n");
    std::fs::write(config.join("policy.toml"), policy).unwrap();
    Layout::new(root, config)
}

async fn online_r1(layout: &Layout) -> Option<BTreeSet<String>> {
    let client = hub(layout).await.ok()?;
    let brokers = known_brokers(&client).await.unwrap_or_default();
    let mut found = None;
    if let Some(b) = brokers.into_iter().find(|b| b.available) {
        if let Ok(ReadReply::Runners { runners, .. }) =
            read(&client, &b.name, ReadRequest::Runners).await
        {
            found = runners
                .into_iter()
                .find(|r| r.online && r.name.ends_with("r1"))
                .map(|r| r.caps.programs);
        }
    }
    client.close().await;
    found
}

async fn until_online(
    layout: &Layout,
    expected: Option<&BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    let what = format!("r1 online with programs {expected:?}");
    until_hub(layout, &what, || async {
        let now = online_r1(layout).await;
        (now.as_ref() == expected).then_some(now)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn programs_are_checked_again_on_every_start_of_the_runner() {
    let dir = TempDir::new("programs-up");
    let layout = layout(&dir);
    let check = if cfg!(windows) { "exit 0" } else { "true" };
    runner_toml(
        &layout,
        &format!("git = {{ check = \"{check}\" }}\nsurely-missing-program-xyz = {{}}\n"),
    );
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub_role = start_hub(&layout, false).await.expect("hub starts");

    let runners = start_runners(&layout, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    let only_git = BTreeSet::from(["git".to_string()]);
    assert_eq!(until_online(&layout, Some(&only_git)).await, Some(only_git));
    runners.stop();
    assert_eq!(
        until_online(&layout, None).await,
        None,
        "the first runner process is gone"
    );

    runner_toml(&layout, "git = { check = \"exit 7\" }\n");
    let runners = start_runners(&layout, Some("r1"), 1, None, false)
        .await
        .expect("runner starts again");
    let none = BTreeSet::new();
    assert_eq!(
        until_online(&layout, Some(&none)).await,
        Some(none),
        "the second start is online and its failing check is applied"
    );
    runners.stop();
    hub_role.stop();
    broker.stop();
}

fn scripted_tool(dir: &TempDir, version: &str) -> String {
    let dir = dir.path().join(version);
    std::fs::create_dir_all(&dir).unwrap();
    let path = if cfg!(windows) {
        let path = dir.join("lrtool.cmd");
        std::fs::write(&path, format!("@echo tool-{version}\r\n")).unwrap();
        path
    } else {
        let path = dir.join("lrtool");
        std::fs::write(&path, format!("#!/bin/sh\necho tool-{version}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    };
    toml::Value::String(path.display().to_string()).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_runs_the_program_of_the_version_it_asks_for() {
    let dir = TempDir::new("programs-version");
    let layout = layout(&dir);
    let (old, new) = (scripted_tool(&dir, "0.5.0"), scripted_tool(&dir, "0.6.0"));
    let versions = format!(
        "[[programs.lrtool]]\npath = {old}\nversion = \"0.5.0\"\n\
         [[programs.lrtool]]\npath = {new}\nversion = \"0.6.0\"\n"
    );
    let toml = layout.root.join("runner").join("r1").join("runner.toml");
    runner_toml(&layout, "");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(
        &toml,
        format!("allow_same_user_as_broker = true\n{text}\n{versions}"),
    )
    .unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".localrunner")).unwrap();
    std::fs::write(
        repo.join(".localrunner").join("profiles.toml"),
        "[profile.tool]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"lrtool\"\nprograms = [\"lrtool@0.6\"]\ntimeout_s = 60\nmem_mb = 256\ncpu = 1\n",
    )
    .unwrap();
    crate::common::init_repo(&repo);
    crate::common::git(&repo, &["add", "."]);
    crate::common::git(&repo, &["commit", "-q", "-m", "profiles"]);

    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub_role = start_hub(&layout, false).await.expect("hub starts");
    let runners = start_runners(&layout, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    let lrtool = BTreeSet::from(["lrtool".to_string()]);
    until_online(&layout, Some(&lrtool)).await;

    let identity = crate::common::session("versions", None, &repo).expect("identity");
    let client = hub(&layout).await.expect("hub channel");
    let submit = CliRequest::Submit(SubmitRequest {
        identity,
        profile: Some("tool".into()),
        platform: None,
        timeout_s: None,
        mem_mb: None,
        cpu: None,
        args: Vec::new(),
        zones: None,
        detach: false,
        wait: true,
        intake_wait_s: None,
        dry_run: false,
        repo_only: false,
    });
    let job = match client
        .call::<_, CliReply>(&submit)
        .await
        .expect("submitted")
    {
        CliReply::Submitted { job, .. } => job,
        other => panic!("submit answered {other:?}"),
    };
    let mut output = String::new();
    let state = tokio::time::timeout(HANG, async {
        loop {
            match client.recv::<CliReply>().await.expect("hub answer") {
                CliReply::Output { text, .. } => output.push_str(&text),
                CliReply::Exit { job: j, state, .. } if j == job => return state,
                CliReply::Rejected { code, detail } => panic!("rejected {code}: {detail}"),
                _ => {}
            }
        }
    })
    .await
    .expect("the job finishes");
    client.close().await;
    assert_eq!(state, JobState::Passed, "output: {output}");
    assert!(output.contains("tool-0.6.0"), "output: {output}");

    runners.stop();
    hub_role.stop();
    broker.stop();
}

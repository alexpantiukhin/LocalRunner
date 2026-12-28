use crate::common::TempDir;
use lr_cli::commands::confirm::Console;
use lr_cli::commands::plugin_update::{Agents, Step};
use lr_cli::commands::upgrade_cmd::Ended;
use lr_cli::commands::upgrade_compose::{Containers, Docker};
use lr_cli::commands::upgrade_tail::{finish, Tail};
use lr_cli::render::{Level, Out, Report};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
struct Plugins(Mutex<Vec<String>>);

impl Agents for Plugins {
    fn present(&self, program: &str) -> bool {
        program == "claude"
    }

    fn run(&self, step: &Step) -> Result<String, String> {
        let line = step.line();
        self.0.lock().unwrap().push(line.clone());
        if line.contains("list") {
            return Ok(
                r#"[{"id":"localrunner@al-localrunner","version":"0.1.0","scope":"user"}]"#.into(),
            );
        }
        Err("exit 1".into())
    }
}

#[derive(Default)]
struct NoDocker(Mutex<Vec<Vec<String>>>);

impl Docker for NoDocker {
    fn compose(&self, _file: &Path, args: &[String]) -> Result<(), String> {
        self.0.lock().unwrap().push(args.to_vec());
        Ok(())
    }
}

impl Containers for NoDocker {
    fn compose_containers(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

fn ended(code: i32, current: bool) -> Ended {
    let mut report = Report::new();
    if current {
        report.line(Level::Ok, "upgraded to 0.1.1");
        report.line(Level::Warn, "runner behind");
    }
    Ended {
        code,
        current,
        report,
    }
}

async fn run(
    ended: Ended,
    dry_run: bool,
    service: Option<&str>,
    agents: &Plugins,
) -> (i32, Vec<String>) {
    let compose: Vec<PathBuf> = Vec::new();
    let tail = Tail {
        new: "0.1.1",
        yes: true,
        dry_run,
        plugins: None,
        here: None,
        compose: &compose,
        service,
    };
    let mut input: &[u8] = b"";
    let mut out = Vec::new();
    let mut console = Console {
        terminal: false,
        input: &mut input,
        out: &mut out,
    };
    finish(
        ended,
        &tail,
        agents,
        &NoDocker::default(),
        || async { BTreeSet::new() },
        &mut console,
        &Out::plain(),
    )
    .await
}

#[tokio::test]
async fn the_report_comes_last_and_counts_the_plugins_and_the_broker_service() {
    let agents = Plugins::default();
    let service = "warn  broker service: 0.1.0, the binary is 0.1.1";
    let (code, lines) = run(ended(0, true), false, Some(service), &agents).await;
    assert_eq!(code, 2, "{lines:?}");
    assert_eq!(lines[0], "ok    upgraded to 0.1.1", "{lines:?}");
    assert_eq!(lines[1], "warn  runner behind", "{lines:?}");
    assert!(
        lines[2].starts_with("warn  plugin localrunner@al-localrunner in claude was not updated"),
        "{lines:?}"
    );
    assert!(
        lines[3].starts_with("note  plugins in codex: skipped"),
        "{lines:?}"
    );
    assert_eq!(lines[4], service, "{lines:?}");
    assert_eq!(lines[5..], ["1 ok, 3 warn".to_string()], "{lines:?}");
}

#[tokio::test]
async fn a_refused_upgrade_offers_no_plugin_update() {
    let agents = Plugins::default();
    let (code, lines) = run(ended(1, false), false, None, &agents).await;
    assert_eq!((code, lines), (1, Vec::new()));
    assert!(agents.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_dry_run_lists_the_plugins_as_they_are() {
    let agents = Plugins::default();
    let (code, lines) = run(ended(0, true), true, None, &agents).await;
    assert_eq!(code, 0);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("plugin localrunner@al-localrunner in claude: 0.1.0 -> 0.1.1")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_job_taken_during_the_plugin_step_keeps_its_runner_from_being_recreated() {
    let dir = TempDir::new("upgrade-tail");
    let file = dir.path().join("compose.yaml");
    std::fs::write(
        &file,
        r#"services:
  heavy:
    image: al-localrunner:0.1.0
    command: ["localrunner", "runner", "run", "--name", "heavy"]
"#,
    )
    .unwrap();
    let compose = vec![file];
    let tail = Tail {
        new: "0.1.1",
        yes: true,
        dry_run: false,
        plugins: None,
        here: None,
        compose: &compose,
        service: None,
    };
    let (agents, docker) = (Plugins::default(), NoDocker::default());
    let mut input: &[u8] = b"";
    let mut out = Vec::new();
    let mut console = Console {
        terminal: false,
        input: &mut input,
        out: &mut out,
    };
    let (_, lines) = finish(
        ended(0, true),
        &tail,
        &agents,
        &docker,
        || async {
            let plugins_ran = !agents.0.lock().unwrap().is_empty();
            plugins_ran
                .then(|| "heavy".to_string())
                .into_iter()
                .collect()
        },
        &mut console,
        &Out::plain(),
    )
    .await;
    assert!(docker.0.lock().unwrap().is_empty(), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("heavy still run the old version")),
        "{lines:?}"
    );
}

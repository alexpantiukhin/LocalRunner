use crate::common::TempDir;
use lr_cli::commands::confirm::Console;
use lr_cli::commands::upgrade_compose::{offer, retag, services, Docker, Inputs};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const COMPOSE: &str = r#"name: al-localrunner

services:
  broker:
    image: al-localrunner:0.12.0
    command: ["localrunner", "broker", "run"]
  linux-heavy:
    build:
      dockerfile_inline: |
        FROM debian:bookworm-slim
        COPY --from=ghcr.io/alexpantiukhin/al.localrunner:0.12.0 /usr/local/bin/localrunner /usr/local/bin/localrunner
    command: ["localrunner", "runner", "run", "--name", "heavy"]
  linux-light:
    build:
      dockerfile_inline: |
        COPY --from=ghcr.io/alexpantiukhin/localrunner:0.12.0 /usr/local/bin/localrunner /usr/local/bin/localrunner
    hostname: light
    command: ["localrunner", "runner", "run"]
  other:
    image: postgres:16
volumes:
  al-localrunner:
"#;

#[derive(Default)]
struct Calls(Mutex<Vec<Vec<String>>>);

impl Docker for Calls {
    fn compose(&self, _file: &Path, args: &[String]) -> Result<(), String> {
        self.0.lock().unwrap().push(args.to_vec());
        Ok(())
    }
}

fn console<'a>(input: &'a mut &[u8], out: &'a mut Vec<u8>, terminal: bool) -> Console<'a> {
    Console {
        terminal,
        input,
        out,
    }
}

fn file(name: &str, text: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(name);
    let path = dir.path().join("compose.yaml");
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

fn busy(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn only_the_localrunner_image_tags_are_replaced() {
    let (text, old) = retag(COMPOSE, "0.14.0");
    assert_eq!(old, ["0.12.0".to_string()].into());
    assert_eq!(text.matches("al-localrunner:0.14.0").count(), 1);
    assert_eq!(text.matches("al.localrunner:0.14.0").count(), 1);
    assert_eq!(text.matches("alexpantiukhin/localrunner:0.14.0").count(), 1);
    assert!(text.contains("postgres:16") && text.contains("name: al-localrunner\n"));
    assert!(
        text.contains("al-localrunner:\n"),
        "a volume name is not a tag"
    );
    let (again, none) = retag(&text, "0.14.0");
    assert_eq!(again, text);
    assert!(none.is_empty());
}

#[test]
fn services_that_run_a_runner_are_named_by_name_hostname_or_service() {
    let found = services(COMPOSE);
    let runner = |n: &str| {
        found
            .iter()
            .find(|s| s.name == n)
            .and_then(|s| s.runner.clone())
    };
    assert_eq!(runner("linux-heavy").as_deref(), Some("heavy"));
    assert_eq!(runner("linux-light").as_deref(), Some("light"));
    assert_eq!(runner("broker"), None);
    assert!(found.iter().all(|s| s.name != "other"));
}

#[test]
fn an_idle_runner_is_recreated_and_a_busy_one_is_named_with_the_command() {
    let (_dir, path) = file("compose_busy", COMPOSE);
    let calls = Calls::default();
    let busy = busy(&["heavy"]);
    let inputs = Inputs {
        new: "0.14.0",
        yes: true,
        dry_run: false,
        busy: &busy,
    };
    let (mut input, mut out) = (&b""[..], Vec::new());
    let lines = offer(
        std::slice::from_ref(&path),
        &inputs,
        &calls,
        &mut console(&mut input, &mut out, false),
    )
    .join("\n");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("0.12.0"), "{written}");
    assert_eq!(
        calls.0.lock().unwrap().as_slice(),
        [vec![
            "up".to_string(),
            "-d".into(),
            "--build".into(),
            "linux-light".into()
        ]]
    );
    assert!(lines.contains("linux-light recreated on 0.14.0"), "{lines}");
    assert!(
        lines.contains("linux-heavy") && lines.contains("up -d --build"),
        "{lines}"
    );
    assert!(
        lines.contains("broker"),
        "the broker waits for the busy runner: {lines}"
    );
}

#[test]
fn dry_run_lists_the_plan_and_changes_nothing() {
    let (_dir, path) = file("compose_dry", COMPOSE);
    let calls = Calls::default();
    let none = busy(&[]);
    let inputs = Inputs {
        new: "0.14.0",
        yes: true,
        dry_run: true,
        busy: &none,
    };
    let (mut input, mut out) = (&b""[..], Vec::new());
    let lines = offer(
        std::slice::from_ref(&path),
        &inputs,
        &calls,
        &mut console(&mut input, &mut out, false),
    )
    .join("\n");
    assert!(lines.contains("0.12.0 -> 0.14.0"), "{lines}");
    assert!(
        lines.contains("broker") && lines.contains("linux-heavy"),
        "{lines}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), COMPOSE);
    assert!(calls.0.lock().unwrap().is_empty());
}

#[test]
fn without_yes_and_a_terminal_nothing_is_changed_and_the_command_is_printed() {
    let (_dir, path) = file("compose_ask", COMPOSE);
    let calls = Calls::default();
    let none = busy(&[]);
    let inputs = Inputs {
        new: "0.14.0",
        yes: false,
        dry_run: false,
        busy: &none,
    };
    let (mut input, mut out) = (&b""[..], Vec::new());
    let lines = offer(
        std::slice::from_ref(&path),
        &inputs,
        &calls,
        &mut console(&mut input, &mut out, false),
    )
    .join("\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), COMPOSE);
    assert!(calls.0.lock().unwrap().is_empty());
    assert!(
        lines.contains("docker compose -f") && lines.contains("0.14.0"),
        "{lines}"
    );
}

#[test]
fn a_file_already_on_the_new_version_or_without_a_tag_is_left_alone() {
    let (_a, current) = file("compose_current", &COMPOSE.replace("0.12.0", "0.14.0"));
    let (_b, plain) = file(
        "compose_plain",
        "services:\n  db:\n    image: postgres:16\n",
    );
    let calls = Calls::default();
    let none = busy(&[]);
    let inputs = Inputs {
        new: "0.14.0",
        yes: true,
        dry_run: false,
        busy: &none,
    };
    let (mut input, mut out) = (&b""[..], Vec::new());
    let lines = offer(
        &[current, plain],
        &inputs,
        &calls,
        &mut console(&mut input, &mut out, false),
    )
    .join("\n");
    assert!(lines.contains("already 0.14.0"), "{lines}");
    assert!(lines.contains("no al-localrunner image tag"), "{lines}");
    assert!(calls.0.lock().unwrap().is_empty());
}

struct Running(Vec<(&'static str, &'static str)>);

impl lr_cli::commands::upgrade_compose::Containers for Running {
    fn compose_containers(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .map(|(i, f)| (i.to_string(), f.to_string()))
            .collect()
    }
}

const OLD: &str =
    "services:\n  r1:\n    image: al-localrunner:0.21.0\n    command: runner run --name r1\n";

#[test]
fn a_running_container_of_an_old_compose_file_gets_the_ready_command_and_nothing_is_changed() {
    let seen = std::cell::RefCell::new(Vec::new());
    let lines = lr_cli::commands::upgrade_compose::hint_lines(
        &Running(vec![
            ("al-localrunner:0.21.0", "/srv/lr/compose.yml"),
            ("al-localrunner:0.21.0", "/srv/lr/compose.yml"),
            ("postgres:16", "/srv/db/compose.yml"),
            ("al-localrunner:0.22.0", "/srv/ok/compose.yml"),
            ("al-localrunner:0.21.0", ""),
        ]),
        "0.22.0",
        |p| {
            seen.borrow_mut().push(p.to_path_buf());
            Some(if p.ends_with("ok/compose.yml") {
                OLD.replace("0.21.0", "0.22.0")
            } else {
                OLD.to_string()
            })
        },
    );
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("localrunner upgrade --compose \"/srv/lr/compose.yml\""),
        "{lines:?}"
    );
    assert!(lines[0].contains("0.21.0"), "{lines:?}");
    assert!(
        !seen.borrow().iter().any(|p| p.ends_with("db/compose.yml")),
        "a foreign image is not read"
    );
}

#[test]
fn without_docker_or_with_an_unreadable_file_there_is_no_hint() {
    use lr_cli::commands::upgrade_compose::hint_lines;
    assert!(hint_lines(&Running(vec![]), "0.22.0", |_| Some(OLD.into())).is_empty());
    assert!(hint_lines(
        &Running(vec![("al-localrunner:0.21.0", "/gone.yml")]),
        "0.22.0",
        |_| None
    )
    .is_empty());
}

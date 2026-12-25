use crate::common::TempDir;
use async_trait::async_trait;
use lr_abstractions::{OutboxKind, RunnerStore};
use lr_cli::commands::confirm::Console;
use lr_cli::commands::runner_dir_cmd::{add_with, delete_with, Login, Machine};
use lr_cli::commands::service_cmd::entries;
use lr_cli::commands::up_cmd::{running_roles, selection};
use lr_cli::init::NodeRole;
use lr_cli::os_service::autostart::{autostart_on, points_at, AutostartInputs, Entry};
use lr_cli::os_service::{Action, Os};
use lr_cli::paths::Layout;
use lr_cli::runner_lock;
use lr_core::{JobId, Timestamp};
use lr_store::JobRecords;
use lr_store::{runner_db_held, runner_db_jobs, SqliteRunnerStore};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Default)]
struct Fake {
    services: Vec<String>,
    logins: Vec<String>,
    foreign: Vec<String>,
    takes: Option<String>,
    occupies: Option<PathBuf>,
    appears: bool,
    stuck: bool,
    watch: Option<(Layout, String)>,
    asked: AtomicUsize,
    looked: AtomicUsize,
    locked: Mutex<Vec<bool>>,
    running: Option<Option<String>>,
    stop_fails: bool,
    done: Mutex<Vec<String>>,
}

impl Fake {
    fn done(&self) -> Vec<String> {
        self.done.lock().unwrap().clone()
    }
}

#[async_trait]
impl Machine for Fake {
    fn service_installed(&self, name: &str) -> bool {
        self.services.iter().any(|s| s == name)
    }

    fn login_entry(&self, _layout: &Layout, entry: &Entry) -> Login {
        if let Some(path) = &self.occupies {
            std::fs::write(path, "taken meanwhile").unwrap();
        }
        match () {
            _ if self.logins.contains(&entry.name()) => Login::Ours,
            _ if self.foreign.contains(&entry.name()) => Login::Unknown,
            _ => Login::Absent,
        }
    }

    fn jobs(&self, _layout: &Layout, _name: &str) -> Result<JobRecords, String> {
        let later = self.looked.fetch_add(1, Ordering::SeqCst) > 0;
        Ok(self
            .takes
            .clone()
            .filter(|_| later)
            .map(|job| (job, (0, 1)))
            .into_iter()
            .collect())
    }

    fn remove_dir(&self, dir: &Path) -> std::io::Result<()> {
        if let Some((layout, name)) = &self.watch {
            let refused = runner_lock::for_start(layout, name).is_err();
            self.locked.lock().unwrap().push(refused);
        }
        match self.stuck {
            true => Err(std::io::Error::other("held by someone")),
            false => std::fs::remove_dir_all(dir),
        }
    }

    fn autostart_off(&self, _layout: &Layout, entry: &Entry) -> Result<(), String> {
        self.done
            .lock()
            .unwrap()
            .push(format!("autostart off {}", entry.name()));
        Ok(())
    }

    async fn running(&self, _name: &str) -> Result<Option<Option<String>>, String> {
        let call = self.asked.fetch_add(1, Ordering::SeqCst);
        let stopped = self.done().iter().any(|d| d.starts_with("stop "));
        Ok(match () {
            _ if self.appears && call >= 2 => Some(None),
            _ if stopped => None,
            _ => self.running.clone(),
        })
    }

    async fn stop(&self, name: &str) -> Result<(), String> {
        self.done.lock().unwrap().push(format!("stop {name}"));
        match self.stop_fails {
            true => Err(format!("runner {name} still answers")),
            false => Ok(()),
        }
    }
}

fn empty(dir: &TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("runner.toml"),
        format!(
            "name = \"box\"\nallow_elevated = true\nmem_mb = 1024\ncpu = 1\n{}",
            crate::common::env_path_toml()
        ),
    )
    .unwrap();
    Layout::new(root, config)
}

fn with(dir: &TempDir, names: &[&str]) -> Layout {
    let layout = empty(dir);
    for name in names {
        std::fs::create_dir_all(layout.runner_dir(name)).unwrap();
        std::fs::write(layout.runner_dir(name).join("runner.db"), name).unwrap();
    }
    layout
}

fn add(layout: &Layout, name: &str, machine: &Fake) -> Result<String, String> {
    let mut out = Vec::new();
    add_with(layout, name, false, machine, &mut out)?;
    Ok(String::from_utf8(out).unwrap())
}

async fn delete(
    layout: &Layout,
    name: &str,
    yes: bool,
    answer: Option<&str>,
    machine: &Fake,
) -> (Result<i32, String>, String) {
    let mut input = Cursor::new(answer.unwrap_or_default().as_bytes().to_vec());
    let mut out = Vec::new();
    let mut console = Console {
        terminal: answer.is_some(),
        input: &mut input,
        out: &mut out,
    };
    let code = delete_with(layout, name, yes, machine, &mut console).await;
    (code, String::from_utf8(out).unwrap())
}

#[test]
fn an_added_runner_has_its_own_settings_and_up_and_autostart_know_it() {
    let dir = TempDir::new("add-runner");
    let layout = with(&dir, &["r1"]);
    let said = add(&layout, "gpu", &Fake::default()).unwrap();
    assert_eq!(layout.runner_names(), ["gpu", "r1"]);
    assert_eq!(
        std::fs::read_to_string(layout.runner_dir("gpu").join("runner.toml")).unwrap(),
        std::fs::read_to_string(layout.config_file("runner.toml")).unwrap()
    );
    assert!(said.contains("runner gpu: added"), "{said}");
    assert!(!said.contains("autostart"), "{said}");
    selection(&layout, &["gpu".to_string()]).expect("up knows it");
    assert!(entries(&layout, NodeRole::Runner).contains(&Entry::Runner(Some("gpu".into()))));
}

#[test]
fn the_first_added_runner_comes_with_the_default_one() {
    let dir = TempDir::new("add-first");
    let layout = empty(&dir);
    let said = add(&layout, "gpu", &Fake::default()).unwrap();
    assert_eq!(layout.runner_names(), ["box", "gpu"]);
    assert!(said.contains("runner box: added"), "{said}");
    assert!(said.contains("default runner"), "{said}");

    let dir = TempDir::new("add-first-default");
    let layout = empty(&dir);
    let said = add(&layout, "box", &Fake::default()).unwrap();
    assert_eq!(layout.runner_names(), ["box"]);
    assert!(!said.contains("default runner"), "{said}");
}

#[test]
fn an_added_runner_gets_the_autostart_hint_when_autostart_is_on() {
    let dir = TempDir::new("add-autostart");
    let layout = with(&dir, &["r1"]);
    let machine = Fake {
        logins: vec!["runner-r1".into()],
        ..Fake::default()
    };
    let said = add(&layout, "gpu", &machine).unwrap();
    assert!(said.contains("autostart on runner gpu"), "{said}");
    assert!(machine.done().is_empty(), "nothing is registered by add");
}

#[test]
fn add_refuses_names_that_are_taken_or_not_a_runner_directory() {
    let dir = TempDir::new("add-refused");
    let layout = with(&dir, &["r1"]);
    for name in [
        "r1", "hub", "broker", "runner", "all", "", ".", "..", "a/b", "a\\b", "../out", "local:x",
        "con",
    ] {
        let refused = add(&layout, name, &Fake::default());
        assert!(refused.is_err(), "`{name}`: {refused:?}");
    }
    assert_eq!(layout.runner_names(), ["r1"]);
    assert!(!layout.root.join("out").exists());
}

#[tokio::test]
async fn delete_asks_first() {
    let dir = TempDir::new("delete-asks");
    let layout = with(&dir, &["r1", "gpu"]);
    let machine = Fake::default();
    let (refused, _) = delete(&layout, "gpu", false, None, &machine).await;
    assert!(refused.unwrap_err().contains("confirm with --yes"));
    let (code, said) = delete(&layout, "gpu", false, Some("y\n"), &machine).await;
    assert_eq!(code, Ok(1), "{said}");
    assert!(said.contains("aborted"), "{said}");
    assert_eq!(layout.runner_names(), ["gpu", "r1"]);
    assert!(machine.done().is_empty());
    let (code, said) = delete(&layout, "gpu", false, Some("yes\n"), &machine).await;
    assert_eq!(code, Ok(0), "{said}");
    assert_eq!(layout.runner_names(), ["r1"]);
}

#[tokio::test]
async fn delete_stops_the_runner_and_removes_its_autostart_and_only_its_directory() {
    let dir = TempDir::new("delete-runner");
    let layout = with(&dir, &["r1", "gpu"]);
    let secret = layout.config.join("secrets").join("gpu").join("TOKEN");
    std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
    std::fs::write(&secret, "s").unwrap();
    let machine = Fake {
        logins: vec!["runner-gpu".into(), "runner-r1".into(), "runner".into()],
        running: Some(None),
        ..Fake::default()
    };
    let (code, said) = delete(&layout, "gpu", true, None, &machine).await;
    assert_eq!(code, Ok(0), "{said}");
    assert_eq!(machine.done(), ["stop gpu", "autostart off runner-gpu"]);
    assert!(!layout.runner_dir("gpu").exists());
    assert!(layout.runner_dir("r1").join("runner.db").is_file());
    assert!(layout.config_file("runner.toml").is_file());
    assert!(secret.is_file());
    assert!(said.contains("localrunner runner remove gpu"), "{said}");
}

#[tokio::test]
async fn delete_of_the_last_runner_removes_the_unnamed_autostart_entry_too() {
    let dir = TempDir::new("delete-last");
    let layout = with(&dir, &["gpu"]);
    let machine = Fake {
        logins: vec!["runner".into()],
        ..Fake::default()
    };
    let (code, said) = delete(&layout, "gpu", true, None, &machine).await;
    assert_eq!(code, Ok(0), "{said}");
    assert_eq!(machine.done(), ["autostart off runner"]);
    assert!(layout.runner_names().is_empty());
}

#[tokio::test]
async fn delete_refuses_a_busy_runner_a_service_and_a_runner_that_does_not_stop() {
    let dir = TempDir::new("delete-refused");
    let layout = with(&dir, &["r1", "gpu"]);
    let busy = Fake {
        running: Some(Some("j-7".into())),
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &busy).await;
    assert!(refused.unwrap_err().contains("j-7"));
    assert!(busy.done().is_empty());

    let service = Fake {
        services: vec!["gpu".into()],
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &service).await;
    let refused = refused.unwrap_err();
    assert!(
        refused.contains("autostart off runner gpu --service"),
        "{refused}"
    );
    assert!(service.done().is_empty());

    let stuck = Fake {
        running: Some(None),
        logins: vec!["runner-gpu".into()],
        stop_fails: true,
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &stuck).await;
    assert!(refused.unwrap_err().contains("still answers"));
    assert_eq!(stuck.done(), ["stop gpu"]);
    assert_eq!(layout.runner_names(), ["gpu", "r1"]);
}

#[tokio::test]
async fn delete_accepts_only_the_name_of_a_local_runner() {
    let dir = TempDir::new("delete-names");
    let layout = with(&dir, &["r1"]);
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "k").unwrap();
    let absolute = outside.display().to_string();
    for name in [
        "",
        ".",
        "..",
        "r1/..",
        "../..",
        "..\\..",
        "../../outside",
        "R1",
        "r1.",
        "r1 ",
        "nobody",
        "local:r1",
        &absolute,
    ] {
        let machine = Fake::default();
        let (refused, _) = delete(&layout, name, true, None, &machine).await;
        assert!(refused.is_err(), "`{name}`: {refused:?}");
        assert!(machine.done().is_empty(), "`{name}`");
    }
    assert!(layout.runner_dir("r1").join("runner.db").is_file());
    assert!(layout.config_file("runner.toml").is_file());
    assert!(outside.join("keep").is_file());
}

fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

fn outside(dir: &TempDir) -> PathBuf {
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "k").unwrap();
    outside
}

#[tokio::test]
async fn delete_does_not_follow_links() {
    let dir = TempDir::new("delete-links");
    let layout = with(&dir, &["r1", "gpu"]);
    let outside = outside(&dir);
    link_dir(&outside, &layout.runner_dir("gpu").join("cache"));
    link_dir(
        &layout.runner_dir("r1"),
        &layout.runner_dir("gpu").join("peer"),
    );
    let (code, said) = delete(&layout, "gpu", true, None, &Fake::default()).await;
    assert_eq!(code, Ok(0), "{said}");
    assert!(!layout.runner_dir("gpu").exists());
    assert!(outside.join("keep").is_file());
    assert!(layout.runner_dir("r1").join("runner.db").is_file());

    link_dir(&outside, &layout.runner_dir("linked"));
    let machine = Fake::default();
    let (refused, _) = delete(&layout, "linked", true, None, &machine).await;
    assert!(refused.unwrap_err().contains("link"));
    assert!(machine.done().is_empty());
    assert!(outside.join("keep").is_file());
}

fn localrunner(layout: &Layout, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(args)
        .arg("--state-dir")
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("the binary runs")
}

struct StopOnDrop(Layout);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_localrunner"))
            .args(["down", "--state-dir"])
            .arg(&self.0.root)
            .arg("--config-dir")
            .arg(&self.0.config)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_commands_add_a_runner_and_delete_it_while_it_runs() {
    let dir = TempDir::new("add-delete-processes");
    let layout = with(&dir, &["r1"]);
    let user = lr_net::current_os_user().unwrap();
    std::fs::write(
        layout.config_file("policy.toml"),
        format!("[[local_user]]\nname = {user:?}\n"),
    )
    .unwrap();
    std::fs::write(
        layout.config_file("runner.toml"),
        format!(
            "allow_elevated = true\nmem_mb = 1024\ncpu = 1\n{}",
            crate::common::env_path_toml()
        ),
    )
    .unwrap();
    let name = format!("added{}", std::process::id());
    let _stop = StopOnDrop(layout.clone());
    let added = localrunner(&layout, &["runner", "add", &name]);
    assert_eq!(added.status.code(), Some(0), "{added:?}");
    let up = tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["up", &name, "--state-dir"])
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    let up = tokio::time::timeout(crate::common::hub_events::HANG, up)
        .await
        .expect("up returns")
        .expect("the binary runs");
    assert!(up.success(), "{up:?}");
    assert!(running_roles(&layout).await.runners.contains(&name));
    let deleted = localrunner(&layout, &["runner", "delete", &name, "--yes"]);
    assert_eq!(deleted.status.code(), Some(0), "{deleted:?}");
    assert_eq!(layout.runner_names(), ["r1"]);
    assert!(!running_roles(&layout).await.runners.contains(&name));
}

#[tokio::test]
async fn delete_leaves_the_autostart_of_another_installation() {
    let dir = TempDir::new("delete-foreign-autostart");
    let layout = with(&dir, &["gpu"]);
    let machine = Fake {
        foreign: vec!["runner-gpu".into(), "runner".into()],
        ..Fake::default()
    };
    let (code, said) = delete(&layout, "gpu", true, None, &machine).await;
    assert_eq!(code, Ok(0), "{said}");
    assert!(machine.done().is_empty(), "{:?}", machine.done());
    assert!(said.contains("autostart runner-gpu: left"), "{said}");
    assert!(said.contains("autostart runner: left"), "{said}");
}

fn inputs(os: Os, root: &str, entry: Entry) -> AutostartInputs {
    AutostartInputs {
        os,
        exe: PathBuf::from("/opt/bin/localrunner"),
        entry,
        state_dir: PathBuf::from(root),
        config_dir: None,
        home: PathBuf::from("/home/u"),
        uid: 1000,
        user: "u".into(),
        principal: "1000".into(),
    }
}

fn definition(a: &AutostartInputs) -> String {
    autostart_on(a)
        .into_iter()
        .find_map(|action| match action {
            Action::WriteFile { contents, .. } | Action::WriteUtf16 { contents, .. } => {
                Some(contents)
            }
            _ => None,
        })
        .expect("a definition")
}

#[test]
fn an_autostart_definition_points_at_one_installation() {
    let gpu = || Entry::Runner(Some("gpu".into()));
    for os in [Os::Windows, Os::Linux, Os::MacOs] {
        let ours = inputs(os, "/srv/my state&%$", gpu());
        let text = definition(&ours);
        assert!(points_at(&text, &ours), "{os:?}: {text}");
        let other = inputs(os, "/srv/other", gpu());
        assert!(!points_at(&definition(&other), &ours), "{os:?}");
        let unnamed = inputs(os, "/srv/my state&%$", Entry::Runner(None));
        assert!(!points_at(&definition(&unnamed), &ours), "{os:?}");
        assert!(!points_at(&text, &unnamed), "{os:?}");
        assert!(points_at(&definition(&unnamed), &unnamed), "{os:?}");
        let config = AutostartInputs {
            config_dir: Some(PathBuf::from("/srv/config")),
            ..ours.clone()
        };
        assert!(!points_at(&definition(&config), &ours), "{os:?}");
        assert!(!points_at("garbage", &ours), "{os:?}");
    }
    let ours = inputs(Os::Windows, "/srv/state", gpu());
    let exported = |program: &str| {
        format!("<Task><Actions><Exec><Command>{program}</Command><Arguments>runner run --name gpu --background --state-dir \"/srv/state\"</Arguments></Exec></Actions></Task>")
    };
    assert!(points_at(&exported("C:\\bin\\LocalRunnerW.exe"), &ours));
    assert!(points_at(&exported("/opt/localrunner.exe"), &ours));
    assert!(!points_at(&exported("C:\\bin\\other.exe"), &ours));
    for os in [Os::Windows, Os::Linux, Os::MacOs] {
        let ours = inputs(os, "/srv/state", gpu());
        let other = AutostartInputs {
            exe: PathBuf::from("/opt/bin/other"),
            ..ours.clone()
        };
        let other = definition(&other).replace("localrunnerw.exe", "otherw.exe");
        assert!(!points_at(&other, &ours), "{os:?}: {other}");
    }
}

#[tokio::test]
async fn delete_refuses_a_runners_directory_that_is_a_link() {
    let dir = TempDir::new("delete-linked-parent");
    let layout = empty(&dir);
    let other = dir.path().join("other").join("runner");
    std::fs::create_dir_all(other.join("gpu")).unwrap();
    std::fs::write(other.join("gpu").join("keep"), "k").unwrap();
    link_dir(&other, &layout.root.join("runner"));
    let machine = Fake::default();
    let (refused, _) = delete(&layout, "gpu", true, None, &machine).await;
    assert!(refused.unwrap_err().contains("link"));
    assert!(machine.done().is_empty());
    assert!(other.join("gpu").join("keep").is_file());
}

#[tokio::test]
async fn delete_keeps_a_runner_that_took_a_job_while_it_was_stopped() {
    let dir = TempDir::new("delete-took-job");
    let layout = with(&dir, &["gpu"]);
    let machine = Fake {
        running: Some(None),
        takes: Some("j-9".into()),
        logins: vec!["runner-gpu".into()],
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &machine).await;
    let refused = refused.unwrap_err();
    assert!(refused.contains("j-9"), "{refused}");
    assert_eq!(machine.done(), ["stop gpu"]);
    assert_eq!(layout.runner_names(), ["gpu"]);
}

#[tokio::test]
async fn a_runner_database_tells_who_holds_it_and_its_jobs() {
    let dir = TempDir::new("runner-probe");
    let db = dir.path().join("runner.db");
    assert!(!runner_db_held(&db).unwrap());
    assert!(runner_db_jobs(&db).unwrap().is_empty());
    let store = SqliteRunnerStore::open(&db).unwrap();
    store.accept_seq(&JobId("j-1".into()), 1).await.unwrap();
    store
        .push_outbox(
            &JobId("j-2".into()),
            OutboxKind::Chunk,
            "{}".into(),
            Timestamp(1),
        )
        .await
        .unwrap();
    assert!(runner_db_held(&db).unwrap());
    assert_eq!(
        runner_db_jobs(&db).unwrap().into_iter().collect::<Vec<_>>(),
        [("j-1".to_string(), (0, 1)), ("j-2".to_string(), (1, 0))]
    );
    drop(store);
    assert!(!runner_db_held(&db).unwrap());
}

#[test]
fn delete_refuses_a_runner_whose_process_it_cannot_reach() {
    let dir = TempDir::new("delete-held");
    let layout = empty(&dir);
    std::fs::create_dir_all(layout.runner_dir("gpu")).unwrap();
    let _held = SqliteRunnerStore::open(&layout.runner_dir("gpu").join("runner.db")).unwrap();
    let refused = localrunner(&layout, &["runner", "delete", "gpu", "--yes"]);
    assert_ne!(refused.status.code(), Some(0), "{refused:?}");
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("cannot be reached"), "{said}");
    assert_eq!(layout.runner_names(), ["gpu"]);
    assert!(layout.runner_dir("gpu").join("runner.db").is_file());
}

#[test]
fn an_add_that_fails_leaves_nothing_behind() {
    let dir = TempDir::new("add-rollback");
    let layout = with(&dir, &["r1"]);
    let template = layout.config_file("runner.toml");
    let text = std::fs::read_to_string(&template).unwrap();
    std::fs::remove_file(&template).unwrap();
    std::fs::create_dir(&template).unwrap();
    assert!(add(&layout, "gpu", &Fake::default()).is_err());
    assert_eq!(layout.runner_names(), ["r1"]);
    std::fs::remove_dir(&template).unwrap();
    std::fs::write(&template, &text).unwrap();
    add(&layout, "gpu", &Fake::default()).expect("the name is free again");

    let dir = TempDir::new("add-rollback-two");
    let layout = empty(&dir);
    std::fs::create_dir_all(layout.root.join("runner")).unwrap();
    let machine = Fake {
        occupies: Some(layout.runner_dir("gpu")),
        ..Fake::default()
    };
    assert!(add(&layout, "gpu", &machine).is_err());
    assert!(
        layout.runner_names().is_empty(),
        "the default one is gone too"
    );
    assert!(layout.runner_dir("gpu").is_file(), "what was there stays");
}

#[tokio::test]
async fn a_runner_does_not_start_while_it_is_being_deleted() {
    let dir = TempDir::new("start-locked");
    let layout = with(&dir, &["r1"]);
    let held = runner_lock::for_delete(&layout, "gpu").unwrap();
    let refused = lr_cli::build::runner(&layout, "gpu", None, false)
        .await
        .err()
        .expect("the start is refused");
    assert!(refused.contains("being deleted"), "{refused}");
    assert!(!layout.runner_dir("gpu").exists(), "nothing is recreated");
    drop(held);
    runner_lock::for_start(&layout, "gpu").expect("free again");
}

#[tokio::test]
async fn delete_refuses_while_a_runner_holds_its_lock() {
    let dir = TempDir::new("delete-locked");
    let layout = with(&dir, &["r1", "gpu"]);
    let running = runner_lock::for_start(&layout, "gpu").unwrap();
    let machine = Fake::default();
    let (refused, _) = delete(&layout, "gpu", true, None, &machine).await;
    assert!(refused.unwrap_err().contains("nothing was deleted"));
    assert!(layout.runner_dir("gpu").join("runner.db").is_file());
    drop(running);
    let (code, said) = delete(&layout, "gpu", true, None, &Fake::default()).await;
    assert_eq!(code, Ok(0), "{said}");
}

#[tokio::test]
async fn delete_holds_the_lock_while_it_removes_the_directory() {
    let dir = TempDir::new("delete-holds");
    let layout = with(&dir, &["gpu"]);
    let machine = Fake {
        watch: Some((layout.clone(), "gpu".into())),
        ..Fake::default()
    };
    let (code, said) = delete(&layout, "gpu", true, None, &machine).await;
    assert_eq!(code, Ok(0), "{said}");
    assert_eq!(*machine.locked.lock().unwrap(), [true]);
    runner_lock::for_start(&layout, "gpu").expect("released afterwards");
}

#[tokio::test]
async fn delete_rechecks_the_runner_once_it_holds_the_lock() {
    let dir = TempDir::new("delete-recheck");
    let layout = with(&dir, &["gpu"]);
    let ran = Fake {
        takes: Some("j-9".into()),
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &ran).await;
    let refused = refused.unwrap_err();
    assert!(refused.contains("j-9"), "{refused}");

    let older = Fake {
        appears: true,
        ..Fake::default()
    };
    let (refused, _) = delete(&layout, "gpu", true, None, &older).await;
    assert!(refused.unwrap_err().contains("started again"));
    assert_eq!(layout.runner_names(), ["gpu"]);
}

#[test]
fn a_rollback_that_fails_names_what_is_left() {
    let dir = TempDir::new("add-left");
    let layout = empty(&dir);
    std::fs::create_dir_all(layout.root.join("runner")).unwrap();
    let machine = Fake {
        occupies: Some(layout.runner_dir("gpu")),
        stuck: true,
        ..Fake::default()
    };
    let refused = add(&layout, "gpu", &machine).unwrap_err();
    assert!(!refused.contains("nothing was added"), "{refused}");
    assert!(refused.contains("left behind"), "{refused}");
    assert!(
        refused.contains(&layout.runner_dir("box").display().to_string()),
        "{refused}"
    );

    let dir = TempDir::new("add-left-copy");
    let layout = with(&dir, &["r1"]);
    std::fs::remove_file(layout.config_file("runner.toml")).unwrap();
    std::fs::create_dir(layout.config_file("runner.toml")).unwrap();
    let machine = Fake {
        stuck: true,
        ..Fake::default()
    };
    let refused = add(&layout, "gpu", &machine).unwrap_err();
    assert!(refused.contains("left behind"), "{refused}");
}

#[test]
fn only_a_service_runner_starts_without_its_lock() {
    let dir = TempDir::new("unopened-lock");
    let layout = with(&dir, &["gpu"]);
    let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let refused = runner_lock::unopened(&layout, "gpu", denied(), false)
        .expect_err("an ordinary runner does not start");
    let path = layout.root.join("runner-locks").join("gpu");
    assert!(refused.contains(&path.display().to_string()), "{refused}");
    assert!(refused.contains("does not start"), "{refused}");
    let write = format!(
        "write access to {} when that file is not there yet",
        layout.root.join("runner-locks").display()
    );
    assert!(refused.contains(&write), "{refused}");
    runner_lock::unopened(&layout, "gpu", denied(), true).expect("a service runner starts");
    let other = std::io::Error::other("broken");
    assert!(runner_lock::unopened(&layout, "gpu", other, true).is_err());
}

#[cfg(unix)]
#[test]
fn a_runner_that_may_not_open_its_lock_does_not_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("denied-lock");
    let layout = with(&dir, &["lr-no-such-service"]);
    drop(runner_lock::for_start(&layout, "lr-no-such-service").unwrap());
    let path = layout.root.join("runner-locks").join("lr-no-such-service");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::fs::File::open(&path).is_ok() {
        return;
    }
    let refused = runner_lock::for_start(&layout, "lr-no-such-service").expect_err("refused");
    assert!(refused.contains("does not start"), "{refused}");
}

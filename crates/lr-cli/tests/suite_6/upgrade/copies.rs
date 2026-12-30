use super::*;
use lr_cli::commands::down_cmd::within_or_stopped;
#[cfg(unix)]
use lr_cli::commands::upgrade_copies::OsMachine;
use lr_cli::commands::upgrade_copies::{
    age, finish, look, owners_copy, roles_running, sudo_args, Age, Binaries, REPLACE,
};
use lr_cli::doctor::OwnersCopy;
use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc;
use std::time::Duration;

const ALEX: u32 = 1000;
const CI: u32 = 1001;
const DEV: u32 = 1002;
const OLD: &str = "localrunner 0.1.0 (protocol 1.0)\n";
const NEW: &str = "localrunner 0.1.1 (protocol 1.0)\n";
const BROKEN: &str = "a file that does not run";
const CI_BIN: &str = "/home/ci/.local/bin/localrunner";

/// A Linux machine in memory; a binary is the text its --version prints.
struct Node {
    files: Mutex<BTreeMap<String, (u32, String)>>,
    /// Nothing under these directories can be read or looked up by this user.
    closed: Vec<&'static str>,
    refused: bool,
    processes: &'static str,
    registered: Option<Vec<Registration>>,
    ran: Mutex<Vec<String>>,
    events: Arc<Mutex<Vec<String>>>,
}

fn key(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

impl Node {
    fn new() -> Node {
        let node = Node {
            files: Mutex::default(),
            closed: Vec::new(),
            refused: false,
            processes: "",
            registered: None,
            ran: Mutex::default(),
            events: Arc::default(),
        };
        node.put(&key(&installed_binary()), ALEX, OLD);
        node.put("new/localrunner", ALEX, NEW);
        node
    }

    fn put(&self, path: &str, uid: u32, text: &str) {
        let mut files = self.files.lock().unwrap();
        files.insert(path.to_string(), (uid, text.to_string()));
    }

    fn text(&self, path: &str) -> String {
        self.files.lock().unwrap()[path].1.clone()
    }

    /// Registers runner `name` of `uid`, whose hooks, as an earlier version wrote them, call `exe`.
    fn runner(&self, name: &str, uid: u32, exe: &str, outdated: bool) -> Registration {
        let dir = format!("/srv/{name}");
        self.put(&dir, uid, "");
        let flags = HookFlags::default();
        let texts = hook_texts(Os::Linux, Path::new(&dir), Path::new(exe), name, &flags);
        for (path, text) in texts {
            let text = match outdated {
                true => text.replace(" --max-wait 3600s", ""),
                false => text,
            };
            self.put(&key(&path), uid, &text);
        }
        Registration {
            name: name.into(),
            dir,
            ttl_s: 60,
            freeze: true,
        }
    }

    fn see(&self, path: &Path) -> io::Result<(u32, String)> {
        let path = key(path);
        if self.closed.iter().any(|c| path.starts_with(c)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.any(&path).ok_or(io::ErrorKind::NotFound.into())
    }

    fn any(&self, path: &str) -> Option<(u32, String)> {
        let replaced = self.events.lock().unwrap().iter().any(|e| e == "replace");
        if replaced && path == key(&installed_binary()) {
            return Some((ALEX, NEW.into()));
        }
        self.files.lock().unwrap().get(path).cloned()
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

impl Machine for Node {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.see(path).map(|(_, text)| text.into_bytes())
    }

    fn owner(&self, path: &Path) -> io::Result<u32> {
        self.see(path).map(|(uid, _)| uid)
    }

    fn me(&self) -> u32 {
        ALEX
    }

    fn user(&self, uid: u32) -> String {
        match uid {
            0 => "root".into(),
            ALEX => "alex".into(),
            CI => "ci".into(),
            _ => "dev".into(),
        }
    }

    fn run_as(&self, who: &As, argv: &[&str], input: Input<'_>) -> Result<Ran, String> {
        let name = match who {
            As::Root => "root".to_string(),
            As::Uid(uid) => self.user(*uid),
            As::Name(name) => name.clone(),
        };
        let ok = |text: String| {
            Ok(Ran {
                out: text.into_bytes(),
                ..Ran::default()
            })
        };
        let target = |at: usize| argv[at].replace('\\', "/");
        let what = match argv {
            ["sh", "-c", script, ..] if *script == REPLACE => format!("replace {}", target(4)),
            ["sh", ..] => format!("read {}", target(4)),
            ["ls", ..] => format!("owner of {}", target(2)),
            ["ps", ..] => "ps".into(),
            [exe, "--version"] => format!("version of {}", exe.replace('\\', "/")),
            _ => "registrations".into(),
        };
        self.ran.lock().unwrap().push(format!("{name}: {what}"));
        if self.refused {
            return Err("sudo: a password is required".into());
        }
        let owned = |path: &str| {
            let (uid, text) = self.any(path).expect(path);
            assert_eq!(self.user(uid), name, "{path}");
            text
        };
        match argv {
            ["sh", "-c", script, ..] if *script == REPLACE => {
                let path = target(4);
                owned(&path);
                let text = match input {
                    Input::Text(text) => text.to_string(),
                    Input::File(file) => self.see(file).unwrap().1,
                    Input::Empty => panic!("nothing to write"),
                };
                assert_eq!(text.len().to_string(), argv[5]);
                assert!(text.contains(argv[6]), "{text}");
                let As::Uid(uid) = who else { panic!("{who:?}") };
                self.put(&path, *uid, &text);
                ok(String::new())
            }
            ["sh", ..] => ok(owned(&target(4))),
            ["ls", ..] => {
                let (uid, _) = self.any(&target(2)).unwrap();
                ok(format!("drwxr-x--- 2 {uid} {uid} 4096 Dec 28 10:00 x\n"))
            }
            ["ps", ..] => ok(self.processes.into()),
            [exe, "--version"] => {
                let (uid, text) = self.any(&exe.replace('\\', "/")).unwrap();
                assert!(uid == 0 || self.user(uid) == name, "{exe} run as {name}");
                assert_ne!(name, "root");
                if text == BROKEN {
                    return Ok(Ran {
                        code: 126,
                        err: "Exec format error".into(),
                        ..Ran::default()
                    });
                }
                ok(text)
            }
            _ => {
                assert_eq!(name, "al-localrunner");
                assert!(argv.ends_with(&["unmanaged", "registrations"]), "{argv:?}");
                match &self.registered {
                    Some(found) => ok(serde_json::to_string(found).unwrap()),
                    None => Err("no such table".into()),
                }
            }
        }
    }
}

fn on(node: Node, registrations: Registrations, mut c: Case) -> (Arc<Node>, Case) {
    let node = Arc::new(Node {
        events: c.events.clone(),
        ..node
    });
    c.unmanaged = registrations.clone();
    c.machine = Some((node.clone(), registrations));
    (node, c)
}

fn node_case() -> Case {
    let mut c = whole_node_case();
    c.running = running(true, false, &["r1"]);
    c
}

fn current_case() -> Case {
    let mut c = case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(true, false, &["r1"]);
    c
}

fn current_node() -> Node {
    let node = Node::new();
    node.put(&key(&installed_binary()), ALEX, NEW);
    node
}

fn said(o: &Outcome) -> String {
    o.said.join("\n")
}

fn agreed(o: &Outcome) -> Vec<&String> {
    let asked = o.events.iter().filter(|e| e.starts_with("agree rights"));
    asked.collect()
}

#[tokio::test(start_paused = true)]
async fn the_copy_of_another_user_is_updated_as_that_user_with_its_hooks() {
    let mut node = Node::new();
    node.processes = "/home/ci/.local/bin/localrunner --state-dir /s runner run --name box\n";
    node.put(CI_BIN, CI, OLD);
    let gh = node.runner("gh", CI, CI_BIN, true);
    let gh2 = node.runner("gh2", CI, CI_BIN, false);
    let (node, c) = on(node, Registrations::Known(vec![gh, gh2]), node_case());
    let o = run(c).await;
    let said = said(&o);
    assert_eq!(o.result, Ok(0), "{said}");
    assert_eq!(node.text(CI_BIN), NEW);
    let hook = node.text("/srv/gh/hooks/job-started.sh");
    assert!(
        hook.contains(CI_BIN) && hook.contains("--max-wait 3600s"),
        "{hook}"
    );
    assert!(said.contains(&format!(
        "{CI_BIN} (OS user ci): 0.1.0, updated as its owner"
    )));
    assert!(
        said.contains(&format!("{CI_BIN} (OS user ci): 0.1.0 -> 0.1.1")),
        "{said}"
    );
    assert!(said.contains("not restarted: runner box"), "{said}");
    assert!(
        said.contains("unmanaged runner gh: job hooks written again"),
        "{said}"
    );
    assert!(!said.contains("another binary"), "{said}");
    assert_eq!(
        agreed(&o),
        ["agree rights: update of other localrunner binaries"]
    );
    let replaced: Vec<String> = node
        .ran()
        .into_iter()
        .filter(|r| r.contains("replace"))
        .collect();
    assert_eq!(
        replaced,
        [
            format!("ci: replace {CI_BIN}"),
            "ci: replace /srv/gh/hooks/job-started.sh".into()
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn the_helper_updates_what_was_shown_and_a_copy_registered_later_is_only_named() {
    let node = Node::new();
    let dev_bin = "/home/dev/bin/localrunner";
    node.put(CI_BIN, CI, OLD);
    node.put(dev_bin, DEV, OLD);
    let gh = node.runner("gh", CI, CI_BIN, false);
    let dev = node.runner("dev", DEV, dev_bin, false);
    let known = Registrations::Known(vec![gh.clone()]);
    let (node, mut c) = on(node, known, node_case());
    c.unmanaged = Registrations::Known(vec![gh, dev]);
    let elevator = Arc::new(super::rights_helper::FakeElevator {
        events: c.events.clone(),
        ..Default::default()
    });
    c.helper = Some(elevator.clone());
    let o = run(c).await;
    let said = said(&o);
    assert_eq!(o.result, Ok(2), "{said}");
    assert!(node.ran().is_empty(), "{:?}", node.ran());
    assert_eq!(*elevator.codes.lock().unwrap(), [0]);
    assert!(said.contains("copies updated by the helper"), "{said}");
    assert!(
        said.contains(&format!("{dev_bin} (OS user dev): 0.1.0, not updated"))
            || said.contains(&format!(
                "{dev_bin} (OS user dev): version unknown, not updated"
            )),
        "{said}"
    );
    assert!(
        !said.contains(&format!("{CI_BIN} (OS user ci): 0.1.0, not updated")),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn without_the_rights_every_outdated_copy_is_named_with_its_command_and_nothing_is_run() {
    let node = Node::new();
    let dev_bin = "/home/dev/bin/localrunner";
    node.put(CI_BIN, CI, OLD);
    node.put(
        dev_bin,
        DEV,
        "another build\nlocalrunner 0.0.9 (protocol 1.0)\n",
    );
    let gh = node.runner("gh", CI, CI_BIN, false);
    let dev = node.runner("dev", DEV, dev_bin, false);
    let mut c = node_case();
    c.agrees = false;
    let (node, c) = on(node, Registrations::Known(vec![gh, dev]), c);
    let o = run(c).await;
    let said = said(&o);
    assert_eq!(o.result, Ok(2), "{said}");
    assert!(node.ran().is_empty(), "{:?}", node.ran());
    for line in [
        format!("{CI_BIN} (OS user ci): 0.1.0, not updated to 0.1.1; run: sudo -u ci -H {CI_BIN} upgrade --dir /home/ci/.local/bin"),
        format!("{dev_bin} (OS user dev): version unknown, not updated to 0.1.1; run: sudo -u dev -H {dev_bin} upgrade --dir /home/dev/bin"),
    ] {
        assert_eq!(said.matches(&line).count(), 1, "{line}\n{said}");
    }
    assert!(
        !said.contains("upgraded to 0.1.1; check the node"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_sudo_leaves_the_copy_and_ends_with_code_2() {
    let mut node = Node::new();
    node.refused = true;
    node.put(CI_BIN, CI, OLD);
    let gh = node.runner("gh", CI, CI_BIN, false);
    let (node, c) = on(node, Registrations::Known(vec![gh]), node_case());
    let o = run(c).await;
    assert_eq!(o.result, Ok(2));
    assert_eq!(node.text(CI_BIN), OLD);
    let said = said(&o);
    assert!(
        said.contains("not updated to 0.1.1 (sudo: a password is required); run: sudo -u ci"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_runner_whose_directory_is_closed_is_looked_up_with_the_rights() {
    for agrees in [true, false] {
        let mut node = Node::new();
        node.closed = vec!["/srv/gh", "/home/ci"];
        node.put(CI_BIN, CI, OLD);
        let gh = node.runner("gh", CI, CI_BIN, false);
        let mut c = node_case();
        c.agrees = agrees;
        c.broker_service = true;
        c.service_old = false;
        let (node, c) = on(node, Registrations::Known(vec![gh]), c);
        let o = run(c).await;
        let said = said(&o);
        assert_eq!(o.result, Ok(if agrees { 0 } else { 2 }), "{said}");
        assert_eq!(node.text(CI_BIN), if agrees { NEW } else { OLD });
        assert!(
            said.contains("job hooks of gh (/srv/gh) cannot be read by this user"),
            "{said}"
        );
        assert_eq!(
            said.contains("may be updated only partly"),
            !agrees,
            "{said}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_database_of_the_broker_service_is_read_with_the_rights() {
    for (agrees, service, code) in [(true, true, 0), (false, true, 2), (false, false, 0)] {
        let mut node = Node::new();
        node.put(CI_BIN, CI, OLD);
        node.registered = Some(vec![node.runner("gh", CI, CI_BIN, false)]);
        let mut c = node_case();
        c.agrees = agrees;
        c.broker_service = service;
        c.service_old = false;
        let unread = Registrations::Unknown("broker.db: Permission denied".into());
        let (node, c) = on(node, unread, c);
        let o = run(c).await;
        let said = said(&o);
        assert_eq!(o.result, Ok(code), "{said}");
        assert_eq!(node.text(CI_BIN), if agrees { NEW } else { OLD });
        assert_eq!(
            said.contains("may be updated only partly"),
            !agrees,
            "{said}"
        );
        assert_eq!(agreed(&o).len(), usize::from(service), "{:?}", o.events);
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_is_already_up_to_date_still_updates_the_copies_of_others() {
    for agrees in [true, false] {
        let node = current_node();
        node.put(CI_BIN, CI, OLD);
        let gh = node.runner("gh", CI, CI_BIN, false);
        let mut c = current_case();
        c.agrees = agrees;
        let (node, c) = on(node, Registrations::Known(vec![gh]), c);
        let o = run(c).await;
        assert_eq!(o.result, Ok(if agrees { 0 } else { 2 }), "{}", said(&o));
        assert_eq!(node.text(CI_BIN), if agrees { NEW } else { OLD });
        assert!(o.told.is_empty() && o.copies.is_empty(), "{:?}", o.told);
        assert_eq!(said(&o).contains("run: sudo -u ci -H"), !agrees);
        assert!(
            o.events.iter().any(|e| e.starts_with("helper of gh from ")),
            "the helper is seen to although the versions match: {:?}",
            o.events
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_database_is_named_on_a_node_that_is_already_up_to_date() {
    let mut c = current_case();
    c.agrees = false;
    c.broker_service = true;
    c.service_old = false;
    let unread = Registrations::Unknown("broker.db: Permission denied".into());
    let (_, c) = on(current_node(), unread, c);
    let o = run(c).await;
    assert_eq!(o.result, Ok(2));
    assert!(
        said(&o).contains("were not checked (broker.db: Permission denied)"),
        "{}",
        said(&o)
    );
}

#[tokio::test(start_paused = true)]
async fn a_current_or_newer_copy_is_listed_and_asks_for_nothing() {
    for (text, listed) in [
        (NEW, "0.1.1, current"),
        (
            "localrunner 0.2.0 (protocol 1.0)\n",
            "version unknown, updated as its owner",
        ),
    ] {
        let node = Node::new();
        node.put(CI_BIN, CI, text);
        let gh = node.runner("gh", CI, CI_BIN, false);
        let (node, c) = on(node, Registrations::Known(vec![gh]), node_case());
        let o = run(c).await;
        assert_eq!(o.result, Ok(0), "{}", said(&o));
        assert_eq!(node.text(CI_BIN), text);
        assert!(said(&o).contains(listed), "{}", said(&o));
        assert_eq!(agreed(&o).is_empty(), text == NEW, "{:?}", o.events);
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_that_does_not_report_a_version_of_localrunner_is_left_alone() {
    for (text, why) in [
        (BROKEN, "Exec format error"),
        (
            "wrapper 3.1\n",
            "it does not report a version of localrunner",
        ),
    ] {
        let node = Node::new();
        node.put(CI_BIN, CI, text);
        let gh = node.runner("gh", CI, CI_BIN, false);
        let (node, c) = on(node, Registrations::Known(vec![gh]), node_case());
        let o = run(c).await;
        let said = said(&o);
        assert_eq!(o.result, Ok(2), "{said}");
        assert_eq!(node.text(CI_BIN), text);
        let line = said.lines().find(|l| l.contains("not updated to 0.1.1"));
        let line = line.expect(&said);
        assert!(
            line.contains(&format!("{CI_BIN} (OS user ci): version unknown"))
                && line.contains(why)
                && line.contains(&format!("run: sudo -u ci -H {CI_BIN} upgrade --dir ")),
            "{line}"
        );
    }
}

#[test]
fn a_file_that_stopped_working_after_the_plan_is_left_alone() {
    let node = Node::new();
    node.put(CI_BIN, CI, OLD);
    let gh = node.runner("gh", CI, CI_BIN, false);
    let known = Registrations::Known(vec![gh]);
    let b = Binaries {
        installed: installed_binary(),
        source: "new/localrunner".into(),
        old: Some("0.1.0".into()),
        new: "0.1.1".into(),
    };
    let found = look(&node, Os::Linux, &b, known.clone(), false);
    assert_eq!(found.copies[0].version.as_deref(), Some("0.1.0"));
    node.put(CI_BIN, CI, BROKEN);
    let done = finish(&node, &b, &found, known, true);
    assert!(done.left);
    assert_eq!(node.text(CI_BIN), BROKEN);
}

#[tokio::test(start_paused = true)]
async fn a_binary_that_is_not_the_runner_users_own_is_never_replaced() {
    let node = Node::new();
    let shared = "/usr/local/bin/localrunner";
    let mine = "/opt/alex/localrunner";
    node.put(shared, 0, OLD);
    node.put(mine, ALEX, OLD);
    let gh = node.runner("gh", CI, shared, false);
    let gh2 = node.runner("gh2", CI, mine, false);
    let (node, c) = on(node, Registrations::Known(vec![gh, gh2]), node_case());
    let o = run(c).await;
    let said = said(&o);
    assert_eq!(o.result, Ok(2), "{said}");
    assert_eq!(
        (node.text(shared), node.text(mine)),
        (OLD.into(), OLD.into())
    );
    assert!(agreed(&o).is_empty(), "{:?}", o.events);
    assert!(said.contains("run: sudo install -m 755 "), "{said}");
    assert!(
        said.contains(&format!("run: {mine} upgrade --dir /opt/alex")),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_lists_the_copies_and_changes_nothing() {
    for (node, mut c) in [(Node::new(), node_case()), (current_node(), current_case())] {
        node.put(CI_BIN, CI, OLD);
        let gh = node.runner("gh", CI, CI_BIN, false);
        c.dry_run = true;
        let (node, c) = on(node, Registrations::Known(vec![gh]), c);
        let o = run(c).await;
        assert_eq!(o.result, Ok(0));
        assert!(
            said(&o).contains(&format!("{CI_BIN} (OS user ci)")),
            "{}",
            said(&o)
        );
        assert!(node.ran().is_empty() && agreed(&o).is_empty());
        assert_eq!(node.text(CI_BIN), OLD);
    }
}

#[tokio::test(start_paused = true)]
async fn a_broker_service_on_the_new_version_gets_no_advice() {
    for no_elevate in [true, false] {
        let mut c = service_case();
        c.service_old = false;
        c.no_elevate = no_elevate;
        let o = run(c).await;
        assert_eq!(o.result, Ok(0));
        assert!(!said(&o).contains("broker service"), "{}", said(&o));
    }
}

#[test]
fn a_version_is_judged_against_the_new_one() {
    assert_eq!(age(None, "0.1.1"), Age::Unknown);
    assert_eq!(age(Some("0.1.1"), "0.1.1"), Age::Current);
    assert_eq!(age(Some("0.1.1-rc1"), "0.1.1"), Age::Old);
    assert_eq!(age(Some("0.1.0"), "0.1.1"), Age::Old);
    assert_eq!(age(Some("0.10.0"), "0.9.0"), Age::Newer);
}

#[test]
fn only_roles_that_run_from_the_copy_are_named() {
    let listed = "/b/localrunner hub run --background\n\
        /b/localrunner --state-dir /s runner run --name box\n\
        /b/localrunner slot acquire gh --log /x\n\
        /b/localrunner-old broker run\n\
        /c/localrunner broker run\n";
    assert_eq!(
        roles_running(listed, Path::new("/b/localrunner")),
        ["hub", "runner box"]
    );
}

#[test]
fn sudo_runs_as_the_owner_and_never_asks_without_a_terminal() {
    let name = |uid: u32| format!("user{uid}");
    assert_eq!(
        sudo_args(&As::Uid(7), name, true, &["ps"]),
        ["-u", "user7", "-H", "--", "ps"]
    );
    assert_eq!(
        sudo_args(&As::Root, name, false, &["ls"]),
        ["-n", "--", "ls"]
    );
}

#[tokio::test]
async fn work_past_its_limit_is_stopped_and_its_own_result_is_used() {
    let (stop, stopped) = mpsc::channel();
    let work = move || {
        stopped.recv().unwrap();
        "what was done"
    };
    let ends_by_itself = Duration::MAX;
    let stop = || stop.send(()).unwrap();
    let done = within_or_stopped(Duration::ZERO, ends_by_itself, work, stop).await;
    assert_eq!(done, (Some("what was done"), true));
}

#[tokio::test]
async fn work_that_cannot_be_stopped_is_given_up() {
    let (_end, ended) = mpsc::channel::<()>();
    let work = move || ended.recv().is_ok();
    let done = within_or_stopped(Duration::ZERO, Duration::ZERO, work, || ()).await;
    assert_eq!(done, (None, true));
}

#[cfg(unix)]
#[test]
fn a_replacement_under_way_is_stopped_and_leaves_the_old_file() {
    let dir = TempDir::new("upgrade-copy-stopped");
    let at = |name: &str| dir.path().join(name);
    for fifo in ["began", "go"] {
        let made = std::process::Command::new("mkfifo").arg(at(fifo)).status();
        assert!(made.unwrap().success());
    }
    let new = format!(
        "#!/bin/sh\necho > '{}'\nread -r x < '{}'\necho 'localrunner 0.1.1 (protocol 1.0)'\n",
        at("began").display(),
        at("go").display()
    );
    put(&at("new"), &new);
    put(&at("localrunner"), "old");
    let chmod = std::process::Command::new("chmod")
        .arg("755")
        .arg(at("localrunner"))
        .status();
    assert!(chmod.unwrap().success());
    let machine = OsMachine::default();
    let (m, path, source) = (machine.clone(), at("localrunner"), at("new"));
    let size = new.len().to_string();
    let replacing = std::thread::spawn(move || {
        let path = path.display().to_string();
        let argv = ["sh", "-c", REPLACE, "sh", &path, &size, "0.1.1"];
        m.run_as(&As::Uid(m.me()), &argv, Input::File(&source))
    });
    std::fs::read(at("began")).unwrap();
    machine.stop();
    std::fs::write(at("go"), "\n").unwrap();
    let ended = replacing.join().unwrap();
    assert_eq!(ended, Err("the time limit has passed".to_string()));
    assert_eq!(text(&at("localrunner")), "old");
    assert_eq!(names_in(dir.path()), ["began", "go", "localrunner", "new"]);
}

#[cfg(unix)]
fn replace_with(path: &Path, text: &str, version: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("sh")
        .args(["-c", REPLACE, "sh"])
        .arg(path)
        .args([&text.len().to_string(), version])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[cfg(unix)]
#[test]
fn the_script_replaces_the_file_and_keeps_its_mode_and_its_link() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("upgrade-copy-script");
    let (real, link) = (dir.path().join("real one"), dir.path().join("link"));
    put(&real, "old");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o550)).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let new = "#!/bin/sh\necho 'localrunner 0.1.1 (protocol 1.0)'\n";
    let ran = replace_with(&link, new, "0.1.1");
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(text(&real), new);
    assert!(link.symlink_metadata().unwrap().is_symlink());
    let mode = std::fs::metadata(&real).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o550);
    assert_eq!(names_in(dir.path()), ["link", "real one"]);
}

#[cfg(unix)]
#[test]
fn the_script_keeps_the_old_file_when_the_new_one_is_another_version_or_cut() {
    let dir = TempDir::new("upgrade-copy-refused");
    let file = dir.path().join("localrunner");
    put(&file, "old");
    std::process::Command::new("chmod")
        .arg("755")
        .arg(&file)
        .status()
        .unwrap();
    let other = "#!/bin/sh\necho 'localrunner 0.1.10 (protocol 1.0)'\n";
    let ran = replace_with(&file, other, "0.1.1");
    assert!(String::from_utf8_lossy(&ran.stderr).contains("does not report version 0.1.1"));
    assert!(!ran.status.success());
    assert_eq!(text(&file), "old");
    assert_eq!(names_in(dir.path()), ["localrunner"]);
}

fn judged(
    node: &Node,
    hook_uid: u32,
    copy_uid: u32,
    text: &str,
    rights: bool,
) -> Option<OwnersCopy> {
    node.put("/srv/a/hooks/job-started.sh", hook_uid, "");
    node.put(CI_BIN, copy_uid, text);
    owners_copy(
        node,
        Path::new("/srv/a/hooks/job-started.sh"),
        &installed_binary(),
        Path::new(CI_BIN),
        rights,
    )
}

#[test]
fn an_identical_copy_of_the_hooks_owner_is_not_run() {
    let node = Node::new();
    assert_eq!(
        judged(&node, CI, CI, OLD, true),
        Some(OwnersCopy::Identical)
    );
    assert!(node.ran.lock().unwrap().is_empty());
}

#[test]
fn another_copy_of_the_hooks_owner_tells_its_version_as_that_user() {
    let node = Node::new();
    assert_eq!(
        judged(&node, CI, CI, NEW, true),
        Some(OwnersCopy::Version("0.1.1".into()))
    );
    let ran = node.ran.lock().unwrap().clone();
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert!(ran[0].starts_with("ci: version of"), "{ran:?}");
}

#[test]
fn a_copy_that_does_not_run_and_one_without_rights_are_unread() {
    let node = Node::new();
    let found = judged(&node, CI, CI, BROKEN, true);
    assert!(matches!(found, Some(OwnersCopy::Unread(_))), "{found:?}");
    let node = Node::new();
    let found = judged(&node, CI, CI, NEW, false);
    assert!(matches!(found, Some(OwnersCopy::Unread(_))), "{found:?}");
    assert!(node.ran.lock().unwrap().is_empty());
}

#[test]
fn a_copy_is_never_run_as_root_or_when_the_hooks_owner_does_not_own_it() {
    let node = Node::new();
    let found = judged(&node, 0, 0, NEW, true);
    assert!(matches!(found, Some(OwnersCopy::Unread(_))), "{found:?}");
    assert_eq!(judged(&node, CI, DEV, OLD, true), None);
    assert_eq!(judged(&node, ALEX, ALEX, OLD, true), None);
    assert!(node.ran.lock().unwrap().is_empty());
}

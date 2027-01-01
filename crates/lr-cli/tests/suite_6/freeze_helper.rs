use super::actions_freeze::{Broker, Machine};
use crate::common::loopback::layout;
use crate::common::TempDir;
use clap::Parser;
use lr_abstractions::{Clock, Frame, Listener};
use lr_cli::actions_runner::helper::{self, HelperFiles, RETRY};
use lr_cli::actions_runner::helper_control::{
    after_upgrade, helper_binary, refresh_daemon, stop, turn_off_daemon, turn_on, turn_on_daemon,
    HelperDaemon, HelperHost,
};
use lr_cli::actions_runner::{record, OsProcessTable, ProcessTable};
use lr_cli::broker_local::{self, BrokerLink};
use lr_cli::commands::unmanaged_cmd::{run_for, Reported};
use lr_cli::commands::upgrade_hooks::{Registration, Registrations};
use lr_cli::commands::{Cli, Command};
use lr_cli::doctor::{freeze_checks, left_frozen_checks, Status};
use lr_cli::os_service::autostart::{daemon_on, daemon_state_dir};
use lr_cli::os_service::plans::{
    autostart_off, autostart_on, autostart_start, points_at, AutostartInputs, Entry,
};
use lr_cli::os_service::{Action, Os, System};
use lr_cli::paths::Layout;
use lr_cli::render::Level;
use lr_exec::{RunState, SystemClock};
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, FreezeMode, FreezeState, HubToBroker, ReadAnswer, ReadReply, RunnerInfo,
    RunnerKind, UnmanagedDone, UnmanagedInfo, UnmanagedKind, UnmanagedState, Welcome,
    HEARTBEAT_INTERVAL_S, PROTOCOL_VERSION,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const HANG: Duration = Duration::from_secs(20);
const VERSION: &str = env!("CARGO_PKG_VERSION");

async fn no_broker() -> Result<BrokerLink, String> {
    Err("no broker".into())
}

struct Helper {
    said: mpsc::UnboundedReceiver<String>,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<bool, String>>,
}

impl Helper {
    fn start(m: &Machine, files: HelperFiles, layout: Option<Layout>) -> Helper {
        let (tell, said) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let (table, clock) = (m.table.clone(), Arc::new(m.clock.clone()));
        let task = tokio::spawn(async move {
            let connect = || {
                let layout = layout.clone();
                async move {
                    match layout {
                        Some(layout) => broker_local::open(&layout).await,
                        None => no_broker().await,
                    }
                }
            };
            let mut say = |line: String| {
                let _ = tell.send(line);
            };
            let stop = async {
                let _ = stopped.await;
            };
            helper::run_with(&files, table, clock, connect, &mut say, stop).await
        });
        Helper {
            said,
            stop: Some(stop),
            task,
        }
    }

    async fn says(&mut self, what: &str) -> String {
        let wait = async {
            while let Some(line) = self.said.recv().await {
                if line.contains(what) {
                    return line;
                }
            }
            panic!("the helper never said {what}");
        };
        tokio::time::timeout(HANG, wait).await.expect(what)
    }

    async fn ends(&mut self) -> Result<bool, String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        (&mut self.task).await.unwrap()
    }
}

fn files(m: &Machine) -> HelperFiles {
    HelperFiles::in_dir(m.record().parent().unwrap())
}

#[tokio::test]
async fn a_helper_lets_go_what_an_earlier_one_left_frozen_also_without_a_broker() {
    let m = Machine::new();
    m.runner("a", 11);
    m.left_frozen("a", 11);
    let mut h = Helper::start(&m, files(&m), None);
    h.says("listener 11 runs again").await;
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert_eq!(h.ends().await, Ok(true));
    assert!(m.recorded().is_empty());
}

#[tokio::test]
async fn a_helper_that_leaves_a_listener_frozen_ends_with_an_error() {
    let m = Machine::new();
    m.runner("a", 11);
    m.left_frozen("a", 11);
    *m.table.refuse_resume.lock().unwrap() = true;
    let mut h = Helper::start(&m, files(&m), None);
    h.says("no broker").await;
    let e = h.ends().await.unwrap_err();
    assert!(e.contains("a (pid 11)"), "{e}");
    assert_eq!(m.recorded(), [11], "the next helper tries again");
}

#[tokio::test]
async fn a_helper_comes_back_to_a_broker_that_went_away_and_a_stop_lets_go() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let layout = layout(&m.dir);
    layout.prepare_ipc().unwrap();
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .unwrap();
    let broker = Broker { listener };
    let mut h = Helper::start(&m, files(&m), Some(layout));
    let conn = tokio::time::timeout(HANG, broker.accept())
        .await
        .expect("the helper connects");
    conn.paused(std::slice::from_ref(&a)).await;
    h.says("listener 11 is frozen").await;
    conn.0.close().await;
    h.says("listener 11 runs again").await;
    h.says("the broker is gone").await;
    m.clock.wait_for_sleepers(2).await;
    m.clock.advance(RETRY);
    let conn = tokio::time::timeout(HANG, broker.accept())
        .await
        .expect("the helper connects again");
    h.says("the broker answers again").await;
    conn.paused(&[a]).await;
    h.says("listener 11 is frozen").await;
    assert_eq!(h.ends().await, Ok(true));
    assert_eq!(m.table.state_of(11), RunState::Running);
}

#[tokio::test]
async fn a_helper_does_not_say_again_of_a_broker_it_reaches_for_the_first_time() {
    let m = Machine::new();
    let layout = layout(&m.dir);
    layout.prepare_ipc().unwrap();
    let mut h = Helper::start(&m, files(&m), Some(layout.clone()));
    m.clock.wait_for_sleepers(2).await;
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .unwrap();
    let broker = Broker { listener };
    m.clock.advance(RETRY);
    let _conn = tokio::time::timeout(HANG, broker.accept())
        .await
        .expect("the helper connects");
    assert_eq!(h.says("answers").await, "the broker answers");
    h.ends().await.unwrap();
}

#[tokio::test]
async fn one_helper_of_an_installation_runs_at_a_time() {
    let m = Machine::new();
    let mut first = Helper::start(&m, files(&m), None);
    first.says("no broker").await;
    assert!(files(&m).runs());
    let mut second = Helper::start(&m, files(&m), None);
    assert_eq!((&mut second.task).await.unwrap(), Ok(false));
    assert!(files(&m).runs(), "the first one goes on");
    assert_eq!(files(&m).info().unwrap().version, VERSION);
    first.ends().await.unwrap();
    assert!(!files(&m).runs());
    assert_eq!(files(&m).info(), None);
}

#[tokio::test]
async fn a_helper_that_is_asked_to_stop_lets_go_and_ends() {
    let m = Machine::new();
    m.runner("a", 11);
    let f = files(&m);
    let mut h = Helper::start(&m, f.clone(), None);
    h.says("no broker").await;
    let (table, clock) = (m.table.clone(), m.clock.clone());
    let asked =
        tokio::task::spawn_blocking(move || stop(&f, table, Arc::new(SystemClock), HANG).unwrap());
    let beat = async {
        loop {
            clock.advance(Duration::from_secs(1));
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        lines = asked => assert!(lines.unwrap().is_empty()),
        _ = beat => {}
    }
    assert_eq!((&mut h.task).await.unwrap(), Ok(true));
}

#[test]
fn what_a_killed_helper_left_frozen_is_let_go_by_the_command_that_stops_it() {
    let m = Machine::new();
    m.runner("a", 11);
    m.left_frozen("a", 11);
    let lines = stop(&files(&m), m.table.clone(), Arc::new(m.clock.clone()), HANG).unwrap();
    assert!(lines[0].contains("listener 11 runs again"), "{lines:?}");
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert!(record::read(&m.record()).unwrap().is_empty());
}

fn inputs(os: Os, dir: &Path) -> AutostartInputs {
    AutostartInputs {
        os,
        exe: PathBuf::from("/opt/bin/localrunner"),
        entry: Entry::Freezer,
        state_dir: dir.to_path_buf(),
        config_dir: None,
        home: dir.join("home"),
        uid: 1000,
        user: r"PC\alex".into(),
        principal: "S-1-5-21-1-2-3-1001".into(),
    }
}

fn plan_text(os: Os) -> String {
    let i = inputs(os, Path::new("/home/alex/state"));
    let mut plan = lr_cli::os_service::plans::autostart_on(&i);
    plan.extend(autostart_start(&i));
    format!("{plan:?}")
}

#[test]
fn the_helper_starts_at_login_and_now_and_again_after_a_crash() {
    for (os, parts) in [
        (
            Os::Windows,
            [
                "unmanaged helper run --background --state-dir",
                "Al.LocalRunner freezer S-1-5-21-1-2-3-1001",
                "/Run",
                "RestartOnFailure",
            ],
        ),
        (
            Os::Linux,
            [
                "\\\"unmanaged\\\" \\\"helper\\\" \\\"run\\\" \\\"--background\\\"",
                "al-localrunner-freezer.service",
                "\"restart\"",
                "Restart=always",
            ],
        ),
        (
            Os::MacOs,
            [
                "<string>helper</string>",
                "com.al-localrunner.freezer",
                "bootstrap",
                "<key>KeepAlive</key>",
            ],
        ),
    ] {
        let text = plan_text(os);
        for part in parts {
            assert!(text.contains(part), "{os:?}: no {part} in {text}");
        }
    }
}

#[test]
fn a_dead_helper_is_started_again_however_often_it_died() {
    let written = |os| {
        autostart_on(&inputs(os, Path::new("/home/alex/state")))
            .into_iter()
            .find_map(|a| match a {
                Action::WriteFile { contents, .. } | Action::WriteUtf16 { contents, .. } => {
                    Some(contents)
                }
                _ => None,
            })
            .unwrap()
    };
    let unit = written(Os::Linux);
    let (head, service) = unit.split_once("[Service]\n").unwrap();
    assert!(head.contains("\nStartLimitIntervalSec=0\n"), "{unit}");
    assert!(
        service.contains("\nRestart=always\nRestartSec=5\n"),
        "{unit}"
    );
    let agent = written(Os::MacOs);
    assert!(
        agent.contains("<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>"),
        "{agent}"
    );
    let task = written(Os::Windows);
    let every_minute = "<TimeTrigger>\n      <Repetition>\n        <Interval>PT1M</Interval>\n        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n";
    assert!(task.contains(every_minute), "{task}");
    assert!(
        task.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"),
        "{task}"
    );
}

#[test]
fn removing_the_helper_also_ends_one_that_systemd_started_again_meanwhile() {
    let plan = autostart_off(&inputs(Os::Linux, Path::new("/home/alex/state")));
    let Action::Run { args, .. } = &plan[0] else {
        panic!("{plan:?}");
    };
    assert_eq!(
        args[..],
        [
            "--user",
            "disable",
            "--now",
            "al-localrunner-freezer.service"
        ]
    );
}

/// A system whose last action starts a helper, which takes the lock of `files`.
struct Starts {
    files: HelperFiles,
    done: Mutex<Vec<String>>,
    actions: Mutex<Vec<Action>>,
    lock: Mutex<Option<helper::Hold>>,
    starts: bool,
}

impl Starts {
    fn new(files: &HelperFiles, starts: bool) -> Starts {
        Starts {
            files: files.clone(),
            done: Mutex::default(),
            actions: Mutex::default(),
            lock: Mutex::default(),
            starts,
        }
    }
}

impl System for Starts {
    fn apply(&self, action: &Action) -> Result<(), String> {
        let text = action.to_string();
        if self.starts && (text.contains("restart") || text.contains("bootstrap system")) {
            *self.lock.lock().unwrap() = self.files.hold(VERSION).unwrap();
        }
        self.done.lock().unwrap().push(text);
        self.actions.lock().unwrap().push(action.clone());
        Ok(())
    }
}

type Freeze = (Arc<dyn ProcessTable>, Arc<dyn Clock>);

fn os_freeze() -> Freeze {
    (Arc::new(OsProcessTable), Arc::new(SystemClock))
}

#[test]
fn what_a_replaced_helper_left_frozen_is_let_go_also_when_the_new_one_does_not_start() {
    let m = Machine::new();
    m.runner("a", 11);
    m.left_frozen("a", 11);
    let i = inputs(Os::Linux, &m.runner_dir("state"));
    let system = Starts::new(&files(&m), false);
    let freeze: Freeze = (m.table.clone(), Arc::new(m.clock.clone()));
    let e = turn_on(
        &files(&m),
        &i,
        &system,
        None,
        VERSION,
        freeze,
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(e.contains("did not start"), "{e}");
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert!(m.recorded().is_empty());
}

#[test]
fn a_listener_that_cannot_be_let_go_does_not_keep_the_new_helper_from_starting() {
    let m = Machine::new();
    m.runner("a", 11);
    m.left_frozen("a", 11);
    *m.table.refuse_resume.lock().unwrap() = true;
    let i = inputs(Os::Linux, &m.runner_dir("state"));
    let freeze = || -> Freeze { (m.table.clone(), Arc::new(m.clock.clone())) };
    let dead = Starts::new(&files(&m), false);
    let e = turn_on(
        &files(&m),
        &i,
        &dead,
        None,
        VERSION,
        freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(
        e.contains("did not start") && e.contains("listener 11 stays frozen"),
        "{e}"
    );
    let system = Starts::new(&files(&m), true);
    assert_eq!(
        turn_on(&files(&m), &i, &system, None, VERSION, freeze(), HANG),
        Ok(true)
    );
    assert_eq!(m.recorded(), [11], "the new helper tries again");
}

#[test]
fn turning_the_helper_on_installs_and_starts_it_once() {
    let dir = TempDir::new("helper-on");
    let files = HelperFiles::in_dir(dir.path());
    let i = inputs(Os::Linux, dir.path());
    let system = Starts::new(&files, true);
    let first = turn_on(&files, &i, &system, None, VERSION, os_freeze(), HANG).unwrap();
    assert!(first, "it was started");
    let unit = lr_cli::os_service::plans::autostart_on(&i)
        .into_iter()
        .find_map(|a| match a {
            Action::WriteFile { contents, .. } => Some(contents),
            _ => None,
        })
        .unwrap();
    assert!(points_at(&unit, &i));
    let again = Starts::new(&files, true);
    assert_eq!(
        turn_on(&files, &i, &again, Some(&unit), VERSION, os_freeze(), HANG),
        Ok(false),
        "it runs already"
    );
    assert!(again.done.lock().unwrap().is_empty());
}

#[test]
fn a_helper_that_does_not_start_is_an_error() {
    let dir = TempDir::new("helper-dead");
    let files = HelperFiles::in_dir(dir.path());
    let i = inputs(Os::Linux, dir.path());
    let system = Starts::new(&files, false);
    let e = turn_on(
        &files,
        &i,
        &system,
        None,
        VERSION,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(e.contains("did not start"), "{e}");
}

#[test]
fn the_helper_of_another_installation_is_left_alone() {
    let dir = TempDir::new("helper-foreign");
    let files = HelperFiles::in_dir(dir.path());
    let i = inputs(Os::Linux, dir.path());
    let other = "[Service]\nExecStart=\"/opt/bin/localrunner\" \"unmanaged\" \"helper\" \"run\" \"--background\" \"--state-dir\" \"/elsewhere\"\n";
    let system = Starts::new(&files, true);
    let e = turn_on(&files, &i, &system, Some(other), VERSION, os_freeze(), HANG).unwrap_err();
    assert!(e.contains("another installation"), "{e}");
    assert!(system.done.lock().unwrap().is_empty());
}

struct NoGui(Starts);

impl System for NoGui {
    fn apply(&self, action: &Action) -> Result<(), String> {
        self.0.apply(action)?;
        match action.to_string().contains("print gui/") {
            true => Err("Domain does not support specified action".into()),
            false => Ok(()),
        }
    }
}

#[test]
fn a_mac_user_without_a_gui_session_is_told_the_root_command_and_nothing_is_written() {
    let dir = TempDir::new("helper-no-gui");
    let files = HelperFiles::in_dir(dir.path());
    let mut i = inputs(Os::MacOs, dir.path());
    i.user = "ci".into();
    let system = NoGui(Starts::new(&files, false));
    let e = turn_on(
        &files,
        &i,
        &system,
        None,
        VERSION,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(
        e.contains("sudo /opt/bin/localrunner unmanaged helper on --user ci"),
        "{e}"
    );
    let done = system.0.done.lock().unwrap();
    assert!(
        done.iter().all(|a| a.contains("print gui/1000")),
        "{done:?}"
    );
}

#[test]
fn a_mac_user_without_a_gui_session_keeps_the_agent_that_is_there() {
    let dir = TempDir::new("helper-no-gui-kept");
    let files = HelperFiles::in_dir(dir.path());
    let mut i = inputs(Os::MacOs, dir.path());
    i.user = "ci".into();
    let agent = autostart_on(&i)
        .into_iter()
        .find_map(|a| match a {
            Action::WriteFile { contents, .. } => Some(contents),
            _ => None,
        })
        .unwrap();
    let system = NoGui(Starts::new(&files, false));
    let e = turn_on(
        &files,
        &i,
        &system,
        Some(&agent),
        VERSION,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(e.contains("no GUI session"), "{e}");
    let done = system.0.done.lock().unwrap();
    assert!(
        done.iter().all(|a| a.contains("print gui/1000")),
        "{done:?}"
    );
}

#[test]
fn the_root_command_keeps_the_configuration_directory() {
    let dir = TempDir::new("helper-daemon-config");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let mut i = mac_daemon(dir.path());
    i.config_dir = Some(PathBuf::from("/etc/lr"));
    let e = turn_on_daemon(
        &files,
        &i,
        &system,
        &|_| true,
        None,
        &[],
        None,
        VERSION,
        false,
        os_freeze(),
        HANG,
    )
    .unwrap_err();
    assert!(e.contains("--config-dir /etc/lr"), "{e}");
}

fn mac_daemon(dir: &Path) -> AutostartInputs {
    let mut i = inputs(Os::MacOs, dir);
    i.user = "ci".into();
    i
}

fn written(done: &[String]) -> bool {
    done.iter().any(|a| a.contains("LaunchDaemons"))
}

#[test]
fn a_daemon_helper_needs_root_and_without_it_nothing_is_touched() {
    let dir = TempDir::new("helper-daemon-rights");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let i = mac_daemon(dir.path());
    let e = turn_on_daemon(
        &files,
        &i,
        &system,
        &|_| true,
        None,
        &[],
        None,
        VERSION,
        false,
        os_freeze(),
        HANG,
    )
    .unwrap_err();
    assert!(
        e.contains("sudo /opt/bin/localrunner unmanaged helper on --user ci"),
        "{e}"
    );
    let installed = daemon_text(&i);
    let e = turn_off_daemon(&files, &i, &system, &installed, &[], false, os_freeze()).unwrap_err();
    assert!(
        e.contains("sudo /opt/bin/localrunner unmanaged helper off --user ci"),
        "{e}"
    );
    assert!(system.done.lock().unwrap().is_empty());
}

fn daemon_text(i: &AutostartInputs) -> String {
    daemon_on(i)
        .into_iter()
        .find_map(|a| match a {
            Action::WriteFile { contents, .. } => Some(contents),
            _ => None,
        })
        .unwrap()
}

#[test]
fn root_sets_up_a_daemon_helper_that_runs_as_the_user_and_removes_it() {
    let dir = TempDir::new("helper-daemon");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let i = mac_daemon(dir.path());
    let started = turn_on_daemon(
        &files,
        &i,
        &system,
        &|_| true,
        None,
        &[],
        None,
        VERSION,
        true,
        os_freeze(),
        HANG,
    );
    assert_eq!(started, Ok(true));
    assert!(written(&system.done.lock().unwrap()));
    let plist = daemon_text(&i);
    for part in [
        "<key>UserName</key>\n  <string>ci</string>",
        "<string>com.al-localrunner.freezer.ci</string>",
        "<key>HOME</key>",
        "<key>KeepAlive</key>\n  <true/>",
        "<string>helper</string>",
    ] {
        assert!(plist.contains(part), "no {part} in {plist}");
    }
    assert!(points_at(&plist, &i));
    assert_eq!(daemon_state_dir(&plist), Some(i.state_dir.clone()));
    drop(system);
    let again = Starts::new(&files, true);
    let runs = turn_on_daemon(
        &files,
        &i,
        &again,
        &|_| true,
        Some(&plist),
        &[],
        None,
        VERSION,
        true,
        os_freeze(),
        HANG,
    );
    assert_eq!(runs, Ok(true), "a repeated run takes the new copy");
    assert_eq!(refresh_daemon(&files, &i, &plist, VERSION, HANG), Ok(false));
    drop(again);
    let off = Starts::new(&files, false);
    let lines = turn_off_daemon(&files, &i, &off, &plist, &[], true, os_freeze()).unwrap();
    assert!(lines.last().unwrap().contains("removed"), "{lines:?}");
    let done = off.done.lock().unwrap();
    assert!(
        done.iter()
            .any(|a| a.contains("bootout system/com.al-localrunner.freezer.ci")),
        "{done:?}"
    );
    assert!(written(&done), "{done:?}");
}

#[test]
fn a_daemon_helper_that_does_not_start_is_removed_again() {
    let dir = TempDir::new("helper-daemon-dead");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, false);
    let e = turn_on_daemon(
        &files,
        &mac_daemon(dir.path()),
        &system,
        &|_| true,
        None,
        &[],
        None,
        VERSION,
        true,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(e.contains("did not start"), "{e}");
    let done = system.done.lock().unwrap();
    let removed = &done[done.len() - 2..];
    assert!(
        removed[0].contains("LaunchDaemons") && removed[1].contains("remove directory"),
        "{done:?}"
    );
}

#[test]
fn the_user_of_a_daemon_helper_of_another_binary_is_told_the_root_command() {
    let dir = TempDir::new("helper-daemon-moved");
    let files = HelperFiles::in_dir(dir.path());
    let i = mac_daemon(dir.path());
    let mut moved = i.clone();
    moved.exe = PathBuf::from("/elsewhere/localrunner");
    let e = refresh_daemon(&files, &i, &daemon_text(&moved), VERSION, HANG).unwrap_err();
    assert!(e.contains("unmanaged helper on --user ci"), "{e}");
}

#[test]
fn the_user_of_a_daemon_helper_is_named_on_the_command_line() {
    for switch in ["on", "off"] {
        let cli =
            Cli::try_parse_from(["localrunner", "unmanaged", "helper", switch, "--user", "ci"])
                .unwrap();
        assert!(matches!(cli.command, Command::Unmanaged { .. }));
    }
}

#[test]
fn an_upgrade_names_every_runner_that_no_helper_covers() {
    let dir = TempDir::new("helper-uncovered");
    let layout = layout(&dir);
    let found = Registrations::Known(vec![
        registration("alpha", true),
        registration("off", false),
        registration("beta", true),
    ]);
    let host = FakeHost {
        fails: true,
        ..FakeHost::default()
    };
    let lines = after_upgrade(&host, &layout, Path::new("/opt/lr/localrunner"), &found);
    let [(Level::Warn, line)] = &lines[..] else {
        panic!("{lines:?}");
    };
    assert!(line.contains("alpha, beta"), "{line}");
    assert!(!line.contains("off"), "{line}");
}

#[cfg(unix)]
#[test]
fn a_runner_directory_that_cannot_be_read_belongs_to_another_user() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = TempDir::new("helper-unreadable");
    let home = dir.path().join("ci");
    let runner = home.join("actions-runner");
    std::fs::create_dir_all(&runner).unwrap();
    let mode = |bits| std::fs::set_permissions(&home, std::fs::Permissions::from_mode(bits));
    mode(0o000).unwrap();
    let owner =
        lr_cli::unmanaged_hooks::other_owner(&runner, Path::new("/opt/lr/localrunner"), None);
    let missing = lr_cli::unmanaged_hooks::other_owner(
        &dir.path().join("gone"),
        Path::new("/opt/lr/localrunner"),
        None,
    );
    mode(0o700).unwrap();
    assert!(owner.is_some());
    assert!(missing.is_none());
}

#[derive(Default)]
struct FakeHost {
    calls: Mutex<Vec<String>>,
    container: bool,
    other: Option<String>,
    fails: bool,
}

impl FakeHost {
    fn call(&self, what: &str) -> Result<Vec<String>, String> {
        self.calls.lock().unwrap().push(what.into());
        match self.fails {
            true => Err("no user session".into()),
            false => Ok(vec![format!("helper {what}")]),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl HelperHost for FakeHost {
    fn in_container(&self) -> bool {
        self.container
    }
    fn other_user(&self, _dir: &Path) -> Option<String> {
        self.other.clone()
    }
    fn turn_on(&self, _layout: &Layout, exe: &Path) -> Result<Vec<String>, String> {
        self.call(&format!("on {}", exe.display()))
    }
    fn turn_off(&self, _layout: &Layout) -> Result<Vec<String>, String> {
        self.call("off")
    }
}

fn registered(name: &str, freeze: FreezeState) -> RunnerInfo {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "online": true,
        "caps": { "platforms": [], "mem_mb": 1, "cpu": 1, "disk_mb": 0, "programs": [], "tags": [], "services": {} },
        "last_seen": null,
        "free_mem_mb": 0,
        "free_cpu": 0,
        "held_tags": [],
        "services": [],
        "unmet": []
    }))
    .map(|mut r: RunnerInfo| {
        r.kind = Some(RunnerKind::Unmanaged);
        r.unmanaged = Some(UnmanagedInfo {
            kind: UnmanagedKind::Actions,
            dir: Some("/opt/runner".into()),
            ttl_s: 60,
            state: UnmanagedState::Idle,
            held_since: None,
            hooks_seen_at: None,
            last_hook: None,
            label: None,
            freeze: Some(freeze),
        });
        r
    })
    .unwrap()
}

async fn answer(listener: &IpcListener, reply: BrokerToHub) -> HubToBroker {
    let t = listener.accept().await.unwrap();
    t.recv().await.unwrap();
    let send = |m: BrokerToHub| Frame::json(&m).unwrap();
    t.send(send(BrokerToHub::Welcome(Welcome {
        version: PROTOCOL_VERSION,
        zone: None,
        heartbeat_s: HEARTBEAT_INTERVAL_S,
        broker_lost_kill_s: None,
        broker_version: None,
        exclusive_dir: false,
        variant_programs: false,
        speed_formulas: false,
    })))
    .await
    .unwrap();
    let frame = t.recv().await.unwrap();
    t.send(send(reply)).await.unwrap();
    let _ = t.recv().await;
    lr_proto::decode(frame.as_bytes()).unwrap()
}

/// Runs `unmanaged <args>` against a broker that lists `left` afterwards; the answer has the
/// request the broker got.
async fn unmanaged(
    host: &FakeHost,
    args: &[&str],
    left: Vec<RunnerInfo>,
) -> (Reported, HubToBroker) {
    let dir = TempDir::new("helper-cmd");
    let runner = dir.path().join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    let layout = layout(&dir);
    layout.prepare_ipc().unwrap();
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .unwrap();
    let runner = runner.display().to_string();
    let mut argv = vec!["localrunner", "unmanaged"];
    argv.extend(
        args.iter()
            .map(|a| if *a == "DIR" { runner.as_str() } else { a }),
    );
    let Command::Unmanaged { action } = Cli::try_parse_from(argv).unwrap().command else {
        panic!("not unmanaged");
    };
    let done = BrokerToHub::UnmanagedDone(UnmanagedDone {
        name: "ci".into(),
        warnings: Vec::new(),
        dir: None,
    });
    let list = BrokerToHub::ReadReply(ReadAnswer {
        req: 1,
        reply: ReadReply::Runners {
            runners: left,
            pools: Vec::new(),
        },
    });
    let exe = Path::new("/opt/lr/localrunner");
    let cmd = run_for(
        &layout,
        host,
        exe,
        Os::current(),
        action,
        None,
        None,
        None,
        None,
    );
    let (tell, first) = tokio::sync::oneshot::channel();
    let broker = async {
        tell.send(answer(&listener, done).await).unwrap();
        let listed = answer(&listener, list).await;
        assert!(matches!(listed, HubToBroker::Read(_)), "{listed:?}");
        std::future::pending::<()>().await
    };
    let ended = async {
        tokio::select! {
            (out, asked) = async { tokio::join!(cmd, first) } => {
                (out, asked.expect("a request to the broker"))
            }
            _ = broker => unreachable!(),
        }
    };
    tokio::time::timeout(HANG, ended)
        .await
        .expect("the command never ended")
}

fn freeze_of(msg: &HubToBroker) -> Option<FreezeMode> {
    match msg {
        HubToBroker::UnmanagedAdd(a) => a.freeze,
        other => panic!("not an add: {other:?}"),
    }
}

const ADD: [&str; 4] = ["add", "ci", "--dir", "DIR"];

#[tokio::test]
async fn an_added_runner_gets_a_helper_that_freezes_it() {
    let host = FakeHost::default();
    let left = vec![registered("ci", FreezeState::NoHelper)];
    let (out, asked) = unmanaged(&host, &ADD, left).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(freeze_of(&asked), None);
    assert_eq!(host.calls(), ["on /opt/lr/localrunner"]);
    assert!(
        out.stdout.iter().any(|l| l.contains("helper on")),
        "{out:?}"
    );
}

#[tokio::test]
async fn the_owner_can_opt_a_runner_out_and_in_again() {
    let host = FakeHost::default();
    let mut args = ADD.to_vec();
    args.push("--no-freeze");
    let left = vec![registered("ci", FreezeState::Off)];
    let (out, asked) = unmanaged(&host, &args, left).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(freeze_of(&asked), Some(FreezeMode::Off));
    assert_eq!(host.calls(), ["off"], "nothing is left to freeze");
    let host = FakeHost::default();
    args[4] = "--freeze";
    let left = vec![registered("ci", FreezeState::NoHelper)];
    let (_, asked) = unmanaged(&host, &args, left).await;
    assert_eq!(freeze_of(&asked), Some(FreezeMode::On));
    assert_eq!(host.calls(), ["on /opt/lr/localrunner"]);
    assert!(Cli::try_parse_from([
        "localrunner",
        "unmanaged",
        "add",
        "ci",
        "--freeze",
        "--no-freeze"
    ])
    .is_err());
}

#[tokio::test]
async fn a_runner_in_a_container_is_registered_as_one_that_cannot_be_frozen() {
    let host = FakeHost {
        container: true,
        ..FakeHost::default()
    };
    let left = vec![registered("ci", FreezeState::Container)];
    let (out, asked) = unmanaged(&host, &ADD, left).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(freeze_of(&asked), Some(FreezeMode::Container));
    assert!(host.calls().is_empty(), "a container has no helper");
    assert!(
        out.stdout.iter().any(|l| l.contains("container")),
        "{out:?}"
    );
}

#[tokio::test]
async fn a_helper_that_cannot_be_set_up_is_a_warning_with_the_command() {
    let host = FakeHost {
        fails: true,
        ..FakeHost::default()
    };
    let left = vec![registered("ci", FreezeState::NoHelper)];
    let (out, _) = unmanaged(&host, &ADD, left).await;
    assert_eq!(out.code, 0, "the registration stands: {out:?}");
    let said = out.stderr.join("\n");
    assert!(
        said.contains("warning")
            && said.contains("no user session")
            && said.contains("unmanaged helper on"),
        "{said}"
    );
}

#[tokio::test]
async fn a_runner_of_another_user_is_left_to_the_helper_of_that_user() {
    let host = FakeHost {
        other: Some("runner".into()),
        ..FakeHost::default()
    };
    let left = vec![registered("ci", FreezeState::NoHelper)];
    let (out, _) = unmanaged(&host, &ADD, left).await;
    assert_eq!(out.code, 0);
    assert!(!host.calls().iter().any(|c| c.starts_with("on")));
    let said = out.stderr.join("\n");
    assert!(
        said.contains("as the OS user runner") && said.contains("unmanaged helper on"),
        "{said}"
    );
}

#[tokio::test]
async fn the_helper_goes_with_the_last_registration_it_serves() {
    for (left, calls) in [
        (vec![], vec!["off"]),
        (vec![registered("x", FreezeState::Off)], vec!["off"]),
        (vec![registered("x", FreezeState::Ready)], vec![]),
    ] {
        let host = FakeHost::default();
        let (out, _) = unmanaged(&host, &["remove", "ci"], left).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(host.calls(), calls);
    }
}

#[tokio::test]
async fn the_helper_is_turned_on_and_off_by_hand() {
    let dir = TempDir::new("helper-by-hand");
    let layout = layout(&dir);
    for (verb, call, fails) in [
        ("on", "on /opt/lr/localrunner", false),
        ("off", "off", false),
        ("on", "on /opt/lr/localrunner", true),
    ] {
        let host = FakeHost {
            fails,
            ..FakeHost::default()
        };
        let argv = ["localrunner", "unmanaged", "helper", verb];
        let Command::Unmanaged { action } = Cli::try_parse_from(argv).unwrap().command else {
            panic!("not unmanaged");
        };
        let exe = Path::new("/opt/lr/localrunner");
        let out = run_for(
            &layout,
            &host,
            exe,
            Os::current(),
            action,
            None,
            None,
            None,
            None,
        )
        .await;
        assert_eq!(host.calls(), [call]);
        assert_eq!(out.code, i32::from(fails), "{out:?}");
    }
}

fn registration(name: &str, freeze: bool) -> Registration {
    Registration {
        name: name.into(),
        dir: "/opt/runner".into(),
        ttl_s: 60,
        freeze,
    }
}

#[test]
fn an_upgrade_sets_the_helper_up_for_the_registrations_that_are_there() {
    let dir = TempDir::new("helper-upgrade");
    let layout = layout(&dir);
    let exe = Path::new("/opt/lr/localrunner");
    let run = |host: &FakeHost, found: Vec<Registration>| {
        after_upgrade(host, &layout, exe, &Registrations::Known(found))
    };
    let host = FakeHost::default();
    let lines = run(
        &host,
        vec![registration("a", true), registration("b", false)],
    );
    assert_eq!(host.calls(), ["on /opt/lr/localrunner"]);
    assert!(
        lines.iter().all(|(level, _)| *level == Level::Info),
        "{lines:?}"
    );

    let host = FakeHost::default();
    assert!(run(&host, vec![registration("b", false)]).is_empty());
    assert!(host.calls().is_empty());

    let host = FakeHost {
        fails: true,
        ..FakeHost::default()
    };
    let lines = run(&host, vec![registration("a", true)]);
    assert!(
        matches!(&lines[..], [(Level::Warn, l)] if l.contains("unmanaged helper on")),
        "{lines:?}"
    );

    let host = FakeHost {
        other: Some("runner".into()),
        ..FakeHost::default()
    };
    let lines = run(&host, vec![registration("a", true)]);
    assert!(host.calls().is_empty());
    assert!(
        matches!(&lines[..], [(Level::Warn, l)] if l.contains("as the OS user runner")),
        "{lines:?}"
    );

    let host = FakeHost {
        container: true,
        ..FakeHost::default()
    };
    assert!(run(&host, vec![registration("a", true)]).is_empty());
    assert!(host.calls().is_empty());
}

#[test]
fn doctor_names_what_a_dead_helper_left_frozen() {
    let m = Machine::new();
    m.runner("a", 11);
    m.runner("b", 12);
    m.left_frozen("a", 11);
    m.left_frozen("b", 12);
    m.table.set(12, RunState::Running);
    let found = left_frozen_checks(&files(&m), &*m.table);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].status, Status::Warn);
    assert_eq!(found[0].name, "freezing of runner a");
    assert!(
        found[0].detail.contains("11") && found[0].detail.contains("unmanaged helper on"),
        "{}",
        found[0].detail
    );
    let held = files(&m).hold(VERSION).unwrap().unwrap();
    assert!(
        left_frozen_checks(&files(&m), &*m.table).is_empty(),
        "a running helper answers for its listeners"
    );
    drop(held);
    std::fs::write(m.record(), "{").unwrap();
    let found = left_frozen_checks(&files(&m), &*m.table);
    assert_eq!(found.len(), 1, "a record that cannot be read is told too");
}

#[test]
fn doctor_warns_of_a_runner_nobody_can_freeze_and_of_one_frozen_without_a_slot() {
    let per = |runners: Vec<RunnerInfo>| vec![(lr_hub::LOCAL_BROKER.to_string(), runners)];
    for state in [FreezeState::Ready, FreezeState::Off, FreezeState::Container] {
        let found = freeze_checks(&per(vec![registered("a", state)]));
        assert!(found.iter().all(|c| c.status == Status::Ok), "{found:?}");
    }
    for state in [FreezeState::NoHelper, FreezeState::NotFound] {
        let found = freeze_checks(&per(vec![registered("a", state)]));
        assert_eq!(found[0].status, Status::Warn, "{state:?}");
        assert!(
            found[0].detail.contains("no helper can freeze this runner"),
            "{found:?}"
        );
    }
    let found = freeze_checks(&per(vec![registered("a", FreezeState::NotFound)]));
    assert!(found[0].detail.contains("not seen yet"), "{found:?}");
    let frozen = registered("a", FreezeState::Frozen);
    let found = freeze_checks(&per(vec![frozen.clone()]));
    assert_eq!(found[0].status, Status::Warn);
    assert!(found[0].detail.contains("no slot is held"), "{found:?}");
    let mut holder = registered("b", FreezeState::Ready);
    holder.unmanaged.as_mut().unwrap().state = UnmanagedState::Held;
    let found = freeze_checks(&per(vec![frozen, holder]));
    assert!(found.iter().all(|c| c.status == Status::Ok), "{found:?}");
    let left = registered("a", FreezeState::LeftFrozen);
    let found = freeze_checks(&per(vec![left.clone()]));
    assert_eq!(found[0].status, Status::Warn);
    assert!(found[0].detail.contains("may still be frozen"), "{found:?}");
    assert!(freeze_checks(&[("office".to_string(), vec![left])]).is_empty());
}

#[test]
fn a_daemon_that_does_not_start_leaves_the_agent_loaded() {
    let dir = TempDir::new("helper-daemon-keeps-agent");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, false);
    let i = mac_daemon(dir.path());
    turn_on_daemon(
        &files,
        &i,
        &system,
        &|_| true,
        None,
        &[],
        Some(&mac_daemon(dir.path())),
        VERSION,
        true,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    let done = system.done.lock().unwrap();
    let last = |needle: &str| done.iter().rposition(|a| a.contains(needle));
    let out = last("bootout gui/").expect("the agent is unloaded for the start");
    assert!(last("bootstrap gui/") > Some(out), "{done:?}");
    assert!(
        !done
            .iter()
            .any(|a| a.contains("LaunchAgents") && a.contains("remove")),
        "{done:?}"
    );
}

#[test]
fn a_running_daemon_replaces_the_agent() {
    let dir = TempDir::new("helper-daemon-takes-over");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let i = mac_daemon(dir.path());
    let started = turn_on_daemon(
        &files,
        &i,
        &system,
        &|_| true,
        None,
        &[],
        Some(&mac_daemon(dir.path())),
        VERSION,
        true,
        os_freeze(),
        HANG,
    );
    assert_eq!(started, Ok(true));
    let done = system.done.lock().unwrap();
    let removed = autostart_off(&mac_daemon(dir.path()))
        .last()
        .unwrap()
        .to_string();
    assert_eq!(done.last(), Some(&removed), "{done:?}");
}

fn plist_of(system: &Starts) -> String {
    system
        .actions
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|a| match a {
            Action::WriteFile { contents, .. } => Some(contents.clone()),
            _ => None,
        })
        .expect("a plist")
}

fn copy_plist(i: &AutostartInputs) -> String {
    let mut copy = i.clone();
    copy.exe = helper_binary(Os::MacOs);
    daemon_text(&copy)
}

fn turn_on_as_root(
    files: &HelperFiles,
    system: &Starts,
    runs: &dyn Fn(&Path) -> bool,
    definition: Option<&str>,
    within: Duration,
) -> Result<bool, String> {
    turn_on_daemon(
        files,
        &mac_daemon(&files_dir(files)),
        system,
        runs,
        definition,
        &[],
        None,
        VERSION,
        true,
        os_freeze(),
        within,
    )
}

fn files_dir(files: &HelperFiles) -> PathBuf {
    files.log().parent().unwrap().to_path_buf()
}

#[test]
fn the_daemon_runs_a_root_copy() {
    let dir = TempDir::new("helper-copy");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let check = |copy: &Path| {
        let line = format!("check {}", copy.display());
        system.done.lock().unwrap().push(line);
        true
    };
    assert_eq!(
        turn_on_as_root(&files, &system, &check, None, HANG),
        Ok(true)
    );
    let copy = helper_binary(Os::MacOs);
    let done = system.done.lock().unwrap();
    let at = |needle: &str| {
        done.iter()
            .position(|a| a.contains(needle))
            .unwrap_or_else(|| panic!("no {needle}: {done:?}"))
    };
    let replaced = at(&format!("replace {} with", copy.display()));
    let checked = at("check ");
    let stopped = at("bootout system/");
    let written = at("LaunchDaemons");
    assert!(
        replaced < checked && checked < stopped && checked < written,
        "{done:?}"
    );
    assert!(written < at("bootstrap system"), "{done:?}");
    assert!(
        plist_of(&system).contains(&format!("<string>{}</string>", copy.display())),
        "{}",
        plist_of(&system)
    );
}

#[test]
fn a_second_helper_on_updates_the_copy_and_restarts() {
    let dir = TempDir::new("helper-copy-again");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let definition = copy_plist(&mac_daemon(dir.path()));
    assert_eq!(
        turn_on_as_root(&files, &system, &|_| true, Some(&definition), HANG),
        Ok(true)
    );
    let done = system.done.lock().unwrap();
    assert!(done.iter().any(|a| a.starts_with("replace ")), "{done:?}");
    assert!(
        done.iter().any(|a| a.contains("bootstrap system")),
        "{done:?}"
    );
}

#[test]
fn a_user_who_cannot_run_the_copy_gets_no_daemon() {
    let dir = TempDir::new("helper-copy-closed");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, true);
    let e = turn_on_as_root(&files, &system, &|_| false, None, HANG).unwrap_err();
    assert_eq!(
        e,
        format!(
            "the OS user ci cannot run {}; no helper was started",
            helper_binary(Os::MacOs).display()
        )
    );
    let done = system.done.lock().unwrap();
    assert!(!done.iter().any(|a| a.contains("launchctl")), "{done:?}");
}

fn copy_removals(system: &Starts) -> usize {
    let copy = helper_binary(Os::MacOs);
    let needle = format!("remove directory {}", copy.parent().unwrap().display());
    let done = system.done.lock().unwrap();
    done.iter().filter(|a| a.contains(&needle)).count()
}

#[test]
fn a_failed_setup_removes_the_copy() {
    let dir = TempDir::new("helper-copy-failed");
    let files = HelperFiles::in_dir(dir.path());
    let closed = Starts::new(&files, true);
    turn_on_as_root(&files, &closed, &|_| false, None, HANG).unwrap_err();
    assert_eq!(
        copy_removals(&closed),
        1,
        "{:?}",
        closed.done.lock().unwrap()
    );
    let silent = Starts::new(&files, false);
    turn_on_as_root(&files, &silent, &|_| true, None, Duration::ZERO).unwrap_err();
    assert_eq!(
        copy_removals(&silent),
        1,
        "{:?}",
        silent.done.lock().unwrap()
    );
}

#[test]
fn a_failed_setup_keeps_a_copy_that_a_daemon_runs() {
    let dir = TempDir::new("helper-copy-shared");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, false);
    let others = [other_daemon("other", dir.path())];
    turn_on_daemon(
        &files,
        &mac_daemon(dir.path()),
        &system,
        &|_| true,
        None,
        &others,
        None,
        VERSION,
        true,
        os_freeze(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(copy_removals(&system), 0);
    let own = Starts::new(&files, true);
    let definition = copy_plist(&mac_daemon(dir.path()));
    turn_on_as_root(&files, &own, &|_| false, Some(&definition), HANG).unwrap_err();
    assert_eq!(copy_removals(&own), 0);
}

#[test]
fn the_start_error_names_no_missing_log() {
    let dir = TempDir::new("helper-copy-no-log");
    let files = HelperFiles::in_dir(dir.path());
    let system = Starts::new(&files, false);
    let e = turn_on_as_root(&files, &system, &|_| true, None, Duration::ZERO).unwrap_err();
    assert_eq!(e, "the helper did not start");
    std::fs::write(files.log(), "boom").unwrap();
    let e = turn_on_as_root(&files, &system, &|_| true, None, Duration::ZERO).unwrap_err();
    assert_eq!(
        e,
        format!(
            "the helper did not start; its log: {}",
            files.log().display()
        )
    );
}

#[test]
fn the_user_of_a_daemon_with_an_older_copy_is_told_the_root_command() {
    let dir = TempDir::new("helper-copy-old");
    let files = HelperFiles::in_dir(dir.path());
    let i = mac_daemon(dir.path());
    let _old = files.hold("0.0.1").unwrap().unwrap();
    let e = refresh_daemon(&files, &i, &copy_plist(&i), VERSION, Duration::ZERO).unwrap_err();
    assert!(
        e.starts_with(
            "the helper runs an older copy; run: sudo /opt/bin/localrunner unmanaged helper on --user ci"
        ),
        "{e}"
    );
}

fn other_daemon(user: &str, dir: &Path) -> HelperDaemon {
    let mut i = mac_daemon(dir);
    i.user = user.into();
    HelperDaemon {
        user: user.into(),
        definition: copy_plist(&i),
    }
}

fn turned_off(others: &[HelperDaemon], dir: &Path) -> Vec<String> {
    let files = HelperFiles::in_dir(dir);
    let system = Starts::new(&files, false);
    let i = mac_daemon(dir);
    turn_off_daemon(
        &files,
        &i,
        &system,
        &copy_plist(&i),
        others,
        true,
        os_freeze(),
    )
    .unwrap();
    let done = system.done.lock().unwrap();
    done.clone()
}

fn removes_the_copy(done: &[String]) -> bool {
    let dir = helper_binary(Os::MacOs);
    let line = format!("remove directory {}", dir.parent().unwrap().display());
    done.contains(&line)
}

#[test]
fn the_last_helper_off_removes_the_copy() {
    let dir = TempDir::new("helper-copy-last");
    let own = other_daemon("ci", dir.path());
    let done = turned_off(&[own], dir.path());
    assert!(removes_the_copy(&done), "{done:?}");
}

#[test]
fn a_helper_off_while_another_user_has_one_keeps_the_copy() {
    let dir = TempDir::new("helper-copy-shared");
    let other = other_daemon("build", dir.path());
    let done = turned_off(&[other], dir.path());
    assert!(!removes_the_copy(&done), "{done:?}");
}

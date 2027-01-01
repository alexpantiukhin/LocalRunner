use crate::common::fake_roles::{with_runner, FakeRoles};
use crate::common::TempDir;
use lr_abstractions::{BrokerStore, Frame, Listener, ReserveRow, Transport};
use lr_cli::actions_runner::helper_control::{
    daemons_refusal, helper_binary, uninstall_daemons, HelperDaemon, HelperDaemons,
};
use lr_cli::commands::down_cmd::down_with;
use lr_cli::commands::service_cmd::uninstall_service_plan;
use lr_cli::commands::setup::{
    release_held_slots, service_stays_hint, uninstall_with, ServiceRights, UninstallFlags,
};
use lr_cli::commands::upgrade_hooks::{Registration, Registrations};
use lr_cli::os_service::autostart::{daemon_on, daemon_path};
use lr_cli::os_service::plans::{AutostartInputs, Entry};
use lr_cli::os_service::{Action, Os, System};
use lr_cli::unmanaged_hooks::{write_env, write_hooks, HookFiles};
use lr_core::Timestamp;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, HubToBroker, SlotDenied, SlotReleased, Welcome, HEARTBEAT_INTERVAL_S,
    PROTOCOL_VERSION,
};
use std::future::pending;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

async fn frame(t: &dyn Transport) -> HubToBroker {
    loop {
        let frame = t.recv().await.expect("a frame of uninstall");
        let msg: HubToBroker = lr_proto::decode(frame.as_bytes()).expect("a hub message");
        if msg != HubToBroker::Heartbeat {
            return msg;
        }
    }
}

async fn say(t: &dyn Transport, msg: BrokerToHub) {
    t.send(Frame::json(&msg).unwrap()).await.unwrap();
}

fn welcome() -> BrokerToHub {
    BrokerToHub::Welcome(Welcome {
        version: PROTOCOL_VERSION,
        zone: None,
        heartbeat_s: HEARTBEAT_INTERVAL_S,
        broker_lost_kill_s: None,
        broker_version: None,
        exclusive_dir: false,
        variant_programs: false,
        speed_formulas: false,
    })
}

async fn holding_broker(listener: IpcListener, released: &Mutex<Vec<String>>) {
    loop {
        let t = listener.accept().await.expect("a connection");
        assert!(matches!(frame(t.as_ref()).await, HubToBroker::Hello(_)));
        say(t.as_ref(), welcome()).await;
        let HubToBroker::SlotRelease(release) = frame(t.as_ref()).await else {
            panic!("a release is expected");
        };
        released.lock().unwrap().push(release.name.clone());
        say(
            t.as_ref(),
            BrokerToHub::SlotReleased(SlotReleased {
                name: release.name,
                held: true,
            }),
        )
        .await;
    }
}

#[tokio::test]
async fn uninstall_releases_the_held_slot_of_a_registration_before_it_stops_the_roles() {
    let dir = TempDir::new("uninstall-slot");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let (mine, _) = runner(dir.path(), "gh", &exe);
    layout.prepare_ipc().unwrap();
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .expect("broker IPC");
    let released = Mutex::new(Vec::new());
    let system = Recorder::default();
    let stop = async {
        assert_eq!(*released.lock().unwrap(), ["gh"], "before the roles stop");
        Ok(0)
    };
    let found = Registrations::Known(vec![mine]);
    let code = tokio::select! {
        code = uninstall_with(&layout, flags(bin), NO_SERVICE, found, HelperDaemons::default(), stop, &system) => code,
        _ = holding_broker(listener, &released) => unreachable!(),
    };
    assert_eq!(code, Ok(0));
}

async fn hold_slot(layout: &lr_cli::paths::Layout, name: &str) {
    let store = lr_store::SqliteBrokerStore::open(&layout.root.join("broker.db")).unwrap();
    let row = ReserveRow {
        name: name.into(),
        mem_mb: 1,
        cpu: 1,
        tags: Vec::new(),
        exclusive: Vec::new(),
        taken_at: Timestamp(1),
        expires_at: Timestamp(u64::MAX / 2),
        slot: true,
    };
    store.put_reserve(row).await.unwrap();
}

async fn refusing_broker(listener: IpcListener) {
    loop {
        let t = listener.accept().await.expect("a connection");
        assert!(matches!(frame(t.as_ref()).await, HubToBroker::Hello(_)));
        say(t.as_ref(), welcome()).await;
        let HubToBroker::SlotRelease(release) = frame(t.as_ref()).await else {
            panic!("a release is expected");
        };
        let denied = BrokerToHub::SlotDenied(SlotDenied {
            name: release.name,
            message: "storage failed: disk full; the slot stays held".into(),
            released: false,
        });
        say(t.as_ref(), denied).await;
    }
}

#[tokio::test]
async fn uninstall_removes_nothing_when_a_held_slot_cannot_be_released() {
    for broker in [false, true] {
        let dir = TempDir::new("uninstall-slot-kept");
        let layout = with_runner(&dir);
        let exe = installed(dir.path());
        let bin = exe.parent().unwrap().to_path_buf();
        let (mine, files) = runner(dir.path(), "gh", &exe);
        let before = text(&files.started);
        hold_slot(&layout, "gh").await;
        layout.prepare_ipc().unwrap();
        let listener = match broker {
            true => Some(
                IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
                    .await
                    .expect("broker IPC"),
            ),
            false => None,
        };
        let system = Recorder::default();
        let stop = async { panic!("no role is stopped") };
        let found = Registrations::Known(vec![mine]);
        let uninstall = uninstall_with(
            &layout,
            flags(bin),
            NO_SERVICE,
            found,
            HelperDaemons::default(),
            stop,
            &system,
        );
        let code = match listener {
            Some(listener) => tokio::select! {
                code = uninstall => code,
                _ = refusing_broker(listener) => unreachable!(),
            },
            None => uninstall.await,
        };
        assert_eq!(code, Ok(1), "broker: {broker}");
        assert!(system.0.lock().unwrap().is_empty(), "broker: {broker}");
        assert_eq!(text(&files.started), before, "broker: {broker}");
    }
}

async fn broker_that_keeps(listener: IpcListener, kept: &str) {
    loop {
        let t = listener.accept().await.expect("a connection");
        assert!(matches!(frame(t.as_ref()).await, HubToBroker::Hello(_)));
        say(t.as_ref(), welcome()).await;
        let HubToBroker::SlotRelease(release) = frame(t.as_ref()).await else {
            panic!("a release is expected");
        };
        let answer = match release.name == kept {
            true => BrokerToHub::SlotDenied(SlotDenied {
                name: release.name,
                message: "storage failed: disk full; the slot stays held".into(),
                released: false,
            }),
            false => BrokerToHub::SlotReleased(SlotReleased {
                name: release.name,
                held: true,
            }),
        };
        say(t.as_ref(), answer).await;
    }
}

#[tokio::test]
async fn the_refusal_names_the_slots_that_are_already_released() {
    let dir = TempDir::new("uninstall-slot-partly");
    let layout = with_runner(&dir);
    hold_slot(&layout, "third").await;
    layout.prepare_ipc().unwrap();
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .expect("broker IPC");
    let refused = tokio::select! {
        done = release_held_slots(&layout, &["first", "second", "third"]) => done.unwrap_err(),
        _ = broker_that_keeps(listener, "third") => unreachable!(),
    };
    assert!(
        refused.contains("slot of unmanaged runner third could not be released"),
        "{refused}"
    );
    assert!(
        refused.contains("slots already released: first, second"),
        "{refused}"
    );
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Action>>);

impl System for Recorder {
    fn apply(&self, action: &Action) -> Result<(), String> {
        self.0.lock().unwrap().push(action.clone());
        Ok(())
    }
}

const NO_SERVICE: ServiceRights = ServiceRights {
    installed: false,
    elevated: false,
};

fn flags(bin: std::path::PathBuf) -> UninstallFlags {
    UninstallFlags {
        dir: Some(bin),
        ..UninstallFlags::default()
    }
}

fn none() -> Registrations {
    Registrations::Known(Vec::new())
}

fn runner(dir: &Path, name: &str, exe: &Path) -> (Registration, HookFiles) {
    let root = dir.join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".env"), "LANG=C\n").unwrap();
    let files = write_hooks(Os::current(), &root, exe, name).unwrap();
    write_env(&root, &files).unwrap();
    let registration = Registration {
        name: name.into(),
        dir: root.display().to_string(),
        ttl_s: 60,
        freeze: false,
    };
    (registration, files)
}

fn installed(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let name = match cfg!(windows) {
        true => "localrunner.exe",
        false => "localrunner",
    };
    std::fs::write(bin.join(name), "binary").unwrap();
    bin.join(name)
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn stub(name: &str) -> String {
    match cfg!(windows) {
        true => format!("# localrunner unmanaged hook {name}\r\nexit 0\r\n"),
        false => format!("#!/bin/sh\n# localrunner unmanaged hook {name}\nexit 0\n"),
    }
}

#[tokio::test]
async fn uninstall_takes_back_the_env_lines_and_leaves_hook_stubs_that_do_nothing() {
    let dir = TempDir::new("uninstall-hooks");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let other = dir.path().join("other-binary");
    std::fs::write(&other, "binary").unwrap();
    let (mine, files) = runner(dir.path(), "gh", &exe);
    let (foreign, theirs) = runner(dir.path(), "elsewhere", &other);
    let env = Path::new(&mine.dir).join(".env");
    let before = (text(&env), text(&files.started), text(&theirs.started));
    let found = Registrations::Known(vec![mine, foreign]);

    let system = Recorder::default();
    let dry = UninstallFlags {
        dry_run: true,
        ..flags(bin.clone())
    };
    let stop = async { Ok(0) };
    let code = uninstall_with(
        &layout,
        dry,
        NO_SERVICE,
        found.clone(),
        HelperDaemons::default(),
        stop,
        &system,
    )
    .await;
    assert_eq!(code, Ok(0));
    assert_eq!(
        (text(&env), text(&files.started), text(&theirs.started)),
        before,
        "--dry-run changes nothing"
    );

    let stop = async { Ok(0) };
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        found,
        HelperDaemons::default(),
        stop,
        &system,
    )
    .await;
    assert_eq!(code, Ok(0));
    assert_eq!(text(&env), "LANG=C\n");
    assert_eq!(text(&files.started), stub("gh"));
    assert_eq!(text(&files.completed), stub("gh"));
    assert_eq!(
        text(&theirs.started),
        before.2,
        "hooks that call another binary are not touched"
    );
}

#[tokio::test]
async fn uninstall_removes_nothing_when_a_registration_cannot_be_written() {
    let dir = TempDir::new("uninstall-unwritable");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let (first, files) = runner(dir.path(), "gh", &exe);
    let (broken, _) = runner(dir.path(), "locked", &exe);
    let env = Path::new(&broken.dir).join(".env");
    std::fs::remove_file(&env).unwrap();
    std::fs::create_dir(&env).unwrap();
    let before = text(&files.started);
    let found = Registrations::Known(vec![first, broken]);
    let system = Recorder::default();
    let stopped = Mutex::new(false);
    let stop = async {
        *stopped.lock().unwrap() = true;
        Ok(0)
    };
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        found,
        HelperDaemons::default(),
        stop,
        &system,
    )
    .await;
    assert_eq!(code, Ok(1));
    assert!(!*stopped.lock().unwrap(), "no role is stopped");
    assert!(system.0.lock().unwrap().is_empty());
    assert_eq!(text(&files.started), before);
}

#[tokio::test]
async fn uninstall_removes_nothing_when_the_registrations_cannot_be_listed() {
    let dir = TempDir::new("uninstall-unlisted");
    let layout = with_runner(&dir);
    let bin = installed(dir.path()).parent().unwrap().to_path_buf();
    for dry_run in [false, true] {
        let system = Recorder::default();
        let stopped = Mutex::new(false);
        let stop = async {
            *stopped.lock().unwrap() = true;
            Ok(0)
        };
        let flags = UninstallFlags {
            dry_run,
            ..flags(bin.clone())
        };
        let found = Registrations::Unknown("broker.db: access denied".into());
        let code = uninstall_with(
            &layout,
            flags,
            NO_SERVICE,
            found,
            HelperDaemons::default(),
            stop,
            &system,
        )
        .await;
        assert_eq!(code, Ok(1), "dry run: {dry_run}");
        assert!(!*stopped.lock().unwrap(), "no role is stopped");
        assert!(system.0.lock().unwrap().is_empty());
    }
}

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) {
    let out = std::process::Command::new("icacls")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[cfg(windows)]
#[tokio::test]
async fn uninstall_removes_nothing_when_a_hook_script_can_be_opened_but_not_replaced() {
    let dir = TempDir::new("uninstall-no-replace");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let (locked, files) = runner(dir.path(), "locked", &exe);
    let env = Path::new(&locked.dir).join(".env");
    let before = (text(&env), text(&files.started));
    let hooks = files.started.parent().unwrap();
    let denied = [
        (hooks, "*S-1-1-0:(DC)"),
        (files.started.as_path(), "*S-1-1-0:(DE)"),
    ];
    for (path, ace) in denied {
        icacls(path, &["/deny", ace]);
    }
    let system = Recorder::default();
    let stopped = Mutex::new(false);
    let stop = async {
        *stopped.lock().unwrap() = true;
        Ok(0)
    };
    let found = Registrations::Known(vec![locked]);
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        found,
        HelperDaemons::default(),
        stop,
        &system,
    )
    .await;
    let left = std::fs::read_dir(hooks).unwrap().count();
    for (path, _) in denied {
        icacls(path, &["/remove:d", "*S-1-1-0"]);
    }
    assert_eq!(code, Ok(1));
    assert!(!*stopped.lock().unwrap(), "no role is stopped");
    assert!(system.0.lock().unwrap().is_empty());
    assert_eq!((text(&env), text(&files.started)), before);
    assert_eq!(left, 2, "the check leaves no file behind");
}

#[tokio::test(start_paused = true)]
async fn uninstall_removes_nothing_when_a_runner_outlives_the_30_second_wait() {
    for service in [false, true] {
        let dir = TempDir::new("uninstall-stuck");
        let layout = with_runner(&dir);
        let bin = dir.path().join("bin");
        let system = Recorder::default();
        let roles = FakeRoles::new(service, usize::MAX);
        let start = tokio::time::Instant::now();
        let stop = down_with(&layout, Vec::new(), true, &roles, pending::<()>());
        let code = uninstall_with(
            &layout,
            flags(bin),
            NO_SERVICE,
            none(),
            HelperDaemons::default(),
            stop,
            &system,
        )
        .await;
        assert_eq!(code, Ok(1), "service broker: {service}");
        let took = start.elapsed();
        assert!(
            took >= Duration::from_secs(30) && took < Duration::from_secs(31),
            "{took:?}"
        );
        assert_eq!(roles.broker_stops(), 0, "the broker keeps running");
        assert!(
            system.0.lock().unwrap().is_empty(),
            "no autostart entry, service, binary or PATH entry is touched"
        );
    }
}

#[tokio::test]
async fn uninstall_after_every_role_stopped_removes_autostart_binary_and_path_entry() {
    let dir = TempDir::new("uninstall-go");
    let layout = with_runner(&dir);
    let bin = dir.path().join("bin");
    let system = Recorder::default();
    let roles = FakeRoles::new(false, 0);
    let stopped = down_with(&layout, Vec::new(), true, &roles, pending::<()>());
    uninstall_with(
        &layout,
        flags(bin.clone()),
        NO_SERVICE,
        none(),
        HelperDaemons::default(),
        stopped,
        &system,
    )
    .await
    .unwrap();
    assert_eq!(roles.broker_stops(), 1);
    let applied = system.0.lock().unwrap().clone();
    assert!(
        applied.contains(&Action::RemoveFromUserPath(bin.clone())),
        "{applied:?}"
    );
    assert!(
        applied
            .iter()
            .any(|a| matches!(a, Action::RemoveFile(p) if p.starts_with(&bin))),
        "{applied:?}"
    );
    assert!(
        !applied.iter().any(|a| matches!(a, Action::RemoveDirAll(_))),
        "without --purge the state directory stays: {applied:?}"
    );

    let refused = Recorder::default();
    let failed = async { Err("no principal".to_string()) };
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        none(),
        HelperDaemons::default(),
        failed,
        &refused,
    )
    .await;
    assert_eq!(code, Ok(1));
    assert!(refused.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_installed_service_without_administrator_rights_stays_with_a_hint_and_exit_1() {
    let service = uninstall_service_plan();
    assert!(!service.is_empty());
    for elevated in [false, true] {
        let dir = TempDir::new("uninstall-service");
        let layout = with_runner(&dir);
        let bin = dir.path().join("bin");
        let system = Recorder::default();
        let rights = ServiceRights {
            installed: true,
            elevated,
        };
        let code = uninstall_with(
            &layout,
            flags(bin.clone()),
            rights,
            none(),
            HelperDaemons::default(),
            async { Ok(0) },
            &system,
        )
        .await;
        assert_eq!(
            code,
            Ok(if elevated { 0 } else { 1 }),
            "elevated: {elevated}"
        );
        let applied = system.0.lock().unwrap().clone();
        assert_eq!(
            service.iter().all(|a| applied.contains(a)),
            elevated,
            "the service goes only as administrator: {applied:?}"
        );
        assert!(
            applied.contains(&Action::RemoveFromUserPath(bin)),
            "the rest goes anyway: {applied:?}"
        );
    }
    assert_eq!(
        service_stays_hint(),
        "the broker service stays: run `localrunner autostart off broker` as administrator"
    );
}

fn daemon(user: &str, exe: &Path, state_dir: &Path) -> HelperDaemon {
    let inputs = AutostartInputs {
        os: Os::MacOs,
        exe: exe.to_path_buf(),
        entry: Entry::Freezer,
        state_dir: state_dir.to_path_buf(),
        config_dir: None,
        home: state_dir.to_path_buf(),
        uid: 611,
        user: user.into(),
        principal: "611".into(),
    };
    let definition = daemon_on(&inputs)
        .into_iter()
        .find_map(|action| match action {
            Action::WriteFile { contents, .. } => Some(contents),
            _ => None,
        })
        .expect("a plist");
    HelperDaemon {
        user: user.into(),
        definition,
    }
}

#[test]
fn uninstall_concerns_the_daemons_of_its_state_directory_and_of_its_binary() {
    let exe = Path::new("/opt/bin/localrunner");
    let mine = Path::new("/home/me/state");
    let theirs = Path::new("/home/ci/state");
    let found = [
        daemon("same-state", Path::new("/elsewhere/localrunner"), mine),
        daemon("same-binary", exe, theirs),
        daemon("neither", Path::new("/elsewhere/localrunner"), theirs),
    ];
    let users: Vec<String> = uninstall_daemons(&found, mine, exe)
        .into_iter()
        .map(|d| d.user)
        .collect();
    assert_eq!(users, ["same-state", "same-binary"]);
}

#[tokio::test]
async fn uninstall_without_root_refuses_for_a_daemon_of_another_state_directory() {
    let dir = TempDir::new("uninstall-daemon-rights");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let found = vec![daemon("ci", &exe, &dir.path().join("ci-state"))];
    let text = daemons_refusal(&found, &exe);
    assert!(text.starts_with("nothing was removed: "), "{text}");
    assert!(text.contains("unmanaged helper off --user ci"), "{text}");
    assert!(!text.contains("localrunner down"), "{text}");

    for dry_run in [true, false] {
        let system = Recorder::default();
        let flags = UninstallFlags {
            dry_run,
            ..flags(bin.clone())
        };
        let daemons = HelperDaemons {
            found: found.clone(),
            elevated: false,
        };
        let stop = async { panic!("no role is stopped") };
        let code = uninstall_with(&layout, flags, NO_SERVICE, none(), daemons, stop, &system).await;
        assert_eq!(code, Ok(1), "dry run: {dry_run}");
        assert!(system.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn uninstall_as_root_names_and_removes_a_daemon_of_another_state_directory() {
    let dir = TempDir::new("uninstall-daemon-root");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let found = vec![daemon("ci", &exe, &dir.path().join("ci-state"))];

    for dry_run in [true, false] {
        let system = Recorder::default();
        let flags = UninstallFlags {
            dry_run,
            ..flags(bin.clone())
        };
        let daemons = HelperDaemons {
            found: found.clone(),
            elevated: true,
        };
        let stop = async { Ok(0) };
        let code = uninstall_with(&layout, flags, NO_SERVICE, none(), daemons, stop, &system).await;
        assert_eq!(code, Ok(0), "dry run: {dry_run}");
        let applied = system.0.lock().unwrap().clone();
        assert!(
            applied.contains(&Action::RemoveFile(daemon_path("ci"))),
            "dry run: {dry_run}: {applied:?}"
        );
    }
}

#[tokio::test]
async fn uninstall_as_root_removes_every_daemon_of_its_state_directory() {
    let dir = TempDir::new("uninstall-daemons-shared");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let found = vec![
        daemon("ci", &exe, &layout.root),
        daemon("build", &exe, &layout.root),
    ];

    for dry_run in [true, false] {
        let system = Recorder::default();
        let flags = UninstallFlags {
            dry_run,
            ..flags(bin.clone())
        };
        let daemons = HelperDaemons {
            found: found.clone(),
            elevated: true,
        };
        let stop = async { Ok(0) };
        let code = uninstall_with(&layout, flags, NO_SERVICE, none(), daemons, stop, &system).await;
        assert_eq!(code, Ok(0), "dry run: {dry_run}");
        let applied = system.0.lock().unwrap().clone();
        for user in ["ci", "build"] {
            assert!(
                applied.contains(&Action::RemoveFile(daemon_path(user))),
                "dry run: {dry_run}: {applied:?}"
            );
        }
    }
}

#[tokio::test]
async fn uninstall_removes_the_daemon_that_runs_the_copy() {
    let dir = TempDir::new("uninstall-daemon-copy");
    let layout = with_runner(&dir);
    let exe = installed(dir.path());
    let bin = exe.parent().unwrap().to_path_buf();
    let copy = helper_binary(Os::MacOs);
    let found = vec![daemon("ci", &copy, &dir.path().join("ci-state"))];
    assert_eq!(uninstall_daemons(&found, &layout.root, &exe).len(), 1);
    let system = Recorder::default();
    let daemons = HelperDaemons {
        found,
        elevated: true,
    };
    let stop = async { Ok(0) };
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        none(),
        daemons,
        stop,
        &system,
    )
    .await;
    assert_eq!(code, Ok(0));
    let applied = system.0.lock().unwrap().clone();
    let removed = Action::RemoveDirAll(copy.parent().unwrap().to_path_buf());
    assert!(applied.contains(&removed), "{applied:?}");
}

struct RefusesToRemove(Recorder, PathBuf);

impl System for RefusesToRemove {
    fn apply(&self, action: &Action) -> Result<(), String> {
        if *action == Action::RemoveFile(self.1.clone()) {
            return Err("denied".into());
        }
        self.0.apply(action)
    }
}

#[tokio::test]
async fn a_daemon_that_stays_keeps_the_copy() {
    let dir = TempDir::new("uninstall-daemon-stays");
    let layout = with_runner(&dir);
    let bin = installed(dir.path()).parent().unwrap().to_path_buf();
    let copy = helper_binary(Os::MacOs);
    let found = vec![
        daemon("first", &copy, &dir.path().join("first-state")),
        daemon("second", &copy, &dir.path().join("second-state")),
    ];
    let system = RefusesToRemove(Recorder::default(), daemon_path("first"));
    let daemons = HelperDaemons {
        found,
        elevated: true,
    };
    let stop = async { Ok(0) };
    let code = uninstall_with(
        &layout,
        flags(bin),
        NO_SERVICE,
        none(),
        daemons,
        stop,
        &system,
    )
    .await;
    assert_eq!(code, Ok(1));
    let applied = system.0 .0.lock().unwrap().clone();
    let removed = Action::RemoveDirAll(copy.parent().unwrap().to_path_buf());
    assert!(!applied.contains(&removed), "{applied:?}");
}

use crate::common::loopback::layout;
use crate::common::TempDir;
use lr_abstractions::{Frame, Listener, Transport};
use lr_cli::commands::args::UnmanagedKindArg;
use lr_cli::commands::unmanaged_cmd::{add_with, add_with_flags, remove_with, Reported};
use lr_cli::os_service::Os;
use lr_cli::paths::Layout;
use lr_cli::unmanaged_hooks::{
    add_command, hook_texts, remove_env, remove_hooks, review_hooks, write_env, write_hooks,
    write_hooks_with, EnvChange, HookFiles, HookFlags, HookState, JOB_COMPLETED_VAR,
    JOB_STARTED_VAR,
};
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, HubToBroker, UnmanagedDone, UnmanagedKind, Welcome, HEARTBEAT_INTERVAL_S,
    PROTOCOL_VERSION,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const TTL: Duration = Duration::from_secs(6 * 3600);

fn exe() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\Program Files\Al.LocalRunner\localrunner.exe")
    } else {
        PathBuf::from("/opt/al local/localrunner")
    }
}

fn spaced_runner_dir(dir: &TempDir) -> PathBuf {
    let runner = dir.path().join("Some One").join("actions-runner");
    std::fs::create_dir_all(&runner).unwrap();
    runner
}

async fn send(t: &dyn Transport, msg: BrokerToHub) {
    t.send(Frame::json(&msg).unwrap()).await.unwrap();
}

async fn broker(layout: &Layout) -> IpcListener {
    layout.prepare_ipc().unwrap();
    IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .expect("broker IPC")
}

async fn serve(listener: &IpcListener, reply: BrokerToHub) -> HubToBroker {
    let t = listener.accept().await.expect("a connection");
    let frame = t.recv().await.expect("hello");
    match lr_proto::decode::<HubToBroker>(frame.as_bytes()).unwrap() {
        HubToBroker::Hello(h) => assert!(h.slot_only && h.capabilities.is_none(), "{h:?}"),
        other => panic!("the first message is {other:?}"),
    }
    send(
        &*t,
        BrokerToHub::Welcome(Welcome {
            version: PROTOCOL_VERSION,
            zone: None,
            heartbeat_s: HEARTBEAT_INTERVAL_S,
            broker_lost_kill_s: None,
            broker_version: None,
            exclusive_dir: false,
            variant_programs: false,
            speed_formulas: false,
        }),
    )
    .await;
    let frame = t.recv().await.expect("the order");
    let msg: HubToBroker = lr_proto::decode(frame.as_bytes()).unwrap();
    send(&*t, reply).await;
    t.close().await;
    msg
}

fn done(name: &str, dir: Option<&Path>) -> BrokerToHub {
    BrokerToHub::UnmanagedDone(UnmanagedDone {
        name: name.into(),
        warnings: Vec::new(),
        dir: dir.map(|d| d.display().to_string()),
    })
}

async fn added(layout: &Layout, runner: &Path, kind: UnmanagedKindArg) -> (Reported, HubToBroker) {
    let listener = broker(layout).await;
    let exe = exe();
    let (out, msg) = tokio::join!(
        add_with(layout, &exe, Os::current(), "ci", kind, Some(runner), TTL),
        serve(&listener, done("ci", None))
    );
    (out, msg)
}

#[test]
fn write_hooks_quotes_a_directory_with_spaces() {
    let dir = TempDir::new("hooks-quote");
    let runner = spaced_runner_dir(&dir);
    let os = Os::current();
    let files = write_hooks(os, &runner, &exe(), "ci").unwrap();
    let started = std::fs::read_to_string(&files.started).unwrap();
    let completed = std::fs::read_to_string(&files.completed).unwrap();
    let log = runner.join("localrunner-hook.log");
    for (text, verb) in [(&started, "acquire"), (&completed, "release")] {
        assert!(text.contains(&format!("'{}'", exe().display())), "{text}");
        let wait = if verb == "acquire" {
            " --max-wait 3600s"
        } else {
            ""
        };
        assert!(
            text.contains(&format!("slot {verb} 'ci'{wait} --log '{}'", log.display())),
            "{text}"
        );
    }
    if cfg!(windows) {
        assert!(
            started.starts_with("# localrunner unmanaged hook ci\r\nif (-not (Test-Path ")
                && started.contains("\r\n& '"),
            "{started}"
        );
        assert!(started.contains("exit $LASTEXITCODE"));
    } else {
        assert!(
            started.starts_with("#!/bin/sh\n# localrunner unmanaged hook ci\n[ -e ")
                && started.contains("\n'"),
            "{started}"
        );
        assert!(started.contains("exit $?"));
    }
    assert_eq!(files, HookFiles::of(os, &runner));
    assert_eq!(files.started.parent(), Some(runner.join("hooks").as_path()));
}

#[test]
fn write_hooks_quotes_single_quotes_of_either_shell() {
    let dir = TempDir::new("hooks-apostrophe");
    let runner = dir.path().join("it's");
    std::fs::create_dir_all(&runner).unwrap();
    let unix = write_hooks(Os::Linux, &runner, Path::new("/opt/o'brien/lr"), "ci").unwrap();
    let text = std::fs::read_to_string(&unix.started).unwrap();
    assert!(
        text.contains("\n'/opt/o'\\''brien/lr' slot acquire"),
        "{text}"
    );
    let ps = write_hooks(Os::Windows, &runner, Path::new("C:\\o'brien\\lr.exe"), "ci").unwrap();
    assert!(ps.started.to_string_lossy().ends_with("job-started.ps1"));
    let text = std::fs::read_to_string(&ps.started).unwrap();
    assert!(
        text.contains("\r\n& 'C:\\o''brien\\lr.exe' slot acquire"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn write_hooks_makes_unix_scripts_executable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("hooks-exec");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    for path in [&files.started, &files.completed] {
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    }
}

#[test]
fn write_env_keeps_other_lines_and_replaces_its_own() {
    let dir = TempDir::new("env-replace");
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        format!(
            "LANG=en_US.UTF-8\n{JOB_STARTED_VAR}=/old/started.sh\nPATH=/bin\n{JOB_COMPLETED_VAR}=/old/completed.sh\n# note\n"
        ),
    )
    .unwrap();
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    assert_eq!(write_env(dir.path(), &files).unwrap(), EnvChange::Changed);
    assert_eq!(
        std::fs::read_to_string(&env).unwrap(),
        format!(
            "LANG=en_US.UTF-8\n{JOB_STARTED_VAR}={}\nPATH=/bin\n{JOB_COMPLETED_VAR}={}\n# note\n",
            files.started.display(),
            files.completed.display()
        )
    );
}

#[test]
fn write_env_creates_the_file_when_it_is_missing() {
    let dir = TempDir::new("env-create");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    assert_eq!(write_env(dir.path(), &files).unwrap(), EnvChange::Changed);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".env")).unwrap(),
        format!(
            "{JOB_STARTED_VAR}={}\n{JOB_COMPLETED_VAR}={}\n",
            files.started.display(),
            files.completed.display()
        )
    );
}

#[test]
fn write_env_twice_changes_nothing() {
    let dir = TempDir::new("env-twice");
    std::fs::write(dir.path().join(".env"), "LANG=C").unwrap();
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    write_env(dir.path(), &files).unwrap();
    let first = std::fs::read_to_string(dir.path().join(".env")).unwrap();
    let again = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    assert_eq!(again, files);
    assert_eq!(write_env(dir.path(), &again).unwrap(), EnvChange::Unchanged);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".env")).unwrap(),
        first
    );
}

fn env_of(dir: &TempDir, bytes: &[u8]) -> HookFiles {
    std::fs::write(dir.path().join(".env"), bytes).unwrap();
    HookFiles::of(Os::Linux, dir.path())
}

fn env_bytes(dir: &TempDir) -> Vec<u8> {
    std::fs::read(dir.path().join(".env")).unwrap()
}

fn lines_of(files: &HookFiles) -> (String, String) {
    (
        format!("{JOB_STARTED_VAR}={}", files.started.display()),
        format!("{JOB_COMPLETED_VAR}={}", files.completed.display()),
    )
}

#[test]
fn write_env_appends_with_crlf_when_the_file_uses_crlf() {
    let dir = TempDir::new("env-crlf");
    let files = env_of(&dir, b"A=1\r\nB=2\r\n");
    let (s, c) = lines_of(&files);
    write_env(dir.path(), &files).unwrap();
    assert_eq!(
        env_bytes(&dir),
        format!("A=1\r\nB=2\r\n{s}\r\n{c}\r\n").into_bytes()
    );
}

#[test]
fn write_env_keeps_mixed_endings_and_terminates_an_unterminated_last_line() {
    let dir = TempDir::new("env-mixed");
    let files = env_of(&dir, b"A=1\nB=2\r\nC=3");
    let (s, c) = lines_of(&files);
    write_env(dir.path(), &files).unwrap();
    assert_eq!(
        env_bytes(&dir),
        format!("A=1\nB=2\r\nC=3\r\n{s}\r\n{c}\r\n").into_bytes()
    );
    let lf = TempDir::new("env-no-newline");
    let files = env_of(&lf, b"A=1");
    let (s, c) = lines_of(&files);
    write_env(lf.path(), &files).unwrap();
    assert_eq!(env_bytes(&lf), format!("A=1\n{s}\n{c}\n").into_bytes());
}

#[test]
fn write_env_replaces_a_repeated_variable_by_one_at_the_first_position() {
    let dir = TempDir::new("env-twice-present");
    let files = env_of(
        &dir,
        format!("A=1\r\n{JOB_STARTED_VAR}=/x\r\nB=2\n{JOB_STARTED_VAR}=/y\n{JOB_COMPLETED_VAR}=/z")
            .as_bytes(),
    );
    let (s, c) = lines_of(&files);
    write_env(dir.path(), &files).unwrap();
    assert_eq!(
        env_bytes(&dir),
        format!("A=1\r\n{s}\r\nB=2\n{c}").into_bytes()
    );
}

#[test]
fn write_env_and_remove_env_leave_comments_and_longer_names_alone() {
    let dir = TempDir::new("env-lookalikes");
    let other =
        format!("# {JOB_STARTED_VAR}=/c\n{JOB_STARTED_VAR}_EXTRA=/e\nX_{JOB_COMPLETED_VAR}=/f\n");
    let files = env_of(&dir, other.as_bytes());
    let (s, c) = lines_of(&files);
    write_env(dir.path(), &files).unwrap();
    assert_eq!(env_bytes(&dir), format!("{other}{s}\n{c}\n").into_bytes());
    assert_eq!(
        remove_env(dir.path(), &files).unwrap().0,
        EnvChange::Changed
    );
    assert_eq!(env_bytes(&dir), other.into_bytes());
    assert_eq!(
        remove_env(dir.path(), &files).unwrap().0,
        EnvChange::Unchanged
    );
}

#[test]
fn remove_env_keeps_every_other_byte_and_never_deletes_the_file() {
    let dir = TempDir::new("env-remove-bytes");
    let files = env_of(&dir, b"A=1\r\n\n  \n");
    write_env(dir.path(), &files).unwrap();
    assert_eq!(
        remove_env(dir.path(), &files).unwrap().0,
        EnvChange::Changed
    );
    assert_eq!(env_bytes(&dir), b"A=1\r\n\n  \n");
    let blank = TempDir::new("env-blank-only");
    let files = env_of(&blank, b"\n\n");
    write_env(blank.path(), &files).unwrap();
    remove_env(blank.path(), &files).unwrap();
    assert_eq!(env_bytes(&blank), b"\n\n");
    let own = TempDir::new("env-only-ours");
    let files = write_hooks(Os::Linux, own.path(), &exe(), "ci").unwrap();
    write_env(own.path(), &files).unwrap();
    remove_env(own.path(), &files).unwrap();
    assert_eq!(env_bytes(&own), b"");
}

#[test]
fn remove_hooks_leaves_foreign_and_other_runners_files_alone() {
    let dir = TempDir::new("hooks-foreign");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    std::fs::write(&files.started, "#!/bin/sh\necho mine\n").unwrap();
    remove_hooks(Os::Linux, dir.path(), "ci").unwrap();
    assert!(files.started.exists());
    assert!(!files.completed.exists());
    let other = TempDir::new("hooks-other-runner");
    let files = write_hooks(Os::Linux, other.path(), &exe(), "other").unwrap();
    remove_hooks(Os::Linux, other.path(), "ci").unwrap();
    assert!(files.started.exists() && files.completed.exists());
    remove_hooks(Os::Linux, other.path(), "other").unwrap();
    assert!(!files.started.exists() && !other.path().join("hooks").exists());
}

#[test]
fn write_hooks_refuses_a_foreign_file_and_overwrites_its_own() {
    let dir = TempDir::new("hooks-refuse");
    let files = HookFiles::of(Os::Linux, dir.path());
    std::fs::create_dir_all(files.started.parent().unwrap()).unwrap();
    std::fs::write(&files.completed, "echo mine\n").unwrap();
    let err = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap_err();
    assert!(
        err.to_string().contains("not written by localrunner"),
        "{err}"
    );
    assert!(!files.started.exists());
    std::fs::write(&files.completed, "# localrunner unmanaged hook ci\nx\n").unwrap();
    write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    assert!(std::fs::read_to_string(&files.completed)
        .unwrap()
        .contains("slot release"));
}

#[tokio::test]
async fn add_refuses_a_missing_directory() {
    let dir = TempDir::new("add-missing");
    let layout = layout(&dir);
    let missing = dir.path().join("nowhere");
    let out = add_with(
        &layout,
        &exe(),
        Os::current(),
        "ci",
        UnmanagedKindArg::Actions,
        Some(&missing),
        TTL,
    )
    .await;
    assert_ne!(out.code, 0);
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(out.stderr[0].contains("nowhere"), "{out:?}");
    let no_dir = add_with(
        &layout,
        &exe(),
        Os::current(),
        "ci",
        UnmanagedKindArg::Actions,
        None,
        TTL,
    )
    .await;
    assert_ne!(no_dir.code, 0);
    assert!(no_dir.stderr[0].contains("--dir"), "{no_dir:?}");
}

#[tokio::test]
async fn add_prints_the_restart_note_and_the_one_job_limit() {
    let dir = TempDir::new("add-notes");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let (out, msg) = added(&layout, &runner, UnmanagedKindArg::Actions).await;
    let hooks = runner.join("hooks");
    assert_eq!(
        out,
        Reported {
            code: 0,
            stdout: vec![
                format!(
                    "registered ci; hooks written to {}; restart the Actions runner so it reads .env",
                    hooks.display()
                ),
                "one Actions runner runs one job at a time; several Actions runners on this machine run one after another".into(),
            ],
            stderr: vec![],
        }
    );
    let HubToBroker::UnmanagedAdd(add) = msg else {
        panic!("{msg:?}")
    };
    assert_eq!(add.name, "ci");
    assert_eq!(add.kind, UnmanagedKind::Actions);
    assert_eq!(add.ttl_s, 6 * 3600);
    assert_eq!(add.dir, Some(runner.display().to_string()));
    let files = HookFiles::of(Os::current(), &runner);
    assert!(files.started.is_file() && files.completed.is_file());
    let env = std::fs::read_to_string(runner.join(".env")).unwrap();
    assert!(
        env.contains(JOB_STARTED_VAR) && env.contains(JOB_COMPLETED_VAR),
        "{env}"
    );
}

#[tokio::test]
async fn add_reports_a_refusal_of_the_broker_and_writes_nothing() {
    let dir = TempDir::new("add-refused");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let listener = broker(&layout).await;
    let refusal = lr_proto::ProtocolError {
        code: lr_proto::ProtocolErrorCode::NameTaken,
        message: "runner name ci belongs to a runner of the broker".into(),
        supported: None,
    };
    let exe = exe();
    let (out, _) = tokio::join!(
        add_with(
            &layout,
            &exe,
            Os::current(),
            "ci",
            UnmanagedKindArg::Actions,
            Some(&runner),
            TTL
        ),
        serve(&listener, BrokerToHub::Error(refusal))
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr[0].contains("belongs to a runner"), "{out:?}");
    assert!(!runner.join("hooks").exists() && !runner.join(".env").exists());
}

#[tokio::test]
async fn remove_deletes_only_what_add_wrote() {
    let dir = TempDir::new("remove-own");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    std::fs::write(runner.join(".env"), "LANG=C\n").unwrap();
    std::fs::write(runner.join("config.sh"), "mine").unwrap();
    std::fs::create_dir_all(runner.join("hooks")).unwrap();
    std::fs::write(runner.join("hooks").join("own.sh"), "mine").unwrap();
    let (added_out, _) = added(&layout, &runner, UnmanagedKindArg::Actions).await;
    assert_eq!(added_out.code, 0, "{added_out:?}");
    let listener = broker(&layout).await;
    let (out, msg) = tokio::join!(
        remove_with(&layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout[0].starts_with("removed ci"), "{out:?}");
    assert_eq!(
        msg,
        HubToBroker::UnmanagedRemove(lr_proto::UnmanagedRemove { name: "ci".into() })
    );
    let files = HookFiles::of(Os::current(), &runner);
    assert!(!files.started.exists() && !files.completed.exists());
    assert_eq!(
        std::fs::read_to_string(runner.join(".env")).unwrap(),
        "LANG=C\n"
    );
    assert_eq!(
        std::fs::read_to_string(runner.join("config.sh")).unwrap(),
        "mine"
    );
    assert_eq!(
        std::fs::read_to_string(runner.join("hooks").join("own.sh")).unwrap(),
        "mine"
    );
}

#[tokio::test]
async fn remove_without_a_stored_directory_touches_no_files() {
    let dir = TempDir::new("remove-no-dir");
    let layout = layout(&dir);
    let listener = broker(&layout).await;
    let (out, _) = tokio::join!(
        remove_with(&layout, Os::current(), "ci"),
        serve(&listener, done("ci", None))
    );
    assert_eq!(
        out,
        Reported {
            code: 0,
            stdout: vec!["removed ci".into()],
            stderr: vec![]
        }
    );
}

#[tokio::test]
async fn add_refuses_a_foreign_hook_file_before_registering() {
    let dir = TempDir::new("add-foreign");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let files = HookFiles::of(Os::current(), &runner);
    std::fs::create_dir_all(files.started.parent().unwrap()).unwrap();
    std::fs::write(&files.started, "mine").unwrap();
    let exe = exe();
    let out = add_with(
        &layout,
        &exe,
        Os::current(),
        "ci",
        UnmanagedKindArg::Actions,
        Some(&runner),
        TTL,
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr[0].contains("not written by localrunner"),
        "{out:?}"
    );
    assert_eq!(std::fs::read_to_string(&files.started).unwrap(), "mine");
    assert!(!files.completed.exists() && !runner.join(".env").exists());
}

#[tokio::test]
async fn add_with_an_unreachable_broker_writes_nothing() {
    let dir = TempDir::new("add-unreachable");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let exe = exe();
    let out = add_with(
        &layout,
        &exe,
        Os::current(),
        "ci",
        UnmanagedKindArg::Actions,
        Some(&runner),
        TTL,
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(out.stdout.is_empty() && out.stderr.len() == 1, "{out:?}");
    assert!(!runner.join("hooks").exists() && !runner.join(".env").exists());
}

#[tokio::test]
async fn add_says_so_when_the_files_cannot_be_written_after_the_registration() {
    let dir = TempDir::new("add-write-fails");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    std::fs::create_dir(runner.join(".env")).unwrap();
    let (out, msg) = added(&layout, &runner, UnmanagedKindArg::Actions).await;
    assert!(matches!(msg, HubToBroker::UnmanagedAdd(_)));
    assert_eq!(out.code, 1);
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        out.stderr[0].contains("ci is registered, but its hook files could not be written")
            && out.stderr[0].contains("localrunner unmanaged add ci --dir '")
            && out.stderr[0].contains("unmanaged remove ci"),
        "{out:?}"
    );
}

#[test]
fn write_hooks_with_flags_puts_them_before_slot_quoted_for_each_shell() {
    let dir = TempDir::new("hooks-flags");
    let runner = spaced_runner_dir(&dir);
    let flags = HookFlags {
        state_dir: Some(PathBuf::from("/var/lib/my state/o'brien")),
        config_dir: Some(PathBuf::from("/etc/my config")),
        max_wait: None,
    };
    let unix = write_hooks_with(Os::Linux, &runner, Path::new("/opt/lr"), "ci", &flags).unwrap();
    for (path, verb) in [(&unix.started, "acquire"), (&unix.completed, "release")] {
        let text = std::fs::read_to_string(path).unwrap();
        let wait = if verb == "acquire" {
            " --max-wait 3600s"
        } else {
            ""
        };
        let want = format!(
            "'/opt/lr' --state-dir '/var/lib/my state/o'\\''brien' --config-dir '/etc/my config' slot {verb} 'ci'{wait} --log "
        );
        assert!(text.contains(&want), "{text}");
    }
    let flags = HookFlags {
        state_dir: Some(PathBuf::from("C:\\Users\\o'brien\\my state")),
        config_dir: None,
        max_wait: None,
    };
    let ps = write_hooks_with(Os::Windows, &runner, Path::new("C:\\lr.exe"), "ci", &flags).unwrap();
    let text = std::fs::read_to_string(&ps.completed).unwrap();
    assert!(
        text.contains(
            "& 'C:\\lr.exe' --state-dir 'C:\\Users\\o''brien\\my state' slot release 'ci' --log "
        ),
        "{text}"
    );
    assert!(!text.contains("--config-dir"), "{text}");
}

#[test]
fn write_hooks_without_flags_writes_no_flag() {
    let dir = TempDir::new("hooks-noflags");
    let files =
        write_hooks_with(Os::Linux, dir.path(), &exe(), "ci", &HookFlags::default()).unwrap();
    let text = std::fs::read_to_string(&files.started).unwrap();
    assert!(
        !text.contains("--state-dir") && !text.contains("--config-dir"),
        "{text}"
    );
    assert_eq!(
        text,
        std::fs::read_to_string(
            &write_hooks(Os::Linux, dir.path(), &exe(), "ci")
                .unwrap()
                .started
        )
        .unwrap()
    );
}

#[tokio::test]
async fn add_with_flags_writes_absolute_flags_into_the_scripts_and_a_rerun_replaces_them() {
    let dir = TempDir::new("add-flags");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let state = dir.path().join("my state");
    let flags = HookFlags {
        state_dir: Some(state.clone()),
        config_dir: None,
        max_wait: None,
    };
    let exe = exe();
    let none = HookFlags::default();
    let listener = broker(&layout).await;
    let (out, _) = tokio::join!(
        add_with_flags(
            &layout,
            &exe,
            Os::current(),
            "ci",
            UnmanagedKindArg::Actions,
            Some(&runner),
            TTL,
            &flags
        ),
        serve(&listener, done("ci", None))
    );
    assert_eq!(out.code, 0, "{out:?}");
    let files = HookFiles::of(Os::current(), &runner);
    let text = std::fs::read_to_string(&files.started).unwrap();
    assert!(
        text.contains(&format!("--state-dir '{}' slot acquire", state.display())),
        "{text}"
    );
    let (again, _) = tokio::join!(
        add_with_flags(
            &layout,
            &exe,
            Os::current(),
            "ci",
            UnmanagedKindArg::Actions,
            Some(&runner),
            TTL,
            &none
        ),
        serve(&listener, done("ci", None))
    );
    assert_eq!(again.code, 0, "{again:?}");
    let text = std::fs::read_to_string(&files.started).unwrap();
    assert!(!text.contains("--state-dir"), "{text}");
}

#[test]
fn remove_env_deletes_only_lines_that_point_at_our_hook_files() {
    let dir = TempDir::new("env-foreign-values");
    let files = HookFiles::of(Os::Linux, dir.path());
    let foreign = format!("{JOB_STARTED_VAR}=/other/started.sh");
    let swapped = format!("{JOB_COMPLETED_VAR}={}", files.started.display());
    let (s, c) = lines_of(&files);
    std::fs::write(
        dir.path().join(".env"),
        format!("A=1\n{foreign}\n{swapped}\n{s}\n{c}\n"),
    )
    .unwrap();
    let (change, left) = remove_env(dir.path(), &files).unwrap();
    assert_eq!(change, EnvChange::Changed);
    assert_eq!(left, vec![foreign.clone(), swapped.clone()]);
    assert_eq!(
        env_bytes(&dir),
        format!("A=1\n{foreign}\n{swapped}\n").into_bytes()
    );
    let (change, left) = remove_env(dir.path(), &files).unwrap();
    assert_eq!(change, EnvChange::Unchanged);
    assert_eq!(left.len(), 2);
}

#[test]
fn write_hooks_refuses_a_directory_that_another_runner_uses() {
    let dir = TempDir::new("hooks-other-runner-dir");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    let before = std::fs::read_to_string(&files.started).unwrap();
    let err = write_hooks(Os::Linux, dir.path(), &exe(), "other").unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("unmanaged runner ci") && text.contains("unmanaged remove ci"),
        "{text}"
    );
    assert_eq!(std::fs::read_to_string(&files.started).unwrap(), before);
    write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
}

#[tokio::test]
async fn add_refuses_a_directory_of_another_runner_before_registering() {
    let dir = TempDir::new("add-other-runner");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    write_hooks(Os::current(), &runner, &exe(), "ci").unwrap();
    let exe = exe();
    let out = add_with(
        &layout,
        &exe,
        Os::current(),
        "other",
        UnmanagedKindArg::Actions,
        Some(&runner),
        TTL,
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(out.stderr[0].contains("unmanaged runner ci"), "{out:?}");
}

#[tokio::test]
async fn remove_says_how_to_finish_by_hand_when_the_cleanup_fails() {
    let dir = TempDir::new("remove-cleanup-fails");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    std::fs::create_dir(runner.join(".env")).unwrap();
    let listener = broker(&layout).await;
    let (out, _) = tokio::join!(
        remove_with(&layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 1);
    let text = &out.stderr[0];
    let files = HookFiles::of(Os::current(), &runner);
    for part in [
        "ci is removed, but its files under",
        runner.to_str().unwrap(),
        "To finish by hand",
        files.started.to_str().unwrap(),
        files.completed.to_str().unwrap(),
        JOB_STARTED_VAR,
        JOB_COMPLETED_VAR,
        "# localrunner unmanaged hook ci",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[tokio::test]
async fn remove_reports_lines_it_left_in_env() {
    let dir = TempDir::new("remove-left-lines");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let foreign = format!("{JOB_STARTED_VAR}=/other/started.sh");
    std::fs::write(runner.join(".env"), format!("{foreign}\n")).unwrap();
    let listener = broker(&layout).await;
    let (out, _) = tokio::join!(
        remove_with(&layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stderr[0].contains(&foreign) && out.stderr[0].contains("was left"),
        "{out:?}"
    );
}

#[tokio::test]
async fn a_failed_add_prints_a_retry_command_with_the_quoted_path_and_the_flags_given() {
    let dir = TempDir::new("add-retry-command");
    let first_layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    std::fs::create_dir(runner.join(".env")).unwrap();
    let state = dir.path().join("state dir");
    let flags = HookFlags {
        state_dir: Some(state.clone()),
        config_dir: None,
        max_wait: None,
    };
    let listener = broker(&first_layout).await;
    let exe = exe();
    let (out, _) = tokio::join!(
        add_with_flags(
            &first_layout,
            &exe,
            Os::current(),
            "ci",
            UnmanagedKindArg::Actions,
            Some(&runner),
            Duration::from_secs(7200),
            &flags
        ),
        serve(&listener, done("ci", None))
    );
    assert_eq!(out.code, 1);
    let retry = format!(
        "localrunner --state-dir '{}' unmanaged add ci --dir '{}' --ttl 7200s",
        state.display(),
        runner.display()
    );
    assert!(out.stderr[0].contains(&retry), "{retry}: {out:?}");
    let plain = TempDir::new("add-retry-plain");
    let plain_layout = layout(&plain);
    let runner = spaced_runner_dir(&plain);
    std::fs::create_dir(runner.join(".env")).unwrap();
    let (out, _) = added(&plain_layout, &runner, UnmanagedKindArg::Actions).await;
    let retry = format!(
        "run again: localrunner unmanaged add ci --dir '{}' (",
        runner.display()
    );
    assert!(out.stderr[0].contains(&retry), "{retry}: {out:?}");
}

#[tokio::test]
async fn remove_names_the_env_lines_it_left_when_the_hook_cleanup_fails() {
    let dir = TempDir::new("remove-left-and-fails");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let foreign = format!("{JOB_STARTED_VAR}=/other/started.sh");
    std::fs::write(runner.join(".env"), format!("{foreign}\n")).unwrap();
    let files = HookFiles::of(Os::current(), &runner);
    std::fs::create_dir_all(&files.started).unwrap();
    let listener = broker(&layout).await;
    let (out, _) = tokio::join!(
        remove_with(&layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr[0].contains("ci is removed, but its files under"),
        "{out:?}"
    );
    assert!(
        out.stderr[0].contains("were left") && out.stderr[0].contains(&foreign),
        "{out:?}"
    );
}

#[tokio::test]
async fn remove_says_what_it_removed_and_what_it_left_and_why() {
    let dir = TempDir::new("remove-prints-left");
    let first_layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let files = write_hooks(Os::current(), &runner, &exe(), "ci").unwrap();
    std::fs::write(&files.completed, "echo mine\n").unwrap();
    let listener = broker(&first_layout).await;
    let (out, _) = tokio::join!(
        remove_with(&first_layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout[0].contains(&format!("hook files removed: {}", files.started.display()))
            && !out.stdout[0].contains(&files.completed.display().to_string()),
        "{out:?}"
    );
    assert_eq!(
        out.stderr,
        vec![format!(
            "warning: {} was left: it was not written by localrunner",
            files.completed.display()
        )]
    );
    let other = TempDir::new("remove-prints-other");
    let other_layout = layout(&other);
    let runner = spaced_runner_dir(&other);
    let files = write_hooks(Os::current(), &runner, &exe(), "other").unwrap();
    let listener = broker(&other_layout).await;
    let (out, _) = tokio::join!(
        remove_with(&other_layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout[0].contains("no hook file removed"), "{out:?}");
    assert_eq!(
        out.stderr,
        vec![
            format!(
                "warning: {} was left: it belongs to unmanaged runner other",
                files.started.display()
            ),
            format!(
                "warning: {} was left: it belongs to unmanaged runner other",
                files.completed.display()
            ),
        ]
    );
}

#[tokio::test]
async fn remove_reports_what_it_did_before_a_hook_file_could_not_be_read() {
    let dir = TempDir::new("remove-partial");
    let first_layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let files = write_hooks(Os::current(), &runner, &exe(), "ci").unwrap();
    std::fs::remove_file(&files.completed).unwrap();
    std::fs::create_dir(&files.completed).unwrap();
    let foreign = format!("{JOB_STARTED_VAR}=/other/started.sh");
    std::fs::write(runner.join(".env"), format!("{foreign}\n")).unwrap();
    let listener = broker(&first_layout).await;
    let (out, _) = tokio::join!(
        remove_with(&first_layout, Os::current(), "ci"),
        serve(&listener, done("ci", Some(&runner)))
    );
    assert_eq!(out.code, 1, "{out:?}");
    let text = &out.stderr[0];
    assert!(
        text.contains(&format!("hook files removed: {}", files.started.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("{}: ", files.completed.display())),
        "{text}"
    );
    assert!(
        text.contains("were left") && text.contains(&foreign),
        "{text}"
    );
    assert!(text.contains("To finish by hand"), "{text}");
    assert!(!files.started.exists());
}

#[test]
fn hooks_carry_the_state_directory_the_environment_gave() {
    let dir = TempDir::new("flags-from-env");
    let root = dir.path().join("custom state");
    let layout = Layout::new(root.clone(), root.clone());
    let default = dir.path().join("default");
    let env = std::ffi::OsString::from(root.as_os_str());
    let from_env = HookFlags::resolved(&layout, None, None, Some(env.as_os_str()), Some(&default));
    assert_eq!(from_env.state_dir, Some(root.clone()));
    assert_eq!(from_env.config_dir, None);
    let at_default = Layout::new(default.clone(), default.clone());
    let same = HookFlags::resolved(
        &at_default,
        None,
        None,
        Some(default.as_os_str()),
        Some(&default),
    );
    assert_eq!(same, HookFlags::default());
    let flag = dir.path().join("flag");
    let given = HookFlags::resolved(
        &layout,
        Some(flag.clone()),
        None,
        Some(env.as_os_str()),
        Some(&default),
    );
    assert_eq!(given.state_dir, Some(flag));
    let none = HookFlags::resolved(&at_default, None, None, None, Some(&default));
    assert_eq!(none, HookFlags::default());
    let empty = HookFlags::resolved(
        &layout,
        None,
        None,
        Some(std::ffi::OsStr::new("")),
        Some(&default),
    );
    assert_eq!(empty, HookFlags::default());
}

fn full_hook(os: Os, exe: &str, name: &str, verb: &str, wait: &str, log: &Path) -> String {
    let log = log.display();
    let said = format!("localrunner: {exe} is not there; the job goes on without a slot");
    if os == Os::Windows {
        format!(
            "# localrunner unmanaged hook {name}\r\nif (-not (Test-Path -LiteralPath '{exe}')) {{ Write-Output '{said}'; Add-Content -LiteralPath '{log}' -Value '{said}' -ErrorAction SilentlyContinue; exit 0 }}\r\n& '{exe}' slot {verb} '{name}'{wait} --log '{log}'\r\nexit $LASTEXITCODE\r\n"
        )
    } else {
        format!(
            "#!/bin/sh\n# localrunner unmanaged hook {name}\n[ -e '{exe}' ] || {{ echo '{said}' | tee -a '{log}'; exit 0; }}\n'{exe}' slot {verb} '{name}'{wait} --log '{log}'\nexit $?\n"
        )
    }
}

#[test]
fn write_hooks_with_max_wait_writes_the_exact_started_hook_and_an_unchanged_completed_hook() {
    let dir = TempDir::new("hooks-max-wait");
    let runner = spaced_runner_dir(&dir);
    let flags = HookFlags {
        max_wait: Some(Duration::from_secs(20)),
        ..HookFlags::default()
    };
    for (os, exe) in [(Os::Linux, "/opt/lr"), (Os::Windows, "C:\\lr.exe")] {
        let files = write_hooks_with(os, &runner, Path::new(exe), "ci", &flags).unwrap();
        assert_eq!(
            std::fs::read_to_string(&files.started).unwrap(),
            full_hook(os, exe, "ci", "acquire", " --max-wait 20s", &files.log)
        );
        assert_eq!(
            std::fs::read_to_string(&files.completed).unwrap(),
            full_hook(os, exe, "ci", "release", "", &files.log)
        );
    }
}

#[test]
fn write_hooks_without_max_wait_get_the_default_wait() {
    let dir = TempDir::new("hooks-no-max-wait");
    let runner = spaced_runner_dir(&dir);
    for (os, exe) in [(Os::Linux, "/opt/lr"), (Os::Windows, "C:\\lr.exe")] {
        let files =
            write_hooks_with(os, &runner, Path::new(exe), "ci", &HookFlags::default()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&files.started).unwrap(),
            full_hook(os, exe, "ci", "acquire", " --max-wait 3600s", &files.log)
        );
        assert_eq!(
            std::fs::read_to_string(&files.completed).unwrap(),
            full_hook(os, exe, "ci", "release", "", &files.log)
        );
    }
}

fn run_hook(script: &Path) -> std::process::Output {
    let mut command = match cfg!(windows) {
        true => {
            let mut c = std::process::Command::new("powershell");
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
            c
        }
        false => std::process::Command::new("sh"),
    };
    command.arg(script).output().unwrap()
}

#[test]
fn a_hook_whose_binary_is_missing_exits_0_with_one_line() {
    let dir = TempDir::new("hooks-no-binary");
    let runner = spaced_runner_dir(&dir);
    let gone = dir.path().join("it's gone").join("localrunner");
    let files = write_hooks(Os::current(), &runner, &gone, "ci").unwrap();
    for (at, script) in [&files.started, &files.completed].into_iter().enumerate() {
        let out = run_hook(script);
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains("is not there"), "{said}");
        let log = std::fs::read(&files.log).unwrap();
        let log = String::from_utf8_lossy(&log);
        assert_eq!(log.lines().count(), at + 1, "{log}");
    }
}

#[test]
fn a_hook_of_an_earlier_version_without_the_guard_is_outdated() {
    let dir = TempDir::new("hooks-earlier");
    for (os, exe) in [(Os::Linux, "/opt/lr"), (Os::Windows, "C:\\lr.exe")] {
        let files = write_hooks(os, dir.path(), Path::new(exe), "ci").unwrap();
        for path in [&files.started, &files.completed] {
            let text = std::fs::read_to_string(path).unwrap();
            let guard = text
                .split_inclusive('\n')
                .find(|l| l.contains("is not there"))
                .expect("the guard");
            std::fs::write(path, text.replace(guard, "")).unwrap();
        }
        let found = review(os, dir.path(), Path::new(exe));
        let now = hook_texts(os, dir.path(), Path::new(exe), "ci", &HookFlags::default());
        assert_eq!(found.state, HookState::Outdated(now.into()), "{os:?}");
    }
}

#[test]
fn the_stubs_that_uninstall_left_are_reported_as_missing_hooks() {
    let dir = TempDir::new("hooks-stubs");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    for path in [&files.started, &files.completed] {
        std::fs::write(path, "#!/bin/sh\n# localrunner unmanaged hook ci\nexit 0\n").unwrap();
    }
    assert_eq!(
        review(Os::Linux, dir.path(), &exe()).state,
        HookState::Missing(vec![files.started, files.completed])
    );
}

#[test]
fn unmanaged_add_refuses_an_invalid_max_wait_with_the_duration_message() {
    use clap::Parser;
    use lr_cli::commands::Cli;
    let err = |value: &str| {
        Cli::try_parse_from([
            "localrunner",
            "unmanaged",
            "add",
            "ci",
            "--dir",
            "d",
            "--max-wait",
            value,
        ])
        .unwrap_err()
        .to_string()
    };
    assert!(
        err("soon").contains("`soon` is not a duration: use `90s`, `15m` or `2h`"),
        "{}",
        err("soon")
    );
    assert!(
        err("0s").contains("`0s` is zero: give a duration above zero"),
        "{}",
        err("0s")
    );
}

#[tokio::test]
async fn unmanaged_add_with_max_wait_from_the_command_line_writes_it_into_the_hook_file() {
    use clap::Parser;
    use lr_cli::commands::unmanaged_cmd::run_with;
    use lr_cli::commands::{Cli, Command};
    let dir = TempDir::new("add-max-wait");
    let layout = layout(&dir);
    let runner = spaced_runner_dir(&dir);
    let dir_arg = runner.display().to_string();
    let Command::Unmanaged { action } = Cli::try_parse_from([
        "localrunner",
        "unmanaged",
        "add",
        "ci",
        "--dir",
        &dir_arg,
        "--ttl",
        "90s",
        "--max-wait",
        "20s",
    ])
    .unwrap()
    .command
    else {
        panic!("not unmanaged");
    };
    let exe = exe();
    let listener = broker(&layout).await;
    let (out, request) = tokio::join!(
        run_with(&layout, &exe, Os::current(), action, None, None, None, None),
        serve(&listener, done("ci", None))
    );
    assert_eq!(out.code, 0, "{out:?}");
    let HubToBroker::UnmanagedAdd(add) = request else {
        panic!("{request:?}");
    };
    assert_eq!(add.ttl_s, 90);
    let files = HookFiles::of(Os::current(), &runner);
    let started = std::fs::read_to_string(&files.started).unwrap();
    assert!(
        started.contains(" slot acquire 'ci' --max-wait 20s --log "),
        "{started}"
    );
    let completed = std::fs::read_to_string(&files.completed).unwrap();
    assert!(!completed.contains("--max-wait"), "{completed}");
}

fn review(os: Os, dir: &Path, exe: &Path) -> lr_cli::unmanaged_hooks::HookReview {
    let read = |path: &Path| std::fs::read(path);
    review_hooks(os, dir, exe, "ci", &HookFlags::default(), &read)
}

#[test]
fn the_settings_of_a_generated_hook_are_read_back_for_either_shell() {
    let dir = TempDir::new("hooks-review");
    let flags = HookFlags {
        state_dir: Some("/srv/it's a state".into()),
        config_dir: Some("/srv/конфиг".into()),
        max_wait: Some(Duration::from_secs(900)),
    };
    for (os, exe) in [
        (Os::Linux, "/opt/o'brien/lr"),
        (Os::Windows, "C:\\o'brien\\lr.exe"),
    ] {
        let exe = Path::new(exe);
        write_hooks_with(os, dir.path(), exe, "ci", &flags).unwrap();
        let found = review(os, dir.path(), exe);
        assert_eq!(found.state, HookState::Current, "{os:?}");
        assert_eq!(found.settings, flags, "{os:?}");
        let moved = review(os, dir.path(), Path::new("/elsewhere/lr"));
        assert_eq!(moved.state, HookState::OtherBinary(exe.into()));
        assert_eq!(moved.settings, flags, "{os:?}");
    }
}

#[test]
fn a_hook_without_a_wait_is_outdated_and_gets_the_default_one() {
    let dir = TempDir::new("hooks-outdated");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "ci").unwrap();
    let text = std::fs::read_to_string(&files.started).unwrap();
    std::fs::write(&files.started, text.replace(" --max-wait 3600s", "")).unwrap();
    let found = review(Os::Linux, dir.path(), &exe());
    let [started, _] = hook_texts(Os::Linux, dir.path(), &exe(), "ci", &HookFlags::default());
    assert_eq!(found.state, HookState::Outdated(vec![started]));
    assert_eq!(found.settings.max_wait, Some(Duration::from_secs(3600)));
}

#[test]
fn a_hook_of_another_runner_or_a_foreign_file_is_not_taken_for_a_generated_one() {
    let dir = TempDir::new("hooks-foreign");
    let files = write_hooks(Os::Linux, dir.path(), &exe(), "other").unwrap();
    assert!(matches!(
        review(Os::Linux, dir.path(), &exe()).state,
        HookState::NotGenerated(why) if why.contains("job-started.sh")
    ));
    std::fs::remove_file(&files.started).unwrap();
    std::fs::remove_file(&files.completed).unwrap();
    assert_eq!(
        review(Os::Linux, dir.path(), &exe()).state,
        HookState::Missing(vec![files.started, files.completed])
    );
}

#[test]
fn the_command_that_writes_the_hooks_again_carries_every_setting() {
    let flags = HookFlags {
        state_dir: Some("/srv/a state".into()),
        config_dir: Some("/srv/config".into()),
        max_wait: Some(Duration::from_secs(900)),
    };
    assert_eq!(
        add_command(
            Os::Linux,
            Path::new("/opt/lr/localrunner"),
            "ci",
            "/opt/my runner",
            7200,
            &flags,
            None
        ),
        "/opt/lr/localrunner --state-dir '/srv/a state' --config-dir '/srv/config' unmanaged add ci --kind actions --dir '/opt/my runner' --ttl 7200s --max-wait 900s"
    );
}

#[test]
fn the_directory_flags_of_an_installation_are_those_that_differ_from_the_default() {
    let layout = Layout::new("/srv/state".into(), "/srv/state".into());
    assert_eq!(
        HookFlags::of_layout(&layout, Some(Path::new("/srv/state"))),
        HookFlags::default()
    );
    let layout = Layout::new("/srv/state".into(), "/srv/config".into());
    let flags = HookFlags::of_layout(&layout, Some(Path::new("/home/a")));
    assert_eq!(flags.state_dir, Some("/srv/state".into()));
    assert_eq!(flags.config_dir, Some("/srv/config".into()));
}

#[test]
fn a_script_that_no_version_writes_is_edited_and_its_wait_stays_in_the_command() {
    let changes = [
        ("localrunner-hook.log", "my.log"),
        (" slot ", " --state-dir '/a' --state-dir '/b' slot "),
        (" --log ", " --log '/mine' --log "),
    ];
    for (os, exe) in [(Os::Linux, "/opt/lr"), (Os::Windows, "C:\\lr.exe")] {
        for (from, to) in changes {
            let dir = TempDir::new("hooks-edited");
            let flags = HookFlags {
                max_wait: Some(Duration::from_secs(900)),
                ..HookFlags::default()
            };
            let files = write_hooks_with(os, dir.path(), Path::new(exe), "ci", &flags).unwrap();
            let text = std::fs::read_to_string(&files.started).unwrap();
            std::fs::write(&files.started, text.replace(from, to)).unwrap();
            for binary in [exe, "/elsewhere/lr"] {
                let found = review(os, dir.path(), Path::new(binary));
                assert!(
                    matches!(&found.state, HookState::NotGenerated(why) if why.contains("edited")),
                    "{to}: {found:?}"
                );
                assert_eq!(found.settings.max_wait, flags.max_wait, "{to}");
            }
        }
    }
}

#[tokio::test]
async fn the_registrations_are_printed_from_the_database_for_upgrade() {
    use clap::Parser;
    use lr_abstractions::{BrokerStore, UnmanagedRow};
    use lr_cli::commands::unmanaged_cmd::run_with;
    use lr_cli::commands::upgrade_hooks::Registration;
    use lr_cli::commands::{Cli, Command};
    let dir = TempDir::new("registrations");
    let layout = layout(&dir);
    std::fs::create_dir_all(&layout.root).unwrap();
    let store = lr_store::SqliteBrokerStore::open(&layout.root.join("broker.db")).unwrap();
    let row = UnmanagedRow {
        name: "gh".into(),
        kind: "actions".into(),
        dir: Some("/opt/runner".into()),
        ttl_s: 60,
        registered_at: lr_core::Timestamp(1),
        last_hook_at: None,
        last_hook: None,
        label: None,
        freeze: "on".into(),
    };
    store.put_unmanaged(row).await.unwrap();
    drop(store);
    let cli = Cli::try_parse_from(["localrunner", "unmanaged", "registrations"]).unwrap();
    let Command::Unmanaged { action } = cli.command else {
        panic!("not unmanaged");
    };
    let out = run_with(
        &layout,
        &exe(),
        Os::current(),
        action,
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    let found: Vec<Registration> = serde_json::from_str(&out.stdout.join("")).unwrap();
    assert_eq!(
        found,
        [Registration {
            name: "gh".into(),
            dir: "/opt/runner".into(),
            ttl_s: 60,
            freeze: true,
        }]
    );
}

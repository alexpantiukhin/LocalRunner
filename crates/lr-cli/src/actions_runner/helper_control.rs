//! Setting the helper up, starting and stopping it from the commands that need it.

use super::freezer::{Event, Freezer};
use super::helper::HelperFiles;
use super::{OsProcessTable, ProcessTable};
use crate::commands::service_cmd::autostart_inputs;
use crate::commands::upgrade_hooks::Registrations;
use crate::os_service::autostart::{
    daemon_off, daemon_on, daemon_path, daemon_program, daemon_state_dir, read_definition, starts,
    WINDOWS_LAUNCHER,
};
use crate::os_service::plans::{
    autostart_off, autostart_on, autostart_start, points_at, root_owned_binary, AutostartInputs,
    Entry,
};
use crate::os_service::{apply_all, Action, Os, OsSystem, System};
use crate::paths::{Layout, UNIX_DEFAULT};
use crate::render::Level;
use crate::unmanaged_hooks::{word, Account};
use lr_abstractions::Clock;
use lr_exec::SystemClock;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WITHIN: Duration = Duration::from_secs(15);
const KILLED_WITHIN: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
const ANOTHER: &str = "the helper that starts at login belongs to another installation (another state directory) and was left alone";

/// What the commands ask of this machine about the helper.
pub trait HelperHost: Send + Sync {
    /// Whether a command sets the helper up or removes it on its own.
    fn manages(&self) -> bool {
        true
    }
    /// Whether this process runs in a container.
    fn in_container(&self) -> bool;
    /// The OS user, other than this one, that owns the runner directory `dir`.
    fn other_user(&self, dir: &Path) -> Option<String>;
    /// Sets the helper of `layout` up with the binary `exe` and starts it; what was done, nothing
    /// when it runs already.
    fn turn_on(&self, layout: &Layout, exe: &Path) -> Result<Vec<String>, String>;
    /// Stops the helper of `layout`, removes its autostart entry and lets every listener go.
    fn turn_off(&self, layout: &Layout) -> Result<Vec<String>, String>;
    /// Sets the helper of the OS user `user` up as a LaunchDaemon (macOS, as root) with the binary
    /// `exe`, the state directory `state` (the user's default one when none) and `config`.
    fn turn_on_for(
        &self,
        _user: &str,
        _exe: &Path,
        _state: Option<&Path>,
        _config: Option<&Path>,
    ) -> Result<Vec<String>, String> {
        Err(DAEMON_MACOS_ONLY.into())
    }
    /// Removes the LaunchDaemon that runs the helper as `user`.
    fn turn_off_for(&self, _user: &str, _exe: &Path) -> Result<Vec<String>, String> {
        Err(DAEMON_MACOS_ONLY.into())
    }
}

const DAEMON_MACOS_ONLY: &str = "--user sets up a LaunchDaemon and is for macOS only; on this OS run `unmanaged helper on` or `off` as that user";
const DAEMON_WITHIN: Duration = Duration::from_secs(30);

/// The command root runs to set the daemon helper of `user` up (`on`) or to remove it.
pub fn root_command(exe: &Path, on: bool, user: &str) -> String {
    let switch = if on { "on" } else { "off" };
    format!(
        "sudo {} unmanaged helper {switch} --user {}",
        word(Os::MacOs, &exe.display().to_string()),
        word(Os::MacOs, user)
    )
}

fn root_command_for(inputs: &AutostartInputs, on: bool) -> String {
    let mut command = root_command(&inputs.exe, on, &inputs.user);
    let default = inputs.home.join(UNIX_DEFAULT);
    let mut flag = |name: &str, dir: &Path| {
        command.push_str(&format!(
            " {name} {}",
            word(Os::MacOs, &dir.display().to_string())
        ));
    };
    if on && inputs.state_dir != default {
        flag("--state-dir", &inputs.state_dir);
    }
    if let Some(config) = inputs.config_dir.as_deref().filter(|_| on) {
        flag("--config-dir", config);
    }
    command
}

fn is_current(files: &HelperFiles, version: &str) -> bool {
    files.runs() && files.info().is_some_and(|info| info.version == version)
}

/// The root-owned copy of the binary that a helper LaunchDaemon runs.
pub fn helper_binary(_os: Os) -> PathBuf {
    PathBuf::from("/usr/local/libexec/al-localrunner/helper/localrunner")
}

fn copy_dir(copy: &Path) -> PathBuf {
    copy.parent().unwrap_or(copy).to_path_buf()
}

/// Puts `exe` in place of the copy `copy`, in directories that only root writes.
fn copy_binary(exe: &Path, copy: &Path) -> Vec<Action> {
    let mut plan = vec![Action::RootOnly {
        path: copy_dir(&copy_dir(copy)),
        dir: true,
    }];
    plan.extend(root_owned_binary(exe, copy));
    plan
}

/// Removes the copy unless one of the daemons `others`, beside the one of `user`, runs it.
fn copy_removal(user: &str, others: &[HelperDaemon]) -> Option<Action> {
    let copy = helper_binary(Os::MacOs);
    let used = others
        .iter()
        .any(|d| d.user != user && daemon_program(&d.definition).as_ref() == Some(&copy));
    (!used).then(|| Action::RemoveDirAll(copy_dir(&copy)))
}

/// Copies the binary of `inputs` to [`helper_binary`], installs the copy as a LaunchDaemon of
/// `inputs.user` and waits for it `within`; a repeated run replaces the copy and starts it again.
/// `runs` says whether that user can execute the copy. Without `elevated` rights nothing is
/// touched. A daemon that does not start is removed again, and so is the copy unless a daemon of
/// `others` or the one that was there before runs it.
#[allow(clippy::too_many_arguments)]
pub fn turn_on_daemon(
    files: &HelperFiles,
    inputs: &AutostartInputs,
    system: &dyn System,
    runs: &dyn Fn(&Path) -> bool,
    definition: Option<&str>,
    others: &[HelperDaemon],
    agent: Option<&AutostartInputs>,
    version: &str,
    elevated: bool,
    (table, clock): (Arc<dyn ProcessTable>, Arc<dyn Clock>),
    within: Duration,
) -> Result<bool, String> {
    if !elevated {
        return Err(format!(
            "a LaunchDaemon needs root; run: {}",
            root_command_for(inputs, true)
        ));
    }
    if definition.is_some_and(|definition| !points_at(definition, inputs)) {
        return Err(ANOTHER.into());
    }
    let mut daemon = inputs.clone();
    daemon.exe = helper_binary(inputs.os);
    apply_all(system, &copy_binary(&inputs.exe, &daemon.exe))?;
    if !runs(&daemon.exe) {
        let kept = definition.is_some_and(|definition| starts(definition, &daemon));
        if let Some(removal) = copy_removal(&inputs.user, others).filter(|_| !kept) {
            let _ = system.apply(&removal);
        }
        return Err(format!(
            "the OS user {} cannot run {}; no helper was started",
            inputs.user,
            daemon.exe.display()
        ));
    }
    let plan = daemon_on(&daemon);
    let agent_off = agent.map(autostart_off).unwrap_or_default();
    let (unload, remove) = agent_off.split_at(agent_off.len().min(1));
    apply_all(system, &plan[..1])?;
    apply_all(system, unload)?;
    let mut left = None;
    let started = end_running(files, WITHIN).and_then(|()| {
        left = let_go(files, table, clock).err();
        apply_all(system, &plan[1..])?;
        match until(within, || is_current(files, version)) {
            true => Ok(()),
            false => Err(match files.log().exists() {
                true => format!(
                    "the helper did not start; its log: {}",
                    files.log().display()
                ),
                false => "the helper did not start".to_string(),
            }),
        }
    });
    let started = started.and_then(|()| apply_all(system, remove).map(|()| true));
    started.map_err(|e| {
        for undo in daemon_off(&daemon)
            .into_iter()
            .chain(copy_removal(&inputs.user, others))
        {
            let _ = system.apply(&undo);
        }
        for again in agent.map(autostart_on).unwrap_or_default() {
            if matches!(again, Action::Run { .. }) {
                let _ = system.apply(&again);
            }
        }
        match left {
            Some(left) => format!("{e}; {left}"),
            None => e,
        }
    })
}

/// What the user of an installed daemon helper can do without root: `false` when it runs with
/// `version`. A daemon that runs the copy of root is only waited for `within`: an older copy is an
/// error with the root command. One that runs the binary of `inputs` is asked to end, launchd
/// starts it again, and the new one is waited for `within`.
pub fn refresh_daemon(
    files: &HelperFiles,
    inputs: &AutostartInputs,
    definition: &str,
    version: &str,
    within: Duration,
) -> Result<bool, String> {
    let as_root = root_command_for(inputs, true);
    let mut daemon = inputs.clone();
    daemon.exe = helper_binary(inputs.os);
    let copied = starts(definition, &daemon);
    if !copied && !starts(definition, inputs) {
        return Err(format!(
            "the LaunchDaemon of the helper starts another binary; run: {as_root}"
        ));
    }
    if is_current(files, version) {
        return Ok(false);
    }
    if copied && files.runs() && files.info().is_some() {
        return Err(format!("the helper runs an older copy; run: {as_root}"));
    }
    let request = files.stop_request();
    if files.runs() {
        std::fs::write(&request, "").map_err(|e| format!("{}: {e}", request.display()))?;
    }
    let started = until(within, || is_current(files, version));
    let _ = std::fs::remove_file(&request);
    match started {
        true => Ok(true),
        false => Err(format!(
            "launchd did not start the helper again; its log: {}; run: {as_root}",
            files.log().display()
        )),
    }
}

/// Removes the daemon helper of `inputs`, whose plist is `definition`, and lets go what it held;
/// the copy of the binary goes too when none of the daemons `others` of another user runs it.
/// Without `elevated` rights nothing is touched.
pub fn turn_off_daemon(
    files: &HelperFiles,
    inputs: &AutostartInputs,
    system: &dyn System,
    definition: &str,
    others: &[HelperDaemon],
    elevated: bool,
    (table, clock): (Arc<dyn ProcessTable>, Arc<dyn Clock>),
) -> Result<Vec<String>, String> {
    if !elevated {
        return Err(format!(
            "the helper of the OS user {} is a LaunchDaemon, which only root removes; run: {}",
            inputs.user,
            root_command_for(inputs, false)
        ));
    }
    if daemon_state_dir(definition).as_deref() != Some(inputs.state_dir.as_path()) {
        return Err(ANOTHER.into());
    }
    apply_all(system, &daemon_off(inputs))?;
    let mut lines = stop(files, table, clock, WITHIN)?;
    if let Some(removal) = copy_removal(&inputs.user, others) {
        system.apply(&removal)?;
    }
    lines.push(format!(
        "the LaunchDaemon that froze idle Actions runners of {} is removed",
        inputs.user
    ));
    Ok(lines)
}

/// A LaunchDaemon of this machine that runs a freeze helper.
#[derive(Debug, Clone)]
pub struct HelperDaemon {
    /// The OS user it runs as.
    pub user: String,
    /// Its plist.
    pub definition: String,
}

/// What `uninstall` knows of the helper LaunchDaemons of this machine.
#[derive(Debug, Clone, Default)]
pub struct HelperDaemons {
    /// Every one of them.
    pub found: Vec<HelperDaemon>,
    /// This process runs with the rights to remove them.
    pub elevated: bool,
}

/// The helper LaunchDaemons of this machine; none on another OS than macOS.
#[cfg(target_os = "macos")]
pub fn helper_daemons() -> Vec<HelperDaemon> {
    let Ok(entries) = std::fs::read_dir(crate::os_service::autostart::DAEMON_DIR) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            let user = file
                .strip_prefix(crate::os_service::autostart::DAEMON_PREFIX)?
                .strip_suffix(".plist")?;
            Some(HelperDaemon {
                user: user.to_string(),
                definition: std::fs::read_to_string(entry.path()).ok()?,
            })
        })
        .collect()
}

/// The helper LaunchDaemons of this machine; none on another OS than macOS.
#[cfg(not(target_os = "macos"))]
pub fn helper_daemons() -> Vec<HelperDaemon> {
    Vec::new()
}

/// Whether one of the daemon helpers `found` serves the state directory `state_dir`.
pub fn serves(found: &[HelperDaemon], state_dir: &Path) -> bool {
    found
        .iter()
        .any(|d| daemon_state_dir(&d.definition).as_deref() == Some(state_dir))
}

fn daemon_serving(state_dir: &Path) -> Option<(String, String)> {
    helper_daemons()
        .into_iter()
        .find(|d| daemon_state_dir(&d.definition).as_deref() == Some(state_dir))
        .map(|d| (d.user, d.definition))
}

/// Those of `found` that `uninstall` of the state directory `state_dir` and the binary `exe` has
/// to remove: the ones that serve that directory or start that binary or [`helper_binary`].
pub fn uninstall_daemons(
    found: &[HelperDaemon],
    state_dir: &Path,
    exe: &Path,
) -> Vec<HelperDaemon> {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let binary = real(exe);
    let copy = helper_binary(Os::MacOs);
    found
        .iter()
        .filter(|d| {
            daemon_state_dir(&d.definition).as_deref() == Some(state_dir)
                || daemon_program(&d.definition)
                    .is_some_and(|program| program == copy || real(&program) == binary)
        })
        .cloned()
        .collect()
}

fn serving_inputs(layout: &Layout, user: &str) -> Result<AutostartInputs, String> {
    let mut inputs = autostart_inputs(layout, Entry::Freezer)?;
    inputs.user = user.into();
    Ok(inputs)
}

/// The refusal of `uninstall` while the daemon helpers `left` are there and this process cannot
/// remove them; `exe` is the binary root runs.
pub fn daemons_refusal(left: &[HelperDaemon], exe: &Path) -> String {
    let each: Vec<String> = left
        .iter()
        .map(|d| {
            format!(
                "the helper of the OS user {} is a LaunchDaemon, which only root removes; run first: {}",
                d.user,
                root_command(exe, false, &d.user)
            )
        })
        .collect();
    format!(
        "nothing was removed: {}; then run `localrunner uninstall` again",
        each.join("; ")
    )
}

/// Removes the daemon helper `daemon`, of the state directory of `layout` or of another one,
/// through `system`; with `dry_run` only its actions go to `system`.
pub fn remove_daemon(
    layout: &Layout,
    daemon: &HelperDaemon,
    others: &[HelperDaemon],
    system: &dyn System,
    dry_run: bool,
) -> Result<Vec<String>, String> {
    let mut inputs = serving_inputs(layout, &daemon.user)?;
    inputs.state_dir = daemon_state_dir(&daemon.definition).ok_or_else(|| {
        format!(
            "{}: not a helper daemon",
            daemon_path(&daemon.user).display()
        )
    })?;
    if dry_run {
        apply_all(system, &daemon_off(&inputs))?;
        if let Some(removal) = copy_removal(&inputs.user, others) {
            system.apply(&removal)?;
        }
        return Ok(Vec::new());
    }
    turn_off_daemon(
        &HelperFiles::in_dir(&inputs.state_dir.join("unmanaged")),
        &inputs,
        system,
        &daemon.definition,
        others,
        true,
        (Arc::new(OsProcessTable), Arc::new(SystemClock)),
    )
}

#[cfg(unix)]
fn account_named(user: &str) -> Option<(u32, PathBuf)> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(user).ok()?;
    let entry = unsafe { libc::getpwnam(name.as_ptr()).as_ref() }?;
    let home = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    Some((
        entry.pw_uid,
        std::ffi::OsStr::from_bytes(home.to_bytes()).into(),
    ))
}

#[cfg(not(unix))]
fn account_named(_user: &str) -> Option<(u32, PathBuf)> {
    None
}

fn daemon_inputs(
    user: &str,
    exe: &Path,
    state: Option<&Path>,
    config: Option<&Path>,
) -> Result<AutostartInputs, String> {
    if Os::current() != Os::MacOs {
        return Err(DAEMON_MACOS_ONLY.into());
    }
    let (uid, home) = account_named(user).ok_or_else(|| format!("there is no OS user {user}"))?;
    Ok(AutostartInputs {
        os: Os::MacOs,
        exe: exe.to_path_buf(),
        entry: Entry::Freezer,
        state_dir: state.map_or_else(|| home.join(UNIX_DEFAULT), Path::to_path_buf),
        config_dir: config.map(Path::to_path_buf),
        home,
        uid,
        user: user.into(),
        principal: uid.to_string(),
    })
}

fn helper_lines() -> Vec<String> {
    vec![
        "a helper of this OS user runs now and after every login: it freezes the idle Actions runners of this user while another runner holds the slot of the pool".to_string(),
    ]
}

/// This machine.
pub struct OsHelper;

impl HelperHost for OsHelper {
    fn in_container(&self) -> bool {
        crate::host::in_container()
    }

    fn other_user(&self, dir: &Path) -> Option<String> {
        let owner = crate::unmanaged_hooks::other_owner(dir, Path::new(""), None)?;
        Some(match owner.account {
            Account::Name(name) => name,
            Account::Uid(uid) => format!("with uid {uid}"),
            Account::Unknown => format!("that owns {}", dir.display()),
        })
    }

    fn turn_on(&self, layout: &Layout, exe: &Path) -> Result<Vec<String>, String> {
        let mut inputs = autostart_inputs(layout, Entry::Freezer)?;
        inputs.exe = exe.to_path_buf();
        let launcher = exe.with_file_name(WINDOWS_LAUNCHER);
        if inputs.os == Os::Windows && !launcher.is_file() {
            return Err(format!(
                "{} is missing next to the binary; install both files again",
                launcher.display()
            ));
        }
        let files = HelperFiles::of(layout);
        let version = env!("CARGO_PKG_VERSION");
        if let Some((user, daemon)) = daemon_serving(&layout.root) {
            inputs.user = user;
            let started = refresh_daemon(&files, &inputs, &daemon, version, DAEMON_WITHIN)?;
            return Ok(match started {
                true => vec![format!(
                    "the LaunchDaemon helper of the OS user {} was started again",
                    inputs.user
                )],
                false => Vec::new(),
            });
        }
        let definition = read_definition(&inputs);
        let started = turn_on(
            &files,
            &inputs,
            &OsSystem,
            definition.as_deref(),
            version,
            (Arc::new(OsProcessTable), Arc::new(SystemClock)),
            WITHIN,
        )
        .map_err(|e| match inputs.os {
            Os::Linux if e != ANOTHER => format!(
                "{e}; it needs the systemd user manager of this OS user: as root `loginctl enable-linger {}`, then in a login session of that user",
                inputs.user
            ),
            _ => e,
        })?;
        if !started {
            return Ok(Vec::new());
        }
        let mut lines = helper_lines();
        lines.extend(
            crate::commands::service_cmd::linger_hint(inputs.os, true, false).map(str::to_string),
        );
        Ok(lines)
    }

    fn turn_off(&self, layout: &Layout) -> Result<Vec<String>, String> {
        let inputs = autostart_inputs(layout, Entry::Freezer)?;
        let files = HelperFiles::of(layout);
        if let Some((user, daemon)) = daemon_serving(&layout.root) {
            return turn_off_daemon(
                &files,
                &serving_inputs(layout, &user)?,
                &OsSystem,
                &daemon,
                &helper_daemons(),
                crate::host::is_elevated(),
                (Arc::new(OsProcessTable), Arc::new(SystemClock)),
            );
        }
        let definition = read_definition(&inputs);
        let end = || {
            stop(
                &files,
                Arc::new(OsProcessTable),
                Arc::new(SystemClock),
                WITHIN,
            )
        };
        let ran = files.runs();
        let mut lines = end()?;
        match definition {
            None if !ran => return Ok(lines),
            None => {}
            Some(found) if points_at(&found, &inputs) => {
                apply_all(&OsSystem, &autostart_off(&inputs))?;
                lines.extend(end()?);
            }
            Some(_) => {
                lines.push(ANOTHER.into());
                return Ok(lines);
            }
        }
        lines.push("the helper that freezes idle Actions runners is stopped and removed".into());
        Ok(lines)
    }

    fn turn_on_for(
        &self,
        user: &str,
        exe: &Path,
        state: Option<&Path>,
        config: Option<&Path>,
    ) -> Result<Vec<String>, String> {
        let inputs = daemon_inputs(user, exe, state, config)?;
        let elevated = crate::host::is_elevated();
        let mut plain = inputs.clone();
        plain.config_dir = None;
        let agent = [&inputs, &plain]
            .into_iter()
            .find(|a| read_definition(a).is_some_and(|d| points_at(&d, a)));
        let definition = std::fs::read_to_string(daemon_path(user)).ok();
        let started = turn_on_daemon(
            &HelperFiles::in_dir(&inputs.state_dir.join("unmanaged")),
            &inputs,
            &OsSystem,
            &|copy| crate::unmanaged_hooks::user_runs(inputs.uid, copy),
            definition.as_deref(),
            &helper_daemons(),
            agent,
            env!("CARGO_PKG_VERSION"),
            elevated,
            (Arc::new(OsProcessTable), Arc::new(SystemClock)),
            DAEMON_WITHIN,
        )?;
        Ok(match started {
            true => vec![format!(
                "a helper runs now as the OS user {user} and after every start of the machine (a LaunchDaemon): it freezes the idle Actions runners of that user while another runner holds the slot of the pool"
            )],
            false => Vec::new(),
        })
    }

    fn turn_off_for(&self, user: &str, exe: &Path) -> Result<Vec<String>, String> {
        let mut inputs = daemon_inputs(user, exe, None, None)?;
        let Ok(definition) = std::fs::read_to_string(daemon_path(user)) else {
            return Ok(vec![format!(
                "there is no helper daemon of the OS user {user}"
            )]);
        };
        inputs.state_dir = daemon_state_dir(&definition)
            .ok_or_else(|| format!("{}: not a helper daemon", daemon_path(user).display()))?;
        turn_off_daemon(
            &HelperFiles::in_dir(&inputs.state_dir.join("unmanaged")),
            &inputs,
            &OsSystem,
            &definition,
            &helper_daemons(),
            crate::host::is_elevated(),
            (Arc::new(OsProcessTable), Arc::new(SystemClock)),
        )
    }
}

fn until(within: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + within;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

fn end_running(files: &HelperFiles, within: Duration) -> Result<(), String> {
    if !files.runs() {
        return Ok(());
    }
    let request = files.stop_request();
    std::fs::write(&request, "").map_err(|e| format!("{}: {e}", request.display()))?;
    let mut ended = until(within, || !files.runs());
    if !ended {
        if let Some(info) = files.info() {
            let _ = lr_exec::kill_process(info.pid, info.start);
            ended = until(KILLED_WITHIN, || !files.runs());
        }
    }
    let _ = std::fs::remove_file(&request);
    match ended {
        true => Ok(()),
        false => Err(format!(
            "the running helper does not end; its log: {}",
            files.log().display()
        )),
    }
}

/// Stops the helper of `files` within `within`, by force after that, and lets go what it left
/// frozen; what was let go.
pub fn stop(
    files: &HelperFiles,
    table: Arc<dyn ProcessTable>,
    clock: Arc<dyn Clock>,
    within: Duration,
) -> Result<Vec<String>, String> {
    end_running(files, within)?;
    let_go(files, table, clock)
}

fn let_go(
    files: &HelperFiles,
    table: Arc<dyn ProcessTable>,
    clock: Arc<dyn Clock>,
) -> Result<Vec<String>, String> {
    if !files.record().exists() {
        return Ok(Vec::new());
    }
    let Some(_hold) = files.hold(env!("CARGO_PKG_VERSION"))? else {
        return Err("another helper was started meanwhile".into());
    };
    let (freezer, events) = Freezer::start(table, clock, files.record());
    let failed = !freezer.held().is_empty() || events.iter().any(|e| matches!(e, Event::Record(_)));
    let lines: Vec<String> = events.iter().map(Event::to_string).collect();
    match failed {
        true => Err(lines.join("; ")),
        false => Ok(lines),
    }
}

/// Installs and starts the helper of `inputs` through `system` and waits for it `within`; `false`
/// when it runs already with this binary and `version`. `definition` is the autostart entry the OS
/// holds: one of another installation is an error and stays. What the replaced helper left frozen
/// is let go through the process table before the new one starts, which may fail.
pub fn turn_on(
    files: &HelperFiles,
    inputs: &AutostartInputs,
    system: &dyn System,
    definition: Option<&str>,
    version: &str,
    (table, clock): (Arc<dyn ProcessTable>, Arc<dyn Clock>),
    within: Duration,
) -> Result<bool, String> {
    if let Some(definition) = definition {
        if !points_at(definition, inputs) {
            return Err(ANOTHER.into());
        }
        let current = files.info().is_some_and(|info| info.version == version);
        if current && files.runs() && starts(definition, inputs) {
            return Ok(false);
        }
    }
    let domain = format!("gui/{}", inputs.uid);
    if inputs.os == Os::MacOs
        && system
            .apply(&Action::run("launchctl", &["print", &domain]))
            .is_err()
    {
        return Err(format!(
            "the OS user {} has no GUI session, so launchd takes no LaunchAgent of it; set the helper up once as a LaunchDaemon of that user: {}",
            inputs.user,
            root_command_for(inputs, true)
        ));
    }
    end_running(files, WITHIN)?;
    let left = let_go(files, table, clock).err();
    install_and_start(files, inputs, system, within)
        .map(|()| true)
        .map_err(|e| match left {
            Some(left) => format!("{e}; {left}"),
            None => e,
        })
}

fn install_and_start(
    files: &HelperFiles,
    inputs: &AutostartInputs,
    system: &dyn System,
    within: Duration,
) -> Result<(), String> {
    std::fs::create_dir_all(&inputs.state_dir)
        .map_err(|e| format!("{}: {e}", inputs.state_dir.display()))?;
    apply_all(system, &autostart_on(inputs))?;
    apply_all(system, &autostart_start(inputs))?;
    match until(within, || files.runs()) {
        true => Ok(()),
        false => Err(format!(
            "the helper did not start; its log: {}",
            files.log().display()
        )),
    }
}

/// The command that sets the helper up, for the hint after a failure.
pub fn on_command(exe: &Path) -> String {
    format!("{} unmanaged helper on", exe.display())
}

/// What is left to do for the runner `name`, whose processes belong to the OS user `user`.
pub fn other_user_line(name: &str, user: &str) -> String {
    format!(
        "unmanaged runner {name} belongs to another OS user, whose processes only a helper of that user can freeze: as the OS user {user} run `localrunner unmanaged helper on` with a localrunner of this version (again after every upgrade)"
    )
}

/// Sets the helper up after an upgrade for the registrations `found`; the lines for the report.
pub fn after_upgrade(
    host: &dyn HelperHost,
    layout: &Layout,
    exe: &Path,
    found: &Registrations,
) -> Vec<(Level, String)> {
    let Registrations::Known(found) = found else {
        return Vec::new();
    };
    if host.in_container() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut mine = Vec::new();
    for r in found.iter().filter(|r| r.freeze) {
        match host.other_user(Path::new(&r.dir)) {
            Some(user) => lines.push((
                Level::Warn,
                other_user_advice(Os::current(), exe, &r.name, &user),
            )),
            None => mine.push(r.name.as_str()),
        }
    }
    if !mine.is_empty() {
        match host.turn_on(layout, exe) {
            Ok(done) => lines.extend(done.into_iter().map(|line| (Level::Info, line))),
            Err(e) => lines.push((
                Level::Warn,
                format!(
                    "idle unmanaged runners ({}) are not frozen while another one holds the slot: {}",
                    mine.join(", "),
                    with_on_command(&e, exe)
                ),
            )),
        }
    }
    lines
}

/// `e` of a helper that could not be set up, with the command that sets it up unless it names one.
pub fn with_on_command(e: &str, exe: &Path) -> String {
    match e.contains("unmanaged helper on") {
        true => e.to_string(),
        false => format!("{e}; run: {}", on_command(exe)),
    }
}

/// [`other_user_line`], with the root command of macOS for a user without a GUI session.
pub fn other_user_advice(os: Os, exe: &Path, name: &str, user: &str) -> String {
    let line = other_user_line(name, user);
    match os {
        Os::MacOs if !user.contains(' ') => format!(
            "{line}; a user without a GUI session needs, once and after every upgrade, `{}` instead",
            root_command(exe, true, user)
        ),
        _ => line,
    }
}

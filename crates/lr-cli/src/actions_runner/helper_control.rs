//! Setting the helper up, starting and stopping it from the commands that need it.

use super::freezer::{Event, Freezer};
use super::helper::HelperFiles;
use super::{OsProcessTable, ProcessTable};
use crate::commands::service_cmd::autostart_inputs;
use crate::commands::upgrade_hooks::Registrations;
use crate::os_service::autostart::{read_definition, starts, WINDOWS_LAUNCHER};
use crate::os_service::plans::{
    autostart_off, autostart_on, autostart_start, points_at, AutostartInputs, Entry,
};
use crate::os_service::{apply_all, Os, OsSystem, System};
use crate::paths::Layout;
use crate::render::Level;
use crate::unmanaged_hooks::Account;
use lr_abstractions::Clock;
use lr_exec::SystemClock;
use std::path::Path;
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
        let definition = read_definition(&inputs);
        let version = env!("CARGO_PKG_VERSION");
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
        let mut lines = vec![
            "a helper of this OS user runs now and after every login: it freezes the idle Actions runners of this user while another runner holds the slot of the pool".to_string(),
        ];
        lines.extend(
            crate::commands::service_cmd::linger_hint(inputs.os, true, false).map(str::to_string),
        );
        Ok(lines)
    }

    fn turn_off(&self, layout: &Layout) -> Result<Vec<String>, String> {
        let inputs = autostart_inputs(layout, Entry::Freezer)?;
        let files = HelperFiles::of(layout);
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
    let mut mine = false;
    for r in found.iter().filter(|r| r.freeze) {
        match host.other_user(Path::new(&r.dir)) {
            Some(user) => lines.push((Level::Warn, other_user_line(&r.name, &user))),
            None => mine = true,
        }
    }
    if mine {
        match host.turn_on(layout, exe) {
            Ok(done) => lines.extend(done.into_iter().map(|line| (Level::Info, line))),
            Err(e) => lines.push((
                Level::Warn,
                format!(
                    "idle unmanaged runners are not frozen while another one holds the slot: {e}; run: {}",
                    on_command(exe)
                ),
            )),
        }
    }
    lines
}

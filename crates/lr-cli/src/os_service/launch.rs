//! How the OS starts a role of this node: a systemd system unit, a systemd user unit, a Windows
//! service, or by hand. `upgrade` restarts a role the way it was started, so the service
//! manager keeps owning it.

use super::autostart::{unit_for_argv, Entry};
use super::Os;

/// What starts a role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    /// An enabled systemd unit of the system manager (restarted with administrator rights).
    SystemUnit(String),
    /// A systemd unit of the user manager (`autostart on`).
    UserUnit(String),
    /// A Windows service.
    WindowsService(String),
    /// No unit: a process started by hand or by `up`.
    Manual,
}

/// An enabled system unit that starts the hub or a runner and that localrunner did not install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemUnit {
    /// The unit's name.
    pub name: String,
    /// Whether it runs now, when the manager said.
    pub running: Option<bool>,
    /// Whether it is enabled until the next reboot only (`enabled-runtime`).
    pub runtime: bool,
}

/// The system unit of `entry` that localrunner did not install: `None` when the entry's runner
/// has its `managed` OS service, or no such unit is enabled.
pub fn unmanaged_unit(
    entry: &Entry,
    managed: bool,
    probe: &dyn ServiceProbe,
) -> Option<SystemUnit> {
    if managed {
        return None;
    }
    let name = entry.unit();
    let state = probe.system_unit_state(&name)?;
    matches!(state.as_str(), "enabled" | "enabled-runtime").then(|| SystemUnit {
        running: probe.system_unit_running(&name),
        runtime: state == "enabled-runtime",
        name,
    })
}

/// Questions about the service managers of this machine.
pub trait ServiceProbe {
    /// Whether the system manager has `unit` enabled.
    fn system_unit_enabled(&self, unit: &str) -> bool;
    /// The enablement state the system manager gives `unit` (`enabled`, `static`, ...); `None`
    /// when it does not say.
    fn system_unit_state(&self, unit: &str) -> Option<String>;
    /// Whether the system unit runs; `None` when the manager does not say.
    fn system_unit_running(&self, unit: &str) -> Option<bool>;
    /// Whether the unit file of the user manager exists.
    fn user_unit_exists(&self, unit: &str) -> bool;
    /// Whether the Windows service `name` is installed.
    fn windows_service_exists(&self, name: &str) -> bool;
    /// The pid the manager reports for the unit, when it runs.
    fn main_pid(&self, mode: &LaunchMode) -> Option<u32>;
}

/// The runner name that `argv` (`runner run --name N`) starts.
fn runner_name(argv: &[String]) -> Option<&str> {
    if argv.first().map(String::as_str) != Some("runner") {
        return None;
    }
    argv.iter()
        .position(|a| a == "--name")
        .and_then(|i| argv.get(i + 1))
        .map(String::as_str)
}

/// How the role that `argv` (`hub run ...`, `runner run [--name N] ...`) is started on `os`: an
/// enabled system unit wins over a user unit; macOS keeps its own launchd path.
pub fn launch_mode(os: Os, argv: &[String], probe: &dyn ServiceProbe) -> LaunchMode {
    match os {
        Os::Linux => {
            let Some(unit) = unit_for_argv(argv) else {
                return LaunchMode::Manual;
            };
            if probe.system_unit_enabled(&unit) {
                LaunchMode::SystemUnit(unit)
            } else if probe.user_unit_exists(&unit) {
                LaunchMode::UserUnit(unit)
            } else {
                LaunchMode::Manual
            }
        }
        Os::Windows => {
            let service =
                runner_name(argv).map(|n| super::runner_service::service_name(Os::Windows, n));
            match service {
                Some(name) if probe.windows_service_exists(&name) => {
                    LaunchMode::WindowsService(name)
                }
                _ => LaunchMode::Manual,
            }
        }
        Os::MacOs => LaunchMode::Manual,
    }
}

/// The text a started role is reported with: its pid, or the unit that owns it when the
/// manager does not give a pid (a pid of 0 is never printed).
pub fn started_line(argv: &[String], pid: u32) -> String {
    let role = argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
    match pid {
        0 => match unit_for_argv(argv) {
            Some(unit) => format!("{role}: started (systemd unit {unit})"),
            None => format!("{role}: started (by its service manager)"),
        },
        pid => format!("{role}: started (pid {pid})"),
    }
}

/// How `sudo` is used to restart a system unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restart {
    /// Run this command as it is.
    Run(Vec<String>),
    /// Nothing can be run here; the human runs this command.
    ByHand(String),
}

/// The command that restarts the system unit `unit`: as it is for root, through `sudo` with a
/// terminal (it may ask for a password), through `sudo -n` when `passwordless` (sudoers lets
/// this very command run), otherwise the exact command for a human.
pub fn system_restart(
    unit: &str,
    is_root: bool,
    has_terminal: bool,
    passwordless: impl FnOnce(&[String]) -> bool,
) -> Restart {
    let base = [
        "systemctl".to_string(),
        "restart".to_string(),
        unit.to_string(),
    ];
    if is_root {
        return Restart::Run(base.to_vec());
    }
    if has_terminal {
        let mut argv = vec!["sudo".to_string()];
        argv.extend(base);
        return Restart::Run(argv);
    }
    let probe: Vec<String> = ["sudo", "-n", "-l"]
        .into_iter()
        .map(String::from)
        .chain(base.iter().cloned())
        .collect();
    if passwordless(&probe) {
        let mut argv: Vec<String> = ["sudo", "-n"].into_iter().map(String::from).collect();
        argv.extend(base);
        return Restart::Run(argv);
    }
    Restart::ByHand(format!("sudo {}", base.join(" ")))
}

/// The probe that asks the real service managers of this machine.
pub struct SystemProbe;

fn succeeded(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

impl ServiceProbe for SystemProbe {
    fn system_unit_enabled(&self, unit: &str) -> bool {
        cfg!(target_os = "linux") && succeeded("systemctl", &["is-enabled", "--quiet", unit])
    }

    fn system_unit_state(&self, unit: &str) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let out = std::process::Command::new("systemctl")
            .args(["is-enabled", unit])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn system_unit_running(&self, unit: &str) -> Option<bool> {
        super::state::named_service_running(Os::Linux, unit)
    }

    fn user_unit_exists(&self, unit: &str) -> bool {
        super::home_dir().is_ok_and(|h| h.join(".config/systemd/user").join(unit).is_file())
    }

    fn windows_service_exists(&self, name: &str) -> bool {
        cfg!(windows) && succeeded("sc.exe", &["query", name])
    }

    fn main_pid(&self, mode: &LaunchMode) -> Option<u32> {
        let (scope, unit): (&[&str], &str) = match mode {
            LaunchMode::SystemUnit(u) => (&[], u),
            LaunchMode::UserUnit(u) => (&["--user"], u),
            _ => return None,
        };
        let out = std::process::Command::new("systemctl")
            .args(scope)
            .args(["show", "-p", "MainPID", "--value", unit])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|p| *p != 0)
    }
}

/// Restarts the system unit `unit` with administrator rights and returns the pid it reports
/// (0 when it has none yet). Without rights and without a terminal nothing is waited for: the
/// error names the exact command to run by hand.
pub fn restart_system_unit(unit: &str, probe: &dyn ServiceProbe) -> std::io::Result<u32> {
    use std::io::IsTerminal;
    let plan = system_restart(
        unit,
        crate::host::is_elevated(),
        std::io::stdin().is_terminal(),
        |argv| {
            succeeded(
                &argv[0],
                &argv[1..].iter().map(String::as_str).collect::<Vec<_>>(),
            )
        },
    );
    match plan {
        Restart::Run(argv) => {
            let may_ask = argv[0] == "sudo" && argv.get(1).is_none_or(|a| a != "-n");
            let pause = may_ask.then(crate::commands::slow::pause);
            let status = std::process::Command::new(&argv[0]).args(&argv[1..]).status()?;
            drop(pause);
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "`{}` failed",
                    argv.join(" ")
                )));
            }
            Ok(probe
                .main_pid(&LaunchMode::SystemUnit(unit.to_string()))
                .unwrap_or(0))
        }
        Restart::ByHand(command) => Err(std::io::Error::other(format!(
            "the unit {unit} needs administrator rights and there is no terminal for `sudo`; the upgrade mark is released, run: {command}"
        ))),
    }
}

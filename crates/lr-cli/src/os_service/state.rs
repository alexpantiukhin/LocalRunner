//! The running state of the broker service, read without administrator rights.

use super::{programs, service_name, Os};
use std::process::Command;
use std::time::Duration;

/// How long a question to the OS service manager may take before its answer counts as unknown.
pub const MANAGER_WITHIN: Duration = Duration::from_secs(10);

/// Runs the blocking question `ask` to the service manager (`sc.exe`, `systemctl`, `launchctl`)
/// off the async workers, for at most [`MANAGER_WITHIN`]; `unknown` when it takes longer or
/// cannot be run.
pub async fn ask_manager<T: Send + 'static>(
    unknown: T,
    ask: impl FnOnce() -> T + Send + 'static,
) -> T {
    match tokio::time::timeout(MANAGER_WITHIN, tokio::task::spawn_blocking(ask)).await {
        Ok(Ok(answer)) => answer,
        _ => unknown,
    }
}

/// The state from `sc.exe query` output: `Some(true)` for `RUNNING`, `Some(false)` for another
/// state, `None` when the output has no state line. The line is found by its `STATE` key and,
/// when a localised `sc.exe` translates the key, by position: `TYPE` is the first line whose
/// value starts with a number, the state is the second, and its number 4 means running.
pub fn parse_sc_state(output: &str) -> Option<bool> {
    sc_code(output).map(|code| code == 4)
}

fn sc_code(output: &str) -> Option<u32> {
    let numbered: Vec<(&str, u32)> = output
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            Some((key.trim(), value.split_whitespace().next()?.parse().ok()?))
        })
        .collect();
    let (_, code) = numbered
        .iter()
        .find(|(key, _)| *key == "STATE")
        .or_else(|| numbered.get(1))?;
    Some(*code)
}

/// The state from `systemctl is-active` output: `Some(true)` for `active`, `Some(false)` for any
/// other word, `None` for empty output.
pub fn parse_systemctl_active(output: &str) -> Option<bool> {
    let word = output.trim();
    (!word.is_empty()).then(|| word == "active")
}

/// The state from `launchctl print` output: `Some(true)` for `state = running`, `Some(false)` for
/// another state, `None` when there is no `state` line.
pub fn parse_launchctl_state(output: &str) -> Option<bool> {
    output.lines().find_map(|line| {
        let value = line.trim().strip_prefix("state = ")?;
        Some(value.trim() == "running")
    })
}

/// The settled state from the output of the question of [`named_service_running`]:
/// `Some(false)` only for a service that has stopped, `None` for one on its way (starting,
/// stopping, about to be restarted) and when the state is not known.
pub fn parse_settled(os: Os, output: &str) -> Option<bool> {
    match os {
        Os::Windows => match sc_code(output)? {
            4 => Some(true),
            1 => Some(false),
            _ => None,
        },
        Os::Linux => match output.trim() {
            "active" => Some(true),
            "inactive" | "failed" => Some(false),
            _ => None,
        },
        Os::MacOs => match output.contains("state = spawn") {
            true => None,
            false => parse_launchctl_state(output),
        },
    }
}

/// Whether `systemctl show -p Restart` output says `Restart=always`.
pub fn parse_restart_always(output: &str) -> bool {
    output.lines().any(|l| l.trim() == "Restart=always")
}

/// Whether the system unit `unit` has `Restart=always`; `false` when the manager does not say.
pub fn restarts_always(unit: &str) -> bool {
    output_of("systemctl", &["show", "-p", "Restart", unit])
        .is_some_and(|out| parse_restart_always(&out))
}

fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let path = programs::program_path(program).ok()?;
    let out = Command::new(path).args(args).output().ok()?;
    Some(lr_abstractions::console::console_text(&out.stdout))
}

/// Whether launchd holds the system service `name`: `None` when it cannot be asked. `launchctl
/// print` of a service that is not loaded prints no state, so only its exit code tells.
pub fn launchd_loaded(name: &str) -> Option<bool> {
    let path = programs::program_path("launchctl").ok()?;
    let out = Command::new(path)
        .args(["print", &format!("system/{name}")])
        .output()
        .ok()?;
    Some(out.status.success())
}

/// Whether the LaunchAgent `label` of the user `uid` is running: `None` when launchd does not hold it
/// or cannot be asked.
pub fn agent_running(uid: u32, label: &str) -> Option<bool> {
    parse_launchctl_state(&output_of(
        "launchctl",
        &["print", &format!("gui/{uid}/{label}")],
    )?)
}

/// Whether the broker service is running according to the service manager: `None` when that is
/// not known (not installed, the manager cannot be asked).
pub fn service_running(os: Os) -> Option<bool> {
    named_service_running(os, service_name(os))
}

/// Whether the service `name` (a Windows service, a system unit, a `system/` launchd label) is
/// running, as for [`service_running`].
pub fn named_service_running(os: Os, name: &str) -> Option<bool> {
    let output = state_output(os, name)?;
    match os {
        Os::Windows => parse_sc_state(&output),
        Os::Linux => parse_systemctl_active(&output),
        Os::MacOs => parse_launchctl_state(&output),
    }
}

/// The settled state of the service `name`, see [`parse_settled`].
pub fn named_service_settled(os: Os, name: &str) -> Option<bool> {
    parse_settled(os, &state_output(os, name)?)
}

fn state_output(os: Os, name: &str) -> Option<String> {
    match os {
        Os::Windows => output_of("sc.exe", &["query", name]),
        Os::Linux => output_of("systemctl", &["is-active", name]),
        Os::MacOs => output_of("launchctl", &["print", &format!("system/{name}")]),
    }
}

/// The command that shows the state of the broker service, for an elevated shell.
pub fn status_command(os: Os) -> String {
    named_status_command(os, service_name(os))
}

/// The command that shows the state of the service `name`, for an elevated shell.
pub fn named_status_command(os: Os, name: &str) -> String {
    match os {
        Os::Windows => format!("Get-Service {name}"),
        Os::Linux => format!("sudo systemctl status {name}"),
        Os::MacOs => format!("sudo launchctl print system/{name}"),
    }
}

/// The command that stops the service `name`, for an elevated shell.
pub fn named_stop_command(os: Os, name: &str) -> String {
    match os {
        Os::Windows => format!("Stop-Service {name}"),
        Os::Linux => format!("sudo systemctl stop {name}"),
        Os::MacOs => format!("sudo launchctl kill TERM system/{name}"),
    }
}

/// The command that restarts the broker service, for an elevated shell.
pub fn restart_command(os: Os) -> String {
    named_restart_command(os, service_name(os))
}

/// The command that restarts the service `name`, for an elevated shell.
pub fn named_restart_command(os: Os, name: &str) -> String {
    match os {
        Os::Windows => format!("Restart-Service {name}"),
        Os::Linux => format!("sudo systemctl restart {name}"),
        Os::MacOs => format!("sudo launchctl kickstart -k system/{name}"),
    }
}

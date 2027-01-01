//! `upgrade [--dir] [--yes] [--dry-run]` (spec 10.5): run by the NEW binary, it replaces the
//! installed one. It tells the installed and the new version, stops the roles of this
//! installation that run (runners drain, then the hub and a broker started by hand), copies
//! itself over the installed binary, updates the broker OS service (it keeps its own copy of the
//! binary) when the user agreed to it, and starts the same roles again.

use super::args::{RoleArg, UpgradeArgs};
use super::confirm::{proceed, Console, Stdio, Strength};
use super::down_cmd::{down_for, down_mode, wait_for_runners, IpcRoles, Roles, Waited};
use super::down_cmd::{RESTART_SERVICES, UPDATE_SERVICE};
use super::rights::Need;
use super::rights_helper::{CopiesStep, Helper, Phase, Steps};
use super::setup::{binary_name, installation_dir, upgrade_plan};
use super::slow::{step, Ticker};
use super::up_cmd::{
    proot_warning, running_roles, starter, up_with, up_with_services, RunningRoles, Spawn,
};
use super::upgrade_copies::{need, Binaries, Finished, Found, Keeper, Machine, OsMachine};
use super::upgrade_hooks::Registrations;
use super::upgrade_jobs::{
    activity, after_wait_line, choose, spinner_line, Activity, Mode, RunningJob, WaitProgress,
};
use super::upgrade_pool::{
    asked, is_own, plan_lines, pool, reconnected, report_lines, same_runner, told_secret_lines,
    unset_secret_lines, Kind, LinkAnswer, PoolRunner, Reconnected,
};
use super::upgrade_settings::{
    config_refusals, not_rewritten, rewrite, service_refusals, BrokerSettings, CheckedRoles,
    Settings,
};
use crate::config_edit::{needs_rights, Change};
use crate::init::NodeRole;
use crate::os_service::{apply_all, runner_service, Action, DryRun, OsSystem, System};
use crate::paths::Layout;
use crate::render::{Card, Level, Out, Report};
use crate::unmanaged_hooks::HookFlags;
use crate::upgrade_lock::{write, UpgradeLock};
use futures_util::FutureExt;
use lr_proto::DrainReason;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const STARTED_WITHIN: Duration = Duration::from_secs(15);
const BUSY_FOR: Duration = Duration::from_secs(20);
const JOBS_REFRESH: Duration = Duration::from_secs(5);

/// How long `upgrade` waits for the runners it restarted to reconnect to their broker before it
/// reports; longer than a heartbeat.
pub const RECONNECT_WITHIN: Duration = Duration::from_secs(60);
const RECONNECT_POLL: Duration = Duration::from_millis(200);
const LAST_READ_WITHIN: Duration = Duration::from_secs(5);

/// Printed with the plan: the old file is renamed, not overwritten.
pub const KEEP_OLD_NOTE: &str =
    "clients of other sessions that hold the old file keep running on the old version";

/// `--wait-timeout`: a whole number of seconds, minutes or hours (`90s`, `15m`, `2h`), not zero.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("`{text}` is not a duration: use `90s`, `15m` or `2h`");
    let (digits, unit) = [("s", 1u64), ("m", 60), ("h", 3600)]
        .into_iter()
        .find_map(|(suffix, unit)| text.strip_suffix(suffix).map(|d| (d, unit)))
        .ok_or_else(bad)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let n: u64 = digits.parse().map_err(|_| bad())?;
    match n.checked_mul(unit) {
        Some(0) => Err(format!("`{text}` is zero: give a duration above zero")),
        Some(secs) => Ok(Duration::from_secs(secs)),
        None => Err(bad()),
    }
}

/// What a version line says: `localrunner 0.1.1 (protocol 1.0)` or `0.1.1 (protocol 1.0)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The numbers of `X.Y.Z`.
    pub number: (u64, u64, u64),
    /// The version text as printed, with a suffix such as `-rc1`.
    pub text: String,
    /// The major protocol version, when printed.
    pub protocol_major: Option<u32>,
}

/// Reads a version line; `None` when it holds no `X.Y.Z`.
pub fn parse_version(line: &str) -> Option<Version> {
    let word = line
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let core = word.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let number = (parts.next()??, parts.next()??, parts.next()??);
    let protocol_major = line
        .split_once("protocol ")
        .and_then(|(_, rest)| rest.split(['.', ')']).next())
        .and_then(|m| m.trim().parse().ok());
    Some(Version {
        number,
        text: word.to_string(),
        protocol_major,
    })
}

/// What the new binary means for the installed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The same build: nothing to do.
    UpToDate,
    /// The new binary is older: database schemas may not go back.
    Downgrade,
    /// Replace; `protocol_changed` when the major protocol versions differ.
    Upgrade {
        /// Other nodes must be upgraded in the same window.
        protocol_changed: bool,
    },
}

/// Compares the installed version with the new one; an installed binary that printed no
/// version is replaced.
pub fn verdict(installed: Option<&Version>, new: &Version) -> Verdict {
    let Some(old) = installed else {
        return Verdict::Upgrade {
            protocol_changed: false,
        };
    };
    if old.text == new.text && old.protocol_major == new.protocol_major {
        return Verdict::UpToDate;
    }
    if new.number < old.number {
        return Verdict::Downgrade;
    }
    Verdict::Upgrade {
        protocol_changed: old.protocol_major != new.protocol_major,
    }
}

/// The roles of `running` that `upgrade` stops, as `down` names them; a broker OS service
/// stays.
pub fn stop_names(running: &RunningRoles, service: bool) -> Vec<String> {
    let mut out: Vec<String> = running.runners.iter().cloned().collect();
    if running.hub {
        out.push("hub".into());
    }
    if running.broker && !service {
        out.push("broker".into());
    }
    out
}

/// The roles started again after the replacement, in `up`'s order.
pub fn restart_roles(running: &RunningRoles, service: bool) -> Vec<RoleArg> {
    let mut out = Vec::new();
    if running.broker && !service {
        out.push(RoleArg::Broker);
    }
    if running.hub {
        out.push(RoleArg::Hub);
    }
    if !running.runners.is_empty() {
        out.push(RoleArg::Runner);
    }
    out
}

/// The roles started again as the plan prints them: the runners by name.
pub fn restart_summary(running: &RunningRoles, service: bool) -> String {
    restart_roles(running, service)
        .iter()
        .map(|r| match r {
            RoleArg::Runner => {
                let names: Vec<&str> = running.runners.iter().map(String::as_str).collect();
                format!("runner ({})", names.join(", "))
            }
            other => format!("{other:?}").to_lowercase(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Applies the copies one by one; a stopped role may hold its binary for a few seconds more, so
/// a failing copy is retried for [`BUSY_FOR`] before it is reported. A copy that succeeded is
/// not applied again: it would replace the saved old file with the new binary.
pub async fn replace_binary(system: &dyn System, copies: &[Action]) -> Result<(), String> {
    let start = tokio::time::Instant::now();
    for copy in copies {
        loop {
            match apply_all(system, std::slice::from_ref(copy)) {
                Err(e) if start.elapsed() >= BUSY_FOR => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
                Ok(()) => break,
            }
        }
    }
    Ok(())
}

/// The version `path --version` prints; `None` when it does not run or prints none.
pub(crate) fn installed_version(path: &Path) -> Option<Version> {
    let out = std::process::Command::new(path)
        .arg("--version")
        .output()
        .ok()?;
    parse_version(&String::from_utf8_lossy(&out.stdout))
}

/// A starter of roles for `upgrade`: a role that has a systemd user unit (`autostart on`) is
/// started through `systemctl --user start`, and one that has a launchd agent on macOS through
/// `launchctl start`, so it gets the environment of its unit or agent and the service manager
/// keeps owning it; any other role is started as a detached process. A unit or agent an older
/// version wrote gets the current open-file limit first.
pub fn unit_starter(exe: PathBuf) -> impl Fn(&[String]) -> std::io::Result<u32> + Sync {
    let plain = starter(exe);
    let owner = std::process::id();
    move |argv: &[String]| {
        if cfg!(target_os = "linux") {
            let probe = crate::os_service::launch::SystemProbe;
            if let crate::os_service::launch::LaunchMode::SystemUnit(unit) =
                crate::os_service::launch::launch_mode(crate::os_service::Os::Linux, argv, &probe)
            {
                return crate::os_service::launch::restart_system_unit(&unit, &probe);
            }
            let unit = crate::os_service::autostart::unit_for_argv(argv);
            let file = unit.as_ref().and_then(|u| {
                crate::os_service::home_dir()
                    .ok()
                    .map(|h| h.join(".config/systemd/user").join(u))
            });
            if let (Some(unit), Some(file)) = (unit, file) {
                if file.is_file() {
                    raise_limit(crate::os_service::Os::Linux, &file, None);
                    let status = with_owner_env("linux", owner, || {
                        std::process::Command::new("systemctl")
                            .args(["--user", "start", &unit])
                            .status()
                    })?;
                    return if status.success() {
                        use crate::os_service::launch::{LaunchMode, ServiceProbe};
                        Ok(probe
                            .main_pid(&LaunchMode::UserUnit(unit.clone()))
                            .unwrap_or(0))
                    } else {
                        Err(std::io::Error::other(format!(
                            "systemctl --user start {unit} failed"
                        )))
                    };
                }
            }
        }
        if cfg!(target_os = "macos") {
            let agent = crate::os_service::home_dir()
                .ok()
                .and_then(|h| crate::os_service::autostart::agent_for_argv(argv, &h));
            if let Some((label, plist)) = agent.filter(|(_, p)| p.is_file()) {
                let status = with_owner_env("macos", owner, || {
                    let uid = crate::os_service::current_uid();
                    let running = crate::os_service::state::agent_running(uid, &label);
                    raise_limit(crate::os_service::Os::MacOs, &plist, running);
                    std::process::Command::new("launchctl")
                        .args(["start", &label])
                        .status()
                })?;
                return if status.success() {
                    Ok(0)
                } else {
                    Err(std::io::Error::other(format!(
                        "launchctl start {label} failed"
                    )))
                };
            }
        }
        plain(argv)
    }
}

fn raise_limit(os: crate::os_service::Os, definition: &Path, running: Option<bool>) {
    let uid = crate::os_service::current_uid();
    if let Err(e) =
        crate::os_service::autostart::raise_before_start(&OsSystem, os, definition, uid, running)
    {
        eprintln!(
            "warning: {}: the limit of open files is not raised: {e}",
            definition.display()
        );
    }
}

/// One program and its arguments.
pub type Command = (String, Vec<String>);

/// The commands that set (and, where it is safe, clear) `LOCALRUNNER_UPGRADE_LOCK_PID`, the pid
/// of the upgrade that owns the lock, in the environment of the service manager of `os`
/// (`linux`: the systemd user manager, `macos`: launchd). A unit or an agent does not inherit
/// the environment of the process that starts it, and a role without this variable takes the
/// lock of its own upgrade for a foreign one, starts in drain and leaves. systemd reads the
/// environment when it spawns the unit, which is done when `systemctl start` returns, so the
/// variable is cleared right after; `launchctl start` returns before the spawn, so the agent
/// keeps the variable, a pid that matters only for the lock of that one upgrade. `None` for
/// another OS.
pub fn owner_env_commands(os: &str, pid: u32) -> Option<(Command, Option<Command>)> {
    let key = crate::upgrade_lock::OWNER_ENV;
    let words = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match os {
        "linux" => Some((
            (
                "systemctl".into(),
                words(&["--user", "set-environment", &format!("{key}={pid}")]),
            ),
            Some((
                "systemctl".into(),
                words(&["--user", "unset-environment", key]),
            )),
        )),
        "macos" => Some((
            (
                "launchctl".into(),
                words(&["setenv", key, &pid.to_string()]),
            ),
            None,
        )),
        _ => None,
    }
}

/// Runs `start` with the owner variable set in the service manager (see
/// [`owner_env_commands`]) and clears it afterwards, also when `start` fails.
fn with_owner_env<T>(
    os: &str,
    pid: u32,
    start: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let Some((set, unset)) = owner_env_commands(os, pid) else {
        return start();
    };
    let run = |(program, args): &Command| {
        let _ = std::process::Command::new(program).args(args).status();
    };
    run(&set);
    let result = start();
    if let Some(unset) = unset {
        run(&unset);
    }
    result
}

/// Whether this process only fetches the release and hands over to the downloaded binary (it
/// is the installed one). The downloaded binary does the replacing and asks for the service
/// update itself, so the installed one says nothing of the service.
pub fn is_relay(layout: &Layout, args: &UpgradeArgs) -> bool {
    let Ok(dir) = installation_dir(layout, args.dir.clone()) else {
        return false;
    };
    std::env::current_exe()
        .is_ok_and(|exe| super::upgrade_fetch::is_installed(&exe, &dir.join(binary_name())))
}

/// The plan's lines about a broker that runs as an OS service: the step between the replacement
/// and the start of the roles. `yes` (nobody is asked) and `no_elevate` (the step is left to the
/// user) change them.
pub fn broker_service_plan(yes: bool, no_elevate: bool) -> Vec<String> {
    if no_elevate {
        return vec![
            "broker service: not updated; run `localrunner broker update-service` yourself".into(),
        ];
    }
    let mut out = vec![
        "broker service: updated while the roles are stopped".to_string(),
        "  needs administrator rights (UAC or sudo), asked for before anything is stopped".into(),
    ];
    if !yes {
        out.push("  you are asked before it".into());
    }
    out.push("  jobs on other machines go on".into());
    out
}

/// The line in place of everything about a broker service that is another installation's.
pub const FOREIGN_BROKER_SERVICE: &str =
    "a broker service of another installation exists; update it there";

/// Whether `upgrade` ends with a look at the version of the broker service: only the process
/// that replaced the binaries, after a real run, on a machine whose broker is a service.
pub fn offers_service_update(relay: bool, dry_run: bool, broker_is_service: bool) -> bool {
    !relay && !dry_run && broker_is_service
}

/// Whether the look at the version of the broker service follows an `upgrade` that ended as
/// `result`: after a finished run, also one that ended with a warning (a role that did not come
/// back is no reason to be silent about an old service), not after a refusal.
pub fn offers_service_update_after(result: &Result<i32, String>) -> bool {
    result.is_ok()
}

/// The last line of `upgrade` while the broker service (`old`, the version its own copy of
/// the binary prints) is not the version being installed (`new`); `command` updates it.
pub fn service_warning(old: Option<&str>, new: &str, command: &str) -> Option<String> {
    (old != Some(new)).then(|| {
        format!(
            "warn  broker service: {}, the binary is {new}; update it: localrunner broker update-service (administrator rights; as an administrator: {command})",
            old.unwrap_or("version unknown")
        )
    })
}

/// The exit code of `upgrade` after the broker service step: the code of the upgrade itself
/// when it failed, then 2 whenever the service is still on the old version (the node is not
/// fully updated, whatever the step that was to update it returned), then the code of the
/// service update when that failed.
pub fn exit_with_service(upgraded: i32, updated: i32, service_old: bool) -> i32 {
    if upgraded != 0 {
        return upgraded;
    }
    if service_old {
        return 2;
    }
    updated
}

/// Whether `upgrade` refuses the shell it runs in.
pub fn refuses_elevated(elevated: bool, allow_elevated: bool, dry_run: bool) -> bool {
    elevated && !allow_elevated && !dry_run
}

/// `upgrade` as the command line runs it: refused as root or administrator unless
/// `allow_elevated`.
pub async fn upgrade(
    layout: &Layout,
    args: UpgradeArgs,
    no_elevate: bool,
    elevated_child: bool,
) -> Result<Ended, String> {
    let mut args = args;
    args.no_elevate = no_elevate;
    let UpgradeArgs {
        dir,
        yes,
        cancel,
        allow_elevated,
        dry_run,
        wait_timeout,
        ..
    } = args.clone();
    let elevated = crate::host::is_elevated();
    if refuses_elevated(elevated, allow_elevated, dry_run) {
        return Err("upgrade refuses to run as root or administrator; add --allow-elevated".into());
    }
    let dir = installation_dir(layout, dir)?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let installed = dir.join(binary_name());
    if !installed.is_file() {
        return Err(format!(
            "no installation in {}: use `install` for the first installation, or name its directory with --dir",
            dir.display()
        ));
    }
    if super::upgrade_fetch::is_installed(&exe, &installed) {
        return super::upgrade_fetch::fetch_and_relaunch(
            layout,
            &args,
            &crate::release::UreqFetch,
            &crate::release::trusted_keys(),
            &super::upgrade_fetch::spawn_inherited,
        )
        .map(Ended::unchanged);
    }
    if args.version.is_some() || args.offline.is_some() {
        return Err(
            "--version and --offline are for the installed binary: this binary replaces the installed one as it is"
                .into(),
        );
    }
    let looking = step("reading the installed version");
    let old = installed_version(&installed);
    drop(looking);
    let looking = step("looking which roles run");
    let mut running = running_roles(layout).await;
    drop(looking);
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let roles = IpcRoles {
        layout,
        principal,
        no_elevate,
        elevated_child,
        services: true,
        command: "upgrade",
    };
    let looking = step("asking the runners that run as OS services");
    let unasked = ask_services(layout, &mut running, &roles).await;
    drop(looking);
    let looking = step("reading the running jobs");
    let jobs = activity(layout).await;
    drop(looking);
    let looking = step("reading the runners of the pool");
    let others = pool(layout).await;
    drop(looking);
    let start = unit_starter(installed.clone());
    let system: &dyn System = if dry_run { &DryRun } else { &OsSystem };
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    let job = Job {
        layout,
        dir: &dir,
        exe: &exe,
        old: old.as_ref(),
        new: &parse_version(&format!(
            "{} (protocol {})",
            env!("CARGO_PKG_VERSION"),
            protocol()
        ))
        .ok_or("this binary has no version")?,
        running: &running,
        unasked: &unasked,
        activity: &jobs,
        pool: &others,
        yes,
        cancel,
        dry_run,
        elevated: elevated && !allow_elevated,
        wait_timeout,
        no_elevate,
    };
    job.run(&roles, system, &start, &mut console, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

const NO_STATE: &str = "the service manager does not say whether it runs";

/// Asks the runners of `layout` that run as OS services. Each that answers with its status is in
/// `running` afterwards, since `upgrade` stops and starts it like any other; the others are not,
/// and are returned with the reason why they could not be asked, also one whose state the service
/// manager does not tell, as its stop could not be seen, and one of which it cannot be told whether
/// it is a service at all. A stopped service is not asked.
pub async fn ask_services(
    layout: &Layout,
    running: &mut RunningRoles,
    roles: &dyn Roles,
) -> BTreeMap<String, String> {
    let mut unasked = BTreeMap::new();
    for name in layout.runner_names() {
        match roles.runner_service(&name).await {
            None | Some(Some(false)) => continue,
            Some(None) => {
                running.runners.remove(&name);
                let why = match roles.runner_service_doubt(&name).await {
                    Some(why) => {
                        format!("it cannot be determined whether it is an OS service ({why})")
                    }
                    None => NO_STATE.into(),
                };
                unasked.insert(name, why);
                continue;
            }
            Some(Some(true)) => {}
        }
        match roles.runner_channel(&name).await {
            Ok(()) => {
                running.runners.insert(name);
            }
            Err(why) => {
                running.runners.remove(&name);
                unasked.insert(name, why);
            }
        }
    }
    unasked
}

fn without<'a>(running: &RunningRoles, kept: impl Iterator<Item = &'a String>) -> RunningRoles {
    let mut out = running.clone();
    for name in kept {
        out.runners.remove(name);
    }
    out
}

/// Whether a runner that was told to stop is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Present {
    Answers,
    /// Its channel is lost, but its OS service has not stopped, so its job may still run.
    Silent,
    Replaced,
    Unknown,
    Gone,
}

#[derive(Default)]
struct Processes(Mutex<BTreeMap<String, u32>>);

impl Processes {
    async fn before(roles: &dyn Roles, services: &[String]) -> Processes {
        let processes = Processes::default();
        for name in services {
            processes.changed(roles, name).await;
        }
        processes
    }

    async fn changed(&self, roles: &dyn Roles, name: &str) -> bool {
        let Some(now) = roles.runner_service_pid(name).await else {
            return false;
        };
        let mut seen = self.0.lock().unwrap();
        *seen.entry(name.to_string()).or_insert(now) != now
    }
}

async fn holds_a_job(roles: &dyn Roles, name: &str) -> Option<bool> {
    let names = [name.to_string()];
    if !roles.idle_runners(&names).await.is_empty() {
        return Some(false);
    }
    let local = names.into();
    let jobs = roles.running_job_list().await?;
    (!super::upgrade_jobs::own(jobs, &local).is_empty()).then_some(true)
}

fn restart_by_hand(installed: &Path, name: &str) -> String {
    format!("sudo {} runner restart-service {name}", installed.display())
}

async fn late_jobs_end(roles: &dyn Roles, services: Services<'_>, installed: &Path) {
    let mut said = BTreeSet::new();
    loop {
        let mut held = false;
        for name in services.names {
            if !services.processes.changed(roles, name).await
                || holds_a_job(roles, name).await == Some(false)
            {
                continue;
            }
            held = true;
            if said.insert(name) {
                roles.say(&format!(
                    "runner {name}: its new process may hold a job: waiting before the restart of its service; Ctrl+C leaves it running, then run: {}",
                    restart_by_hand(installed, name)
                ));
            }
        }
        if !held {
            return;
        }
        tokio::time::sleep(RECONNECT_POLL).await;
    }
}

/// Looks for runner `name`. One of the OS `services` is gone only when the service manager says
/// that it has stopped or runs another process than before the drain: a lost control channel
/// alone does not tell that its job has ended.
async fn still_there(
    roles: &dyn Roles,
    name: &String,
    services: &[String],
    processes: &Processes,
) -> Present {
    if services.contains(name) && processes.changed(roles, name).await {
        match holds_a_job(roles, name).await {
            Some(false) => return Present::Replaced,
            Some(true) => {}
            None => return Present::Unknown,
        }
    }
    if roles.runner_answers(name).await {
        return Present::Answers;
    }
    match services.contains(name) && roles.runner_service(name).await != Some(Some(false)) {
        true => Present::Silent,
        false => Present::Gone,
    }
}

fn protocol() -> String {
    let p = lr_proto::PROTOCOL_VERSION;
    format!("{}.{}", p.major, p.minor)
}

/// How `upgrade` ended, before the steps that follow the replacement.
pub struct Ended {
    /// The exit code.
    pub code: i32,
    /// Whether the installed binary is the new one (replaced, or it already was), so what
    /// follows it (the plugins, the compose files) applies.
    pub current: bool,
    /// The summary, not yet printed.
    pub report: Report,
}

impl Ended {
    /// An end that left the installed binary as it was, with nothing to report.
    pub fn unchanged(code: i32) -> Ended {
        Ended {
            code,
            current: false,
            report: Report::new(),
        }
    }

    fn current(code: i32, report: Report) -> Ended {
        Ended {
            code,
            current: true,
            report,
        }
    }
}

/// One `upgrade`: what is installed, what runs, and where the new binary comes from.
pub struct Job<'a> {
    /// The installation whose roles are restarted.
    pub layout: &'a Layout,
    /// The directory of the installed binary.
    pub dir: &'a Path,
    /// The new binary (this process).
    pub exe: &'a Path,
    /// The installed version, when it printed one.
    pub old: Option<&'a Version>,
    /// The version of the new binary.
    pub new: &'a Version,
    /// The roles that run now, runners that run as OS services included.
    pub running: &'a RunningRoles,
    /// The runners whose OS service runs and cannot be asked for its job, with the reason:
    /// they are named and left alone.
    pub unasked: &'a BTreeMap<String, String>,
    /// The jobs that run and wait now.
    pub activity: &'a Activity,
    /// The runners of other installations in the pool.
    pub pool: &'a [PoolRunner],
    /// Confirm without asking.
    pub yes: bool,
    /// With running jobs: cancel them instead of waiting.
    pub cancel: bool,
    /// Print the plan and change nothing.
    pub dry_run: bool,
    /// A root or administrator shell without `--allow-elevated`: only a dry run gets this far.
    pub elevated: bool,
    /// With running jobs: stop waiting after this long; nothing is replaced then.
    pub wait_timeout: Option<Duration>,
    /// `--no-elevate`: a step that needs administrator rights is left to the user.
    pub no_elevate: bool,
}

impl Job<'_> {
    fn say_elevation(&self, roles: &dyn Roles) {
        if self.elevated {
            roles.say("the real run needs --allow-elevated");
        }
    }

    /// Stops the roles, replaces the binary through `system` and starts the roles again
    /// through `start`; the exit code is 1 when a role did not come back. The summary is
    /// returned, not printed.
    pub async fn run(
        &self,
        roles: &dyn Roles,
        system: &dyn System,
        start: Spawn<'_>,
        console: &mut Console<'_>,
        interrupt: impl Future<Output = ()>,
    ) -> Result<Ended, String> {
        if let Some(file) = roles.env("LOCALRUNNER_DIR_FILE") {
            if let Err(e) = std::fs::write(&file, self.dir.display().to_string()) {
                roles.say_err(&format!(
                    "{file}: the directory of the upgrade was not written: {e}"
                ));
            }
        }
        let installed = self.dir.join(binary_name());
        let old_text = self.old.map_or("unknown", |v| v.text.as_str());
        let mut versions = Card::new();
        versions.row("installed", old_text);
        versions.row("new", self.new.text.clone());
        for line in versions.lines(&Out::detect()) {
            println!("{line}");
        }
        let protocol_changed = match verdict(self.old, self.new) {
            Verdict::UpToDate => {
                println!("already up to date");
                let outdated = self.outdated_broker(roles, &installed);
                match &outdated {
                    Some(line) => roles.say(line),
                    None if self.foreign_broker_service(roles) => roles.say(FOREIGN_BROKER_SERVICE),
                    None => {}
                }
                let found = self.other_copies(roles, &installed).await;
                if self.dry_run {
                    self.say_elevation(roles);
                    return Ok(Ended::current(0, Report::new()));
                }
                let update_due = self.service_update_due(roles);
                if update_due {
                    self.say_refused_runners(roles).await;
                }
                let why = found.why_rights(&self.new.text);
                let low = self.runner_services_below_limit(roles);
                let mut awake = Vec::new();
                for name in &low {
                    if self.running.runners.contains(name)
                        || roles.runner_service(name).await != Some(Some(false))
                    {
                        awake.push(name.clone());
                    }
                }
                let busy = self.activity.blocking(&self.running.runners).busy();
                let restart = !awake.is_empty() && !busy;
                let steps = elevated_steps(update_due, restart, why.as_deref());
                let rights = self.rights_agreed(roles, &steps, console);
                let mut not_updated = None;
                if update_due && rights {
                    let settings = service_refusals(roles, &self.new.text);
                    if tell_refusals(roles, &settings) {
                        return Err("the broker service would not start on the new version; fix its configuration first: nothing stopped".into());
                    }
                    not_updated = update_service(roles, &installed, None).await;
                }
                let done = self
                    .finish_copies(
                        roles,
                        &installed,
                        &found,
                        found.registrations.clone(),
                        rights && why.is_some(),
                        None,
                    )
                    .await;
                let idle = match restart && rights {
                    true => roles.idle_runners(&awake).await,
                    false => Vec::new(),
                };
                let started = match idle.is_empty() {
                    true => Vec::new(),
                    false => roles.start_runner_services(&idle, &installed).await,
                };
                let mut summary = Report::new();
                let partly = done.partly(found.service);
                if partly {
                    summary.line(Level::Warn, PARTLY.to_string());
                }
                for name in low.iter().filter(|n| !started.contains(n)) {
                    summary.line(
                        Level::Warn,
                        format!(
                            "runner {name}: its OS service limits open files below {}; when its jobs have ended run: sudo {} runner restart-service {name}",
                            crate::os_service::plans::OPEN_FILES,
                            installed.display()
                        ),
                    );
                }
                for (level, line) in done.lines {
                    summary.line(level, line);
                }
                for (level, line) in roles.freeze_helper(&installed, &done.all) {
                    summary.line(level, line);
                }
                for (level, line) in roles.raise_autostart_entries() {
                    summary.line(level, line);
                }
                if matches!(done.registrations, Registrations::Unknown(_)) {
                    for (level, line) in self.refresh_hooks(&installed, &done.registrations) {
                        summary.line(level, line);
                    }
                }
                if let Some(why) = &not_updated {
                    summary.line(Level::Fail, service_failure_line(why));
                }
                if let Some(line) = outdated {
                    summary.line(Level::Warn, line);
                }
                let code = if partly || not_updated.is_some() {
                    2
                } else {
                    0
                };
                return Ok(Ended::current(code, summary));
            }
            Verdict::Downgrade => {
                return Err("the new binary is older than the installed one: database schemas do not go back; nothing changed".into());
            }
            Verdict::Upgrade { protocol_changed } => protocol_changed,
        };
        if protocol_changed {
            println!("warning: the major protocol version changes");
            println!(
                "  upgrade the brokers, hubs and runners of other machines in the same window"
            );
            if self.service_update_due(roles) {
                println!(
                    "  the broker service speaks the old protocol until `localrunner broker update-service` runs"
                );
            }
        }
        let looking = roles.step(Ticker::new("reading the services of this machine"));
        let service = roles.broker_is_service();
        let dashboard_was_running = self.running.hub && roles.dashboard_running().await;
        let (mut services, mut asleep) = (BTreeSet::new(), Vec::new());
        let mut unsure = BTreeSet::new();
        let mut names: BTreeSet<String> = self.layout.runner_names().into_iter().collect();
        names.extend(self.running.runners.iter().cloned());
        for name in names {
            match roles.runner_service(&name).await {
                None if !self.unasked.contains_key(&name) => {}
                Some(Some(false)) if !self.running.runners.contains(&name) => asleep.push(name),
                state => {
                    if state == Some(None) {
                        unsure.insert(name.clone());
                    }
                    services.insert(name);
                }
            }
        }
        let os = crate::os_service::Os::current();
        let found = self.look_for_copies(roles, &installed).await;
        let foreign = self
            .foreign_services(roles, &installed, &found, services.iter().chain(&asleep))
            .await;
        let mut kept = self.kept_services(&services, &unsure);
        kept.extend(
            foreign
                .iter()
                .filter(|(name, _)| services.contains(*name))
                .map(|(name, line)| (name.clone(), line.clone())),
        );
        let running = without(self.running, kept.keys());
        let this = Job {
            running: &running,
            ..*self
        };
        let stop = stop_names(this.running, service);
        let outdated = self.outdated_broker(roles, &installed);
        if let Some(line) = &outdated {
            roles.say(line);
        } else if self.foreign_broker_service(roles) {
            roles.say(FOREIGN_BROKER_SERVICE);
        } else if this.running.broker && service && roles.broker_service_is_old() {
            for line in broker_service_plan(self.yes, self.no_elevate) {
                roles.say(&line);
            }
        }
        for name in &services {
            roles.say(&match (foreign.get(name), kept.get(name)) {
                (Some(line), _) => line.clone(),
                (None, Some(why)) => runner_service::kept_line(os, name, why),
                (None, None) => runner_service::upgrade_line(os, name, self.no_elevate),
            });
        }
        for name in &asleep {
            roles.say(&match foreign.get(name) {
                Some(line) => line.clone(),
                None => runner_service::stays_stopped_line(os, name),
            });
        }
        drop(looking);
        self.say_copies(roles, &installed, &found);
        println!("directory: {}", self.dir.display());
        let blocking = self.activity.blocking(&this.running.runners);
        for line in blocking.lines(self.cancel, self.yes, self.wait_timeout.is_some()) {
            roles.say(&line);
        }
        for line in self.activity.elsewhere_lines(&this.running.runners) {
            println!("{line}");
        }
        for line in plan_lines(self.pool, &self.new.text) {
            println!("{line}");
        }
        let old_serves_all = self
            .old
            .is_none_or(|v| !lr_proto::serves_own_machine_only(&v.text));
        if this.running.broker && old_serves_all {
            self.say_refused_runners(roles).await;
        }
        for name in this
            .running
            .runners
            .iter()
            .filter(|n| !services.contains(*n))
        {
            if let Some(why) = super::upgrade_pool::runner_refusal(self.layout, name) {
                println!(
                    "warning: runner {name}: version {} will not start it: {why}",
                    self.new.text
                );
            }
        }
        if dashboard_was_running {
            println!("dashboard: stops with the hub and starts again with a new link (the old link stops working)");
        }
        let settings = self.check_settings(roles);
        if tell_refusals(roles, &settings) {
            return Err(WOULD_NOT_START.into());
        }
        if let Some(change) = &settings.rewrite {
            roles.say(&format!(
                "hub policy: {} has keys version {} removed",
                change.path.display(),
                self.new.text
            ));
            roles.say(
                "  while the hub is stopped this command puts the stages that do the same there",
            );
            roles.say("  a backup stays beside the file; the change:");
            roles.say(change.diff().trim_end());
        }
        match stop.is_empty() {
            true if !kept.is_empty() => println!("no role of this installation is stopped"),
            true => println!("no role of this installation runs"),
            false => println!(
                "stops: {}; starts again: {}",
                stop.join(", "),
                restart_summary(this.running, service)
            ),
        }
        let copies = upgrade_plan(self.exe.to_path_buf(), self.dir.to_path_buf());
        sources_exist(roles, &copies)?;
        println!("{KEEP_OLD_NOTE}");
        if self.dry_run {
            for a in &copies {
                println!("{a}");
            }
            self.say_elevation(roles);
            return Ok(Ended::current(0, Report::new()));
        }
        let question = format!("upgrade {old_text} to {}?", self.new.text);
        let Some(mode) = choose(
            &blocking,
            &this.running.runners,
            self.yes,
            self.cancel,
            &question,
            console,
        )?
        else {
            return Ok(Ended::unchanged(1));
        };
        if let Some(change) = &settings.rewrite {
            if !self.rewrite_agreed(change, console)? {
                return Ok(Ended::unchanged(1));
            }
        }
        let update_due = self.service_update_due(roles);
        let why = found.why_rights(&self.new.text);
        let steps = elevated_steps(update_due, services.len() > kept.len(), why.as_deref());
        let mut rights = self.rights_agreed(roles, &steps, console);
        let _lock = write(
            self.layout,
            &UpgradeLock::of_this_process(&self.new.text, super::timefmt::now()),
        )?;
        let (mut helper, mut refused) = (None, None);
        if rights {
            let wanted = Steps {
                broker: update_due,
                runners: services
                    .iter()
                    .filter(|n| !kept.contains_key(*n))
                    .cloned()
                    .collect(),
                copies: why.is_some().then(|| CopiesStep {
                    user: OsMachine::default().me(),
                    installed: installed.clone(),
                    found: found.clone(),
                }),
            };
            match roles.start_helper(self.exe, &wanted).await {
                Ok(started) => helper = started,
                Err(why) => {
                    roles.say_err(&format!("no administrator rights: {why}"));
                    rights = false;
                    refused = Some(why);
                }
            }
        }
        if helper.is_some() {
            roles.say("administrator rights are given: the steps that need them run later without another prompt");
        }
        let update_agreed = update_due && rights;
        if !rights {
            let why = match &refused {
                Some(why) => {
                    format!("the administrator rights its start needs are not given: {why}")
                }
                None => "nobody agreed to the administrator rights its start needs".into(),
            };
            for name in &services {
                if this.running.runners.contains(name) {
                    roles.say(&runner_service::kept_line(os, name, &why));
                    kept.insert(name.clone(), why.clone());
                }
            }
        }
        let running = without(this.running, kept.keys());
        let this = Job {
            running: &running,
            ..this
        };
        let blocking = self.activity.blocking(&this.running.runners);
        if mode == Mode::Cancel {
            for line in self.activity.cancel_lines(&this.running.runners) {
                roles.say(&line);
            }
        }
        let names: Vec<String> = services
            .iter()
            .filter(|n| !kept.contains_key(*n))
            .cloned()
            .collect();
        let mut again = restart_roles(this.running, service);
        if this.running.runners.iter().all(|r| names.contains(r)) {
            again.retain(|r| *r != RoleArg::Runner);
        }
        let processes = Processes::before(roles, &names).await;
        let services = Services {
            names: &names,
            processes: &processes,
        };
        let mut interrupt = std::pin::pin!(interrupt.fuse());
        let stopped = this
            .stop_roles(
                roles,
                mode,
                &blocking,
                update_agreed,
                services,
                interrupt.as_mut(),
            )
            .await;
        if !matches!(stopped, Ok(true)) {
            leave(helper.take()).await;
            this.give_services_back(roles, services, rights, &installed)
                .await;
            stopped?;
            if this.running.runners.iter().any(|r| !names.contains(r)) {
                let _ = up_with(self.layout, Some(RoleArg::Runner), STARTED_WITHIN, start).await;
            }
            return Ok(Ended::unchanged(1));
        }
        let (replaced, rewrite) = match self.settings_after_wait(roles, &settings) {
            Ok(rewrite) => {
                let _step = roles.step(Ticker::new("replacing the binary"));
                (replace_binary(system, &copies).await, rewrite)
            }
            Err(why) => (Err(why), None),
        };
        let new_starts = replaced.is_ok()
            || installed_version(&installed).is_some_and(|v| v.text == self.new.text);
        let policy_written = match &rewrite {
            Some(change) if new_starts => write_policy(roles, change),
            _ => true,
        };
        if replaced.is_err() {
            leave(helper.take()).await;
        }
        let not_updated = match update_agreed && replaced.is_ok() {
            true => update_service(roles, &installed, helper.as_mut()).await,
            false => refused.filter(|_| update_due),
        };
        let mut code = i32::from(!policy_written);
        let mut started_any = false;
        for role in again {
            let _step = roles.step(Ticker::new(match role {
                RoleArg::Broker => "starting the broker",
                RoleArg::Hub => "starting the hub",
                _ => "starting the runners",
            }));
            let up = up_with_services(
                self.layout,
                Some(role),
                STARTED_WITHIN,
                start,
                false,
                || roles.answering_roles(self.layout),
            )
            .await;
            code = code.max(up.as_ref().map_or(1, |up| up.code));
            started_any |= up.is_ok_and(|up| up.started);
        }
        if started_any {
            if let Some(warning) = proot_warning(|name| roles.env(name)) {
                roles.say_err(&warning);
            }
        }
        let starting =
            dashboard_was_running.then(|| roles.step(Ticker::new("starting the dashboard")));
        let dashboard_line = match dashboard_was_running && !self.dry_run {
            false => None,
            true => Some(match roles.start_dashboard(&installed).await {
                Ok(_) => (
                    Level::Info,
                    "dashboard: started again; the old link stopped working, get a new one with `localrunner dashboard`"
                        .to_string(),
                ),
                Err(e) => (
                    Level::Warn,
                    format!(
                        "dashboard: not started again ({e}); start it with `localrunner dashboard`"
                    ),
                ),
            }),
        };
        drop(starting);
        let held_back = !names.is_empty()
            && rights
            && tokio::select! {
                _ = late_jobs_end(roles, services, &installed) => false,
                _ = interrupt.as_mut() => true,
            };
        let not_started = |name: &String| {
            match held_back {
            true => format!(
                "runner {name}: its OS service was not restarted, it may hold a job; when the job has ended run: {}",
                restart_by_hand(&installed, name)
            ),
            false => stopped_line(name),
        }
        };
        let started = match names.is_empty() || !rights || held_back {
            true => Vec::new(),
            false => {
                let _step = roles.step(Ticker::new("starting the runner services"));
                match &mut helper {
                    Some(helper) => match helper.run(Phase::Runners).await {
                        Ok(_) => names.clone(),
                        Err(why) => {
                            roles.say_err(&format!("runner services not started: {why}"));
                            Vec::new()
                        }
                    },
                    None => roles.start_runner_services(&names, &installed).await,
                }
            }
        };
        let left: BTreeSet<String> = names
            .iter()
            .filter(|n| !started.contains(*n))
            .cloned()
            .collect();
        if let Err(why) = replaced {
            if let Some((_, line)) = dashboard_line {
                roles.say(&line);
            }
            for name in &left {
                roles.say_err(&not_started(name));
            }
            return Err(why);
        }
        if !left.is_empty() {
            code = 1;
        }
        let waiting = (this.running.runners.iter().any(|r| !left.contains(r))
            || this.running.hub && self.pool.iter().any(|r| r.online))
        .then(|| roles.step(Ticker::new("waiting for the runners to reconnect")));
        let local_back = AtomicBool::new(false);
        let ((restarted, listed), (others, unread)) = tokio::join!(
            async {
                let seen = this.reconnects(roles, &left).await;
                local_back.store(true, Ordering::Relaxed);
                seen
            },
            this.pool_again(roles, &local_back)
        );
        drop(waiting);
        let checking = roles.step(Ticker::new("checking the job hooks"));
        let registrations = roles.unmanaged_runners(this.running.hub).await;
        let copies = self
            .finish_copies(
                roles,
                &installed,
                &found,
                registrations,
                rights && why.is_some(),
                helper.as_mut(),
            )
            .await;
        leave(helper).await;
        let mut hooks = self.refresh_hooks(&installed, &copies.registrations);
        hooks.extend(roles.freeze_helper(&installed, &copies.all));
        hooks.extend(roles.raise_autostart_entries());
        drop(checking);
        if left.is_empty() {
            roles.say(&format!("upgraded to {}", self.new.text));
        }
        let partly = copies.partly(found.service);
        if partly {
            code = if code == 0 { 2 } else { code };
        }
        if (not_updated.is_some() || !kept.is_empty()) && code == 0 {
            code = 2;
        }
        let mut summary = Report::new();
        match left.is_empty() {
            true if partly => summary.line(
                Level::Warn,
                format!(
                    "this installation is upgraded to {}; {PARTLY}",
                    self.new.text
                ),
            ),
            true if !kept.is_empty() => summary.line(
                Level::Warn,
                format!(
                    "upgraded to {}, but runner service {} keeps running the old version, see below",
                    self.new.text,
                    kept.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            ),
            true => summary.line(
                Level::Ok,
                format!(
                    "upgraded to {}; check the node: localrunner doctor",
                    self.new.text
                ),
            ),
            false => summary.line(
                Level::Fail,
                format!(
                    "upgraded to {}, but runner service {} {}",
                    self.new.text,
                    left.iter().cloned().collect::<Vec<_>>().join(", "),
                    match held_back {
                        true => "was not restarted",
                        false => "stopped",
                    }
                ),
            ),
        }
        if let Some(why) = &not_updated {
            summary.line(Level::Fail, service_failure_line(why));
        }
        if let Some(line) = outdated {
            summary.line(Level::Warn, line);
        }
        if !policy_written {
            summary.line(
                Level::Fail,
                format!(
                    "upgraded to {}, but the hub policy was not rewritten: see the lines about it above",
                    self.new.text
                ),
            );
        }
        for line in report_lines(&others, &unread, &restarted, self.new, protocol_changed) {
            summary.line(Level::Warn, line);
        }
        let secrets = match this.running.hub {
            true => unset_secret_lines(&listed, &restarted),
            false => told_secret_lines(&listed),
        };
        for line in secrets {
            summary.line(Level::Warn, line);
        }
        if let Some((level, line)) = dashboard_line {
            summary.line(level, line);
        }
        for (level, line) in copies.lines.into_iter().chain(hooks) {
            summary.line(level, line);
        }
        for name in &left {
            summary.line(Level::Warn, not_started(name));
        }
        for (name, why) in &kept {
            let line = match foreign.get(name) {
                Some(line) => line.clone(),
                None => runner_service::kept_line(os, name, why),
            };
            summary.line(Level::Warn, line);
        }
        for name in &asleep {
            match foreign.get(name) {
                Some(line) => summary.line(Level::Warn, line.clone()),
                None => summary.line(Level::Info, runner_service::stays_stopped_line(os, name)),
            }
        }
        Ok(Ended::current(code, summary))
    }

    /// The runner services of `services` that this upgrade neither stops nor starts again, with
    /// the reason: one that cannot be asked for its job, one that started after the others were
    /// asked, one of `unsure`, whose state the service manager no longer tells, and with
    /// `--no-elevate` any, since it could not be started again.
    fn kept_services(
        &self,
        services: &BTreeSet<String>,
        unsure: &BTreeSet<String>,
    ) -> BTreeMap<String, String> {
        let mut kept = BTreeMap::new();
        for name in services {
            if let Some(why) = self.unasked.get(name) {
                let known = self.activity.blocking(&[name.clone()].into()).running_jobs;
                let jobs: Vec<&str> = known.iter().map(|j| j.job.as_str()).collect();
                let jobs = match jobs.is_empty() {
                    true => String::new(),
                    false => format!("; its broker says it runs {}", jobs.join(", ")),
                };
                kept.insert(
                    name.clone(),
                    format!("it cannot be asked whether it runs a job: {why}{jobs}"),
                );
            } else if !self.running.runners.contains(name) {
                let why = "it started while the upgrade was being prepared";
                kept.insert(name.clone(), why.to_string());
            } else if unsure.contains(name) {
                kept.insert(name.clone(), NO_STATE.to_string());
            } else if self.no_elevate {
                let why = "its start needs administrator rights (--no-elevate)";
                kept.insert(name.clone(), why.to_string());
            }
        }
        kept
    }

    /// After an upgrade that was given up: starts the OS services of `names` that have left
    /// already again, and names those that still drain or did not start, with the command.
    async fn give_services_back(
        &self,
        roles: &dyn Roles,
        services: Services<'_>,
        rights: bool,
        installed: &Path,
    ) {
        let (mut gone, mut left) = (Vec::new(), Vec::new());
        let names = services.names;
        for name in names.iter().filter(|n| self.running.runners.contains(*n)) {
            match still_there(roles, name, names, services.processes).await {
                Present::Gone | Present::Replaced => gone.push(name.clone()),
                _ => left.push(name.clone()),
            }
        }
        if !gone.is_empty() && rights {
            let _step = roles.step(Ticker::new("starting the runner services"));
            let started = roles.start_runner_services(&gone, installed).await;
            gone.retain(|n| !started.contains(n));
        }
        for name in left {
            let os = crate::os_service::Os::current();
            roles.say_err(&runner_service::draining_line(os, &name));
        }
        for name in gone {
            roles.say_err(&stopped_line(&name));
        }
    }

    fn runner_services_below_limit(&self, roles: &dyn Roles) -> Vec<String> {
        let mut names: BTreeSet<String> = self.layout.runner_names().into_iter().collect();
        names.extend(self.running.runners.iter().cloned());
        names
            .into_iter()
            .filter(|n| roles.runner_service_needs_limit(n))
            .collect()
    }

    fn binaries(&self, installed: &Path, source: &Path) -> Binaries {
        Binaries {
            installed: installed.to_path_buf(),
            source: source.to_path_buf(),
            old: self.old.map(|v| v.text.clone()),
            new: self.new.text.clone(),
        }
    }

    /// Looks for the binaries of other installations the job hooks call and prints them.
    async fn other_copies(&self, roles: &dyn Roles, installed: &Path) -> Found {
        let found = self.look_for_copies(roles, installed).await;
        self.say_copies(roles, installed, &found);
        found
    }

    async fn look_for_copies(&self, roles: &dyn Roles, installed: &Path) -> Found {
        let _step = roles.step(Ticker::new("looking for other localrunner binaries"));
        let binaries = self.binaries(installed, self.exe);
        roles.other_copies(&binaries, self.running.hub).await
    }

    fn say_copies(&self, roles: &dyn Roles, installed: &Path, found: &Found) {
        for line in found.plan(&self.new.text, installed, self.no_elevate) {
            roles.say(&line);
        }
    }

    /// The runner services of `names` that start a binary this upgrade does not replace, each
    /// with the line said of it. One whose program cannot be read is not among them.
    async fn foreign_services(
        &self,
        roles: &dyn Roles,
        installed: &Path,
        found: &Found,
        names: impl Iterator<Item = &String>,
    ) -> BTreeMap<String, String> {
        let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let os = crate::os_service::Os::current();
        let broker = crate::os_service::service_binary(os);
        let mut replaced: Vec<PathBuf> =
            upgrade_plan(self.exe.to_path_buf(), self.dir.to_path_buf())
                .iter()
                .filter_map(|a| match a {
                    Action::ReplaceBinary { to, .. } => Some(real(to)),
                    _ => None,
                })
                .collect();
        replaced.push(real(installed));
        replaced.extend(
            found
                .copies
                .iter()
                .filter(|c| matches!(c.keeper, Keeper::Runner(_)))
                .map(|c| real(&c.path)),
        );
        if self.service_update_due(roles) {
            replaced.push(real(&broker));
        }
        let mut foreign = BTreeMap::new();
        for name in names {
            let Some(program) = roles.runner_service_program(name).await else {
                continue;
            };
            if replaced.contains(&real(&program)) {
                continue;
            }
            let how = match real(&program) == real(&broker) {
                true => "`localrunner broker update-service`",
                false => "whatever installed the service",
            };
            foreign.insert(
                name.clone(),
                runner_service::foreign_line(os, name, &program, how),
            );
        }
        foreign
    }

    async fn finish_copies(
        &self,
        roles: &dyn Roles,
        installed: &Path,
        found: &Found,
        registrations: Registrations,
        rights: bool,
        helper: Option<&mut Helper>,
    ) -> Finished {
        let binaries = Binaries {
            old: None,
            ..self.binaries(installed, installed)
        };
        let _step = rights.then(|| roles.step(Ticker::new("updating other localrunner binaries")));
        if let Some(helper) = helper.filter(|_| rights) {
            let binaries = &binaries;
            return helper
                .copies(registrations, |now| async move {
                    roles.finish_copies(binaries, found, now, false).await
                })
                .await;
        }
        roles
            .finish_copies(&binaries, found, registrations, rights)
            .await
    }

    fn refresh_hooks(&self, installed: &Path, found: &Registrations) -> Vec<(Level, String)> {
        super::upgrade_hooks::refresh(
            crate::os_service::Os::current(),
            installed,
            found,
            &HookFlags::of_layout(self.layout, crate::paths::default_root().as_deref()),
            self.running.hub,
        )
    }

    fn check_settings(&self, roles: &dyn Roles) -> Settings {
        let _step = roles.step(Ticker::new("checking the settings"));
        let recorded = crate::init::roles(self.layout);
        let broker = match roles.broker_is_service() {
            true if self.foreign_broker_service(roles) => BrokerSettings::None,
            true => BrokerSettings::Service,
            false if self.running.broker || recorded.contains(&NodeRole::Broker) => {
                BrokerSettings::Installation
            }
            false => BrokerSettings::None,
        };
        let mut runners: BTreeSet<String> = self.layout.runner_names().into_iter().collect();
        runners.extend(self.running.runners.iter().cloned());
        let checked = CheckedRoles {
            hub: self.running.hub || recorded.contains(&NodeRole::Hub),
            broker,
            runners,
        };
        config_refusals(self.layout, roles, &checked, &self.new.text)
    }

    fn rewrite_agreed(&self, change: &Change, console: &mut Console<'_>) -> Result<bool, String> {
        if needs_rights(&change.path) {
            return Err(format!(
                "this user cannot write beside {}, so the new hub would refuse it; change the file as shown first: nothing replaced",
                change.path.display()
            ));
        }
        let question = format!(
            "rewrite {} as shown? The new hub does not start without it",
            change.path.display()
        );
        proceed(
            "upgrade rewrites the hub policy",
            &question,
            Strength::Normal,
            self.yes,
            console,
        )
    }

    /// Checks every settings file again after the wait for the jobs, against `shown`, what the
    /// user agreed to. The rewrite of the hub policy that is still needed; `None` also when the
    /// user has moved the file to stages meanwhile.
    fn settings_after_wait(
        &self,
        roles: &dyn Roles,
        shown: &Settings,
    ) -> Result<Option<Change>, String> {
        let now = self.check_settings(roles);
        if !now.refusals.is_empty() {
            for line in &now.refusals {
                roles.say(&format!("error: {line}"));
            }
            return Err(WOULD_NOT_START.into());
        }
        if now.rewrite.is_some() && now.rewrite != shown.rewrite {
            return Err(format!(
                "{} was changed after `upgrade` showed what it writes there: nothing replaced; run `upgrade` again",
                self.layout.config_file("hub-policy.toml").display()
            ));
        }
        Ok(now.rewrite)
    }

    fn service_update_due(&self, roles: &dyn Roles) -> bool {
        self.own_broker_service(roles)
            && (roles.broker_service_is_old() || roles.broker_service_needs_repair())
    }

    /// The one question about administrator rights, covering every elevated step of this run.
    fn rights_agreed(
        &self,
        roles: &dyn Roles,
        steps: &[Need<'_>],
        console: &mut Console<'_>,
    ) -> bool {
        !steps.is_empty() && roles.agree_rights(steps, self.yes, console)
    }

    fn outdated_broker(&self, roles: &dyn Roles, installed: &Path) -> Option<String> {
        if self.own_broker_service(roles) {
            return None;
        }
        let version = roles.machine_broker_service()?;
        if version.as_deref() == Some(self.new.text.as_str()) {
            return None;
        }
        Some(format!(
            "broker service of this machine is {}, this upgrade installs {}: upgrade does not update it; update it as an administrator: {}",
            version.as_deref().unwrap_or("of an unknown version"),
            self.new.text,
            super::service_cmd::elevated_command(crate::os_service::Os::current(), installed)
        ))
    }

    fn own_broker_service(&self, roles: &dyn Roles) -> bool {
        roles.broker_is_service() && !self.foreign_broker_service(roles)
    }

    fn foreign_broker_service(&self, roles: &dyn Roles) -> bool {
        self.layout.broker_service_is_foreign(
            roles.broker_is_service(),
            roles.broker_service_definition().as_deref(),
        )
    }

    /// Waits up to [`RECONNECT_WITHIN`] for the runners started again (all but `services`, the
    /// OS services that stay stopped) to be online on the new version, asking every [`RECONNECT_POLL`]; a failed answer while the hub restarts counts as
    /// not back yet, and a question still unanswered at the deadline ends the wait with what
    /// the last answer said.
    async fn reconnects(
        &self,
        roles: &dyn Roles,
        services: &BTreeSet<String>,
    ) -> (Vec<(String, Reconnected)>, Vec<PoolRunner>) {
        let names: Vec<String> = self
            .running
            .runners
            .iter()
            .filter(|n| !services.contains(*n))
            .cloned()
            .collect();
        if names.is_empty() {
            return (Vec::new(), Vec::new());
        }
        if !self.running.hub {
            return self.ask_runners(roles, &names).await;
        }
        let until = tokio::time::Instant::now() + RECONNECT_WITHIN;
        let mut now = Vec::new();
        let mut read_once = false;
        loop {
            let answer = tokio::time::timeout_at(until, roles.pool_after_restart()).await;
            let late = answer.is_err();
            if let Ok(listed) = answer {
                read_once |= !listed.is_empty();
                now = listed;
            }
            let seen: Vec<(String, Reconnected)> = names
                .iter()
                .map(|n| (n.clone(), reconnected(&now, n, &self.new.text)))
                .collect();
            if late
                || seen.iter().all(|(_, back)| *back == Reconnected::Yes)
                || tokio::time::Instant::now() >= until
            {
                let seen = seen
                    .into_iter()
                    .map(|(n, back)| match back {
                        Reconnected::No if !read_once => (
                            n,
                            Reconnected::Unread(if late {
                                "the broker did not answer in time".into()
                            } else {
                                "the broker listed no runners".into()
                            }),
                        ),
                        Reconnected::No => {
                            match super::upgrade_pool::runner_refusal(self.layout, &n) {
                                Some(why) => (n, Reconnected::Refused(why)),
                                None => (n, Reconnected::No),
                            }
                        }
                        other => (n, other),
                    })
                    .collect();
                return (seen, now);
            }
            tokio::time::sleep(RECONNECT_POLL).await;
        }
    }

    /// Reads the other runners of the pool again from the running hub, waiting up to
    /// [`RECONNECT_WITHIN`] for those that were online before to be online again, and reading
    /// once more after `local_back` says the wait for the runners of this installation is over.
    /// A fresh row replaces the old one of the same runner. The second list holds the runners
    /// that did not come back; the first is the pool without them.
    async fn pool_again(
        &self,
        roles: &dyn Roles,
        local_back: &AtomicBool,
    ) -> (Vec<PoolRunner>, Vec<PoolRunner>) {
        let mut pool = self.pool.to_vec();
        if !self.running.hub {
            return (pool, Vec::new());
        }
        let mut own = self.layout.runner_names();
        own.extend(self.running.runners.iter().cloned());
        let other = |r: &PoolRunner| !own.iter().any(|n| is_own(r, n));
        let expected: Vec<PoolRunner> = pool
            .iter()
            .filter(|r| r.online && other(r))
            .cloned()
            .collect();
        let mut awaited = expected.clone();
        let until = tokio::time::Instant::now() + RECONNECT_WITHIN;
        loop {
            let last = local_back.load(Ordering::Relaxed);
            let by = match last {
                true => until.max(tokio::time::Instant::now() + LAST_READ_WITHIN),
                false => until,
            };
            let Ok(fresh) = tokio::time::timeout_at(by, roles.pool_after_restart()).await else {
                if last {
                    break;
                }
                tokio::time::sleep(RECONNECT_POLL).await;
                continue;
            };
            awaited.clone_from(&expected);
            awaited.retain(|r| !fresh.iter().any(|f| f.online && same_runner(r, f)));
            for row in fresh.into_iter().filter(|r| other(r)) {
                match pool.iter_mut().find(|r| same_runner(r, &row)) {
                    Some(old) => *old = row,
                    None => pool.push(row),
                }
            }
            if last && (awaited.is_empty() || tokio::time::Instant::now() >= until) {
                break;
            }
            tokio::time::sleep(RECONNECT_POLL).await;
        }
        pool.retain(|r| !awaited.iter().any(|a| same_runner(a, r)));
        (pool, awaited)
    }

    async fn ask_runners(
        &self,
        roles: &dyn Roles,
        names: &[String],
    ) -> (Vec<(String, Reconnected)>, Vec<PoolRunner>) {
        let until = tokio::time::Instant::now() + RECONNECT_WITHIN;
        let answers = futures_util::future::join_all(
            names.iter().map(|name| self.ask_runner(roles, name, until)),
        )
        .await;
        let mut seen = Vec::new();
        let mut listed = Vec::new();
        for (name, (answer, unset_secrets)) in names.iter().zip(answers) {
            listed.push(PoolRunner {
                name: name.clone(),
                machine: None,
                version: None,
                online: true,
                kind: Kind::Unknown,
                unset_secrets,
            });
            let (back, last) = asked(answer, &self.new.text);
            let refused = match last {
                true => None,
                false => super::upgrade_pool::runner_refusal(self.layout, name),
            };
            seen.push((name.clone(), refused.map_or(back, Reconnected::Refused)));
        }
        (seen, listed)
    }

    async fn ask_runner(
        &self,
        roles: &dyn Roles,
        name: &str,
        until: tokio::time::Instant,
    ) -> (LinkAnswer, Vec<(String, String)>) {
        let mut given = LinkAnswer::Silent;
        let mut secrets = Vec::new();
        loop {
            let Ok(answer) = tokio::time::timeout_at(until, roles.runner_link(name)).await else {
                return (given, secrets);
            };
            if let LinkAnswer::Link { unset_secrets, .. } = &answer {
                secrets.clone_from(unset_secrets);
            }
            let (_, last) = asked(answer.clone(), &self.new.text);
            if last || tokio::time::Instant::now() >= until {
                return (answer, secrets);
            }
            given = answer;
            tokio::time::sleep(RECONNECT_POLL).await;
        }
    }

    /// Stops the runners (draining or cancelling), waits for them, and only then the hub and a
    /// broker started by hand, so nothing but the runners is down while jobs finish. `false`
    /// when the wait ended early: the hub and the broker are untouched and nothing is replaced.
    /// `agreed` tells the user during the wait that the broker service is updated after it;
    /// `services` are the runners that run as OS services.
    async fn stop_roles(
        &self,
        roles: &dyn Roles,
        mode: Mode,
        blocking: &super::upgrade_jobs::Activity,
        agreed: bool,
        services: Services<'_>,
        interrupt: impl Future<Output = ()>,
    ) -> Result<bool, String> {
        let cancel = mode == Mode::Cancel;
        let runners: Vec<String> = self.running.runners.iter().cloned().collect();
        if !runners.is_empty() {
            let told = down_for(
                self.layout,
                runners.clone(),
                cancel,
                Some(DrainReason::Upgrade),
                roles,
                std::future::pending::<()>(),
            )
            .await?;
            if told != 0 {
                return Err("a runner could not be told to stop: nothing replaced".into());
            }
            let watching = mode == Mode::Wait && blocking.busy();
            let waiting = Mutex::new(roles.step(match watching {
                true => Ticker::new("waiting for the running jobs"),
                false => Ticker::new("waiting for the runners to stop"),
            }));
            let started = tokio::time::Instant::now();
            let (progress, first) = WaitProgress::start(blocking);
            if watching {
                for line in first {
                    roles.say(&line);
                }
                if roles.is_live() {
                    let restart = restart_summary(self.running, roles.broker_is_service());
                    roles.say(&after_wait_line(agreed, &restart));
                }
            }
            let shown = Mutex::new(Shown {
                progress,
                next: started + JOBS_REFRESH,
                jobs: blocking.running_jobs.clone(),
                frame: 0,
                jobs_over: false,
            });
            let silent = Mutex::new(BTreeSet::new());
            let unknown = Mutex::new(BTreeSet::new());
            let replaced = Mutex::new(BTreeSet::new());
            let (names, shown, silent) = (&runners, &shown, &silent);
            let unknown = &unknown;
            let (replaced, step) = (&replaced, &waiting);
            let local = &self.running.runners;
            let any_answers = move || async move {
                let mut any = false;
                let mut answering = Vec::new();
                for n in names {
                    if replaced.lock().unwrap().contains(n) {
                        continue;
                    }
                    let present = still_there(roles, n, services.names, services.processes).await;
                    if present == Present::Replaced {
                        replaced.lock().unwrap().insert(n.clone());
                        roles.say(&format!(
                            "runner {n}: its OS service started a new process after the drained one left; it takes no new job and is restarted after the binary is replaced"
                        ));
                        continue;
                    }
                    if present == Present::Unknown && unknown.lock().unwrap().insert(n.clone()) {
                        roles.say(&format!(
                            "runner {n}: its OS service started a new process, but it is not known whether that one holds a job: waiting until the jobs can be read"
                        ));
                    }
                    if present == Present::Silent && silent.lock().unwrap().insert(n.clone()) {
                        roles.say(&format!(
                            "runner {n}: its control channel does not answer, but its OS service has not stopped: waiting for it to stop"
                        ));
                    }
                    if present != Present::Gone {
                        any = true;
                        answering.push(n.clone());
                        if present != Present::Unknown {
                            let _ = roles
                                .stop_runner(n, down_mode(cancel), Some(DrainReason::Upgrade))
                                .await;
                        }
                    }
                }
                if any && watching {
                    refresh_jobs(roles, shown, started, local, &answering).await;
                    let ended = {
                        let mut shown = shown.lock().unwrap();
                        let ended = shown.jobs.is_empty() && !shown.jobs_over;
                        shown.jobs_over |= ended;
                        ended
                    };
                    if ended {
                        let next = roles.step(Ticker::new("waiting for the runners to stop"));
                        *step.lock().unwrap() = next;
                    }
                    if roles.is_live() {
                        let mut shown = shown.lock().unwrap();
                        roles.live(&spinner_line(shown.frame, &shown.jobs));
                        shown.frame += 1;
                    }
                }
                any
            };
            let waited = wait_for_runners(any_answers, cancel, self.wait_timeout, interrupt).await;
            if watching && roles.is_live() {
                roles.live_end();
            }
            drop(waiting);
            match waited {
                Waited::Gone => {
                    if watching && !self.jobs_ended(roles, blocking).await {
                        return Ok(false);
                    }
                }
                Waited::WaitTimedOut => {
                    eprintln!(
                        "waiting stopped by --wait-timeout: nothing replaced; {} keep draining and exit when their jobs finish; the hub and the broker keep running; run `upgrade` again later",
                        runners.join(", ")
                    );
                    return Ok(false);
                }
                Waited::TimedOut => {
                    eprintln!(
                        "{} did not exit within 30 s after the cancel; the hub and the broker keep running, nothing replaced",
                        runners.join(", ")
                    );
                    return Ok(false);
                }
                Waited::Interrupted => {
                    eprintln!(
                        "stopped waiting: {} keep draining and exit when their jobs finish; the hub and the broker keep running, nothing replaced; run `upgrade` again later",
                        runners.join(", ")
                    );
                    return Ok(false);
                }
            }
        }
        let rest: Vec<String> = stop_names(self.running, roles.broker_is_service())
            .into_iter()
            .filter(|n| !runners.contains(n))
            .collect();
        if !rest.is_empty()
            && down_for(
                self.layout,
                rest,
                false,
                None,
                roles,
                std::future::pending::<()>(),
            )
            .await?
                != 0
        {
            return Err("the hub or the broker did not stop: nothing replaced; start them with `localrunner up`".into());
        }
        Ok(true)
    }
}

/// An error when a file `copies` would copy is missing.
fn sources_exist(roles: &dyn Roles, copies: &[Action]) -> Result<(), String> {
    for action in copies {
        if let Action::ReplaceBinary { from, to } = action {
            if !roles.binary_source_exists(from) {
                return Err(format!(
                    "upgrade cannot replace {}: {} does not exist; nothing was stopped",
                    to.display(),
                    from.display()
                ));
            }
        }
    }
    Ok(())
}

fn stopped_line(name: &str) -> String {
    let os = crate::os_service::Os::current();
    runner_service::unreachable_line(os, name, Some(false), "upgrade")
}

/// Said when a localrunner binary of this machine is, or may be, still on another version.
pub const PARTLY: &str =
    "other localrunner binaries of this machine are outdated or could not be checked, see below";

fn elevated_steps(service: bool, runners: bool, copies: Option<&str>) -> Vec<Need<'_>> {
    let mut steps = Vec::new();
    if service {
        steps.push(UPDATE_SERVICE);
    }
    if runners {
        steps.push(RESTART_SERVICES);
    }
    steps.extend(copies.map(need));
    steps
}

const WOULD_NOT_START: &str =
    "a role would not start on the new version; fix its configuration first: nothing replaced";

fn tell_refusals(roles: &dyn Roles, settings: &Settings) -> bool {
    if let Some(line) = &settings.unchecked {
        roles.say(line);
    }
    for line in &settings.refusals {
        roles.say(&format!("error: {line}"));
    }
    !settings.refusals.is_empty()
}

/// Writes the hub policy for the new hub; `false` when that failed, with the way out printed.
fn write_policy(roles: &dyn Roles, change: &Change) -> bool {
    match rewrite(change) {
        Ok(None) => true,
        Ok(Some(backup)) => {
            roles.say(&format!(
                "hub policy: {} rewritten; the old file is kept as {}",
                change.path.display(),
                backup.display()
            ));
            true
        }
        Err(why) => {
            roles.say_err(&not_rewritten(change, &why));
            false
        }
    }
}

impl Job<'_> {
    async fn say_refused_runners(&self, roles: &dyn Roles) {
        let joined = roles.joined_runners().await;
        for line in super::upgrade_pool::refusal_lines(&joined, &self.new.text) {
            roles.say(&line);
        }
    }
}

/// Tells the helper, if there is one, to leave without a further step.
async fn leave(helper: Option<Helper>) {
    if let Some(helper) = helper {
        helper.close().await;
    }
}

/// Updates the broker service, through `helper` when there is one; why it was not updated.
async fn update_service(
    roles: &dyn Roles,
    installed: &Path,
    helper: Option<&mut Helper>,
) -> Option<String> {
    let _step = roles.step(Ticker::new("updating the broker service"));
    let failed = match helper {
        Some(helper) => helper.run(Phase::Broker).await.err(),
        None => roles.update_broker_service(installed).await.err(),
    };
    if let Some(e) = &failed {
        roles.say(&format!("warn  broker service not updated: {e}"));
    }
    failed
}

fn service_failure_line(why: &str) -> String {
    format!(
        "broker service not updated: {why}; if it does not run, start it: {}",
        super::service_cmd::start_service_by_hand(crate::os_service::Os::current())
    )
}

/// How long a job may stay listed as running after its runner has gone before `upgrade` stops
/// waiting: the runner hands its result over before it exits, the broker records it a moment
/// later.
const LISTED_AFTER_EXIT: Duration = Duration::from_secs(10);

impl Job<'_> {
    /// Prints how each job that was awaited ended and tells whether none of them is still
    /// listed as running on a runner of this installation. A job that is, with its runner
    /// gone, is not finished: the hub and the broker stay up so its state is not lost, and
    /// nothing is replaced.
    async fn jobs_ended(
        &self,
        roles: &dyn Roles,
        blocking: &super::upgrade_jobs::Activity,
    ) -> bool {
        let _step = roles.step(Ticker::new("reading how the jobs ended"));
        let local = &self.running.runners;
        let deadline = tokio::time::Instant::now() + LISTED_AFTER_EXIT;
        let (left, readable) = loop {
            let listed = roles.running_job_list().await;
            let readable = listed.is_some();
            let still: Vec<String> = listed
                .map(|jobs| super::upgrade_jobs::own(jobs, local))
                .unwrap_or_default()
                .into_iter()
                .map(|j| j.job)
                .collect();
            if (readable && still.is_empty()) || tokio::time::Instant::now() >= deadline {
                break (still, readable);
            }
            tokio::time::sleep(RECONNECT_POLL).await;
        };
        if !readable {
            let why = roles.unreadable_brokers().await;
            let why = match why.is_empty() {
                true => "the hub did not answer".to_string(),
                false => why.join("; "),
            };
            roles.say_err(&format!(
                "the list of running jobs could not be read ({why}), so it is not known whether the awaited jobs ended: the hub and the broker keep running, the runners start again, nothing replaced; run `upgrade` again"
            ));
            return false;
        }
        for line in roles.unreadable_brokers().await {
            roles.say_err(&format!(
                "warn  {line}: its jobs are not counted; the list is built from the brokers that answered"
            ));
        }
        for job in blocking
            .running_jobs
            .iter()
            .filter(|j| !left.contains(&j.job))
        {
            match roles.job_outcome(&job.job).await {
                Some(outcome) => roles.say(&format!("{}: {outcome}", job.job)),
                None => roles.say(&format!("{}: no longer running", job.job)),
            }
        }
        if left.is_empty() {
            return true;
        }
        roles.say_err(&format!(
            "{} still listed as running although the runners that ran them have stopped: the hub and the broker keep running, nothing replaced; see `localrunner status`, cancel them (`localrunner cancel <job> --as <label>`) or run `upgrade --cancel`, then run `upgrade` again",
            left.join(", ")
        ));
        false
    }
}

struct Shown {
    progress: WaitProgress,
    next: tokio::time::Instant,
    jobs: Vec<RunningJob>,
    frame: usize,
    jobs_over: bool,
}

#[derive(Clone, Copy)]
struct Services<'a> {
    names: &'a [String],
    processes: &'a Processes,
}

/// Asks for the running jobs every [`JOBS_REFRESH`] and prints the progress line when they
/// changed or a minute passed.
async fn refresh_jobs(
    roles: &dyn Roles,
    shown: &Mutex<Shown>,
    started: tokio::time::Instant,
    local: &BTreeSet<String>,
    answering: &[String],
) {
    let now = tokio::time::Instant::now();
    if now < shown.lock().unwrap().next {
        return;
    }
    let jobs = roles.running_job_list().await;
    let mut shown = shown.lock().unwrap();
    shown.next = now + JOBS_REFRESH;
    let Some(jobs) = jobs else { return };
    shown.jobs = super::upgrade_jobs::own(jobs, local);
    let Shown { progress, jobs, .. } = &mut *shown;
    if let Some(line) = progress.observe_with(jobs, now - started, answering) {
        if roles.is_live() {
            roles.live_end();
        }
        roles.say(&line);
    }
}

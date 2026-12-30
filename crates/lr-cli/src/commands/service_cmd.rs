//! `broker install-service` and `autostart on|off [role]` (spec 3.12, 10, 11.1). Everything the
//! OS does goes through a plan of [`crate::os_service::Action`]s; `--dry-run` prints it.

use super::stop_window::StopWindow;
use super::{RoleArg, Switch};
use crate::init::{self, NodeRole};
use crate::os_service::launch::{unmanaged_unit, ServiceProbe, SystemProbe};
use crate::os_service::plans::{self, AutostartInputs, Entry, ServiceInputs};
use crate::os_service::runner_service::{self, RunnerServiceInputs};
use crate::os_service::state::{named_restart_command, named_status_command};
use crate::os_service::{
    apply_all, apply_one, apply_or_undo, current_uid, home_dir, original_user, service_binary,
    service_installed, service_name, Action, DryRun, Os, OsSystem, System,
};
use crate::paths::{service_root, Layout};
use crate::runner_config::SecretFrom;
use lr_abstractions::Clock;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) fn apply(actions: &[Action], dry_run: bool) -> Result<(), String> {
    let system: &dyn System = if dry_run { &DryRun } else { &OsSystem };
    apply_all(system, actions)
}

fn needs_admin(what: &str, dry_run: bool, elevated: bool) -> Result<(), String> {
    if dry_run || elevated {
        Ok(())
    } else {
        Err(format!(
            "{what} needs administrator rights (run it elevated or with sudo)"
        ))
    }
}

/// The one command that runs `broker update-service` with administrator rights on `os`; it is
/// printed for the user and never run by this binary.
pub fn elevated_command(os: Os, exe: &Path) -> String {
    let exe = exe.display().to_string();
    match os {
        Os::Windows => {
            let exe = exe.replace('\'', "\'\'");
            format!(
                "$e = '{exe}'; $o = Join-Path $env:TEMP 'localrunner-update-service.txt'; \
                 Start-Process -Verb RunAs -Wait -FilePath cmd.exe \
                 -ArgumentList \"/d /c `\"`\"$e`\" broker update-service > `\"$o`\" 2>&1`\"\"; \
                 Get-Content $o"
            )
        }
        _ => format!("sudo {exe} broker update-service"),
    }
}

fn admin_marker(dry_run: bool, elevated: bool) {
    if dry_run {
        let rights = if elevated {
            "this shell is elevated"
        } else {
            "this shell is not elevated: a real run stops before them"
        };
        println!("# the steps below need administrator rights ({rights})");
    }
}

/// The line `autostart` prints for the part it left to an administrator.
pub fn admin_left(on: bool) -> String {
    let (verb, how) = if cfg!(windows) {
        ("autostart", "in a terminal started as administrator")
    } else {
        ("autostart", "with sudo")
    };
    format!(
        "left for an administrator: the broker service. Run `localrunner {verb} {} broker` {how}",
        if on { "on" } else { "off" }
    )
}

fn exe() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))
}

/// The plan of `broker install-service` for this machine.
pub fn install_service_plan(layout: &Layout) -> Result<Vec<Action>, String> {
    install_service_plan_with(layout, false)
}

/// The plan of `broker install-service [--no-start]` for this machine.
pub fn install_service_plan_with(layout: &Layout, no_start: bool) -> Result<Vec<Action>, String> {
    let os = Os::current();
    let inputs = ServiceInputs {
        os,
        exe: exe()?,
        binary: service_binary(os),
        root: service_root(),
        configs: layout.config.clone(),
        user: original_user()?,
        owner: Some(std::path::absolute(&layout.root).unwrap_or_else(|_| layout.root.clone())),
    };
    Ok(if no_start {
        plans::install_service_no_start(&inputs)
    } else {
        plans::install_service(&inputs)
    })
}

/// `broker install-service [--dry-run]`.
pub fn install_service(layout: &Layout, dry_run: bool) -> Result<i32, String> {
    install_service_opts(layout, dry_run, false)
}

/// `broker install-service [--dry-run] [--no-start]`.
pub fn install_service_opts(layout: &Layout, dry_run: bool, no_start: bool) -> Result<i32, String> {
    install_service_started(layout, dry_run, crate::host::is_elevated(), no_start)
}

/// `broker start-service [--dry-run]`: starts the installed broker service. Without
/// administrator rights it is refused before any change.
pub fn start_service(dry_run: bool) -> Result<i32, String> {
    start_service_with(
        dry_run,
        crate::host::is_elevated(),
        service_installed(Os::current()),
    )
}

/// `broker start-service` in a process whose rights are `elevated`, on a machine where the
/// service is `installed` or not.
pub fn start_service_with(dry_run: bool, elevated: bool, installed: bool) -> Result<i32, String> {
    needs_admin("broker start-service", dry_run, elevated)?;
    if !installed {
        return Err(
            "the broker is not installed as a service: run `broker install-service`".into(),
        );
    }
    admin_marker(dry_run, elevated);
    apply(&plans::start_service(Os::current()), dry_run)?;
    Ok(0)
}

/// `broker install-service` in a process whose rights are `elevated`: without them and without
/// `--dry-run` it is refused before any change (spec 16.5).
pub fn install_service_with(layout: &Layout, dry_run: bool, elevated: bool) -> Result<i32, String> {
    install_service_started(layout, dry_run, elevated, false)
}

/// [`install_service_with`] that, with `no_start`, leaves the service stopped.
pub fn install_service_started(
    layout: &Layout,
    dry_run: bool,
    elevated: bool,
    no_start: bool,
) -> Result<i32, String> {
    needs_admin("broker install-service", dry_run, elevated)?;
    let plan = install_service_plan_with(layout, no_start)?;
    if dry_run {
        admin_marker(true, elevated);
        apply(&plan, true)?;
    } else {
        let os = Os::current();
        let undo = plans::install_service_undo(os, service_installed(os));
        apply_or_undo(&OsSystem, &plan, &undo)?;
    }
    if !dry_run {
        if no_start {
            println!(
                "the broker is installed as a service in {} and not started: `localrunner broker start-service` starts it",
                service_root().display()
            );
        } else {
            println!(
                "the broker runs as a service from {}; `localrunner broker add` prints join codes",
                service_root().display()
            );
        }
        if Os::current() == Os::Linux {
            println!("log in again so that your user's new group membership applies");
        }
        let old = crate::doctor::stale_broker_files(&layout.root);
        if !old.is_empty() {
            println!("left over from a broker of your own user (nothing uses them now; remove them once you do not need the old history):");
            for p in old {
                println!("  {}", p.display());
            }
        }
    }
    Ok(0)
}

/// The stop window of the `upgrade` that runs this step, as the step sees it.
#[derive(Clone, Copy)]
pub struct Deadline<'a> {
    /// The window; `None` for a step nobody waits for.
    pub window: Option<&'a StopWindow>,
    /// The clock of the step.
    pub clock: &'a dyn Clock,
}

/// `broker update-service [--dry-run]`; `window` is the stop window of `upgrade`.
pub fn update_service(dry_run: bool, window: Option<&StopWindow>) -> Result<i32, String> {
    update_service_with(
        dry_run,
        crate::host::is_elevated(),
        service_installed(Os::current()),
        &Deadline {
            window,
            clock: &lr_exec::SystemClock,
        },
    )
}

/// `broker update-service` in a process whose rights are `elevated`, on a machine where the
/// service `installed` or not: it replaces the service's own copy of the binary with this one
/// and restarts the service. Without administrator rights, or past `deadline`, it is refused
/// before any change.
pub fn update_service_with(
    dry_run: bool,
    elevated: bool,
    installed: bool,
    deadline: &Deadline<'_>,
) -> Result<i32, String> {
    update_service_as(&exe()?, dry_run, elevated, installed, deadline)
}

/// `broker update-service` in a process that has the rights, with `new` as the new binary.
pub fn update_service_from(new: &Path) -> Result<i32, String> {
    let deadline = Deadline {
        window: None,
        clock: &lr_exec::SystemClock,
    };
    let installed = service_installed(Os::current());
    update_service_as(new, false, crate::host::is_elevated(), installed, &deadline)
}

fn update_service_as(
    this: &Path,
    dry_run: bool,
    elevated: bool,
    installed: bool,
    deadline: &Deadline<'_>,
) -> Result<i32, String> {
    let os = Os::current();
    if !dry_run && !elevated {
        return Err(format!(
            "broker update-service needs administrator rights; run: {}",
            elevated_command(os, this)
        ));
    }
    if !installed {
        return Err(
            "the broker is not installed as a service: run `broker install-service`".into(),
        );
    }
    let new = env!("CARGO_PKG_VERSION");
    let binary = service_binary(os);
    let read = |path: &Path| service_version(path);
    admin_marker(dry_run, elevated);
    if dry_run {
        println!("{}", version_line(read(&binary).as_deref(), new));
        return apply(&plans::update_service(os, this, &binary), true).map(|()| 0);
    }
    let low = crate::os_service::broker_service_definition(os)
        .is_some_and(|d| plans::with_open_files(os, &d).is_some());
    let report = update_service_before(deadline, &OsSystem, os, this, &binary, &read, new)?;
    for line in report_lines(&report) {
        println!("{line}");
    }
    if low && report.unchanged {
        println!("{}", limit_later_line(os));
    }
    Ok(if report.running_new { 0 } else { 1 })
}

/// The version of the installed broker service binary `path`. A process of root does not run that
/// file as root, since another user may have been able to replace it: it runs it as the account of
/// the service, which runs it anyway.
pub fn service_version(path: &Path) -> Option<String> {
    #[cfg(unix)]
    let (root, account) = (
        unsafe { libc::geteuid() } == 0,
        account_ids(crate::os_service::service_account(Os::current())),
    );
    #[cfg(not(unix))]
    let (root, account) = (false, None);
    service_version_as(path, root, account, version_run_as)
}

/// [`service_version`] in a process of `root` or not, where the service account has the user and
/// group ids `account`; `run` runs the file as those ids, or as this user without them. `None`
/// without a run when root finds no account.
pub fn service_version_as(
    path: &Path,
    root: bool,
    account: Option<(u32, u32)>,
    run: impl Fn(&Path, Option<(u32, u32)>) -> Option<String>,
) -> Option<String> {
    match (root, account) {
        (false, _) => run(path, None),
        (true, Some(ids)) if ids.0 != 0 => run(path, Some(ids)),
        (true, _) => None,
    }
}

#[cfg(unix)]
fn account_ids(name: &str) -> Option<(u32, u32)> {
    let name = std::ffi::CString::new(name).ok()?;
    let entry = unsafe { libc::getpwnam(name.as_ptr()).as_ref() }?;
    Some((entry.pw_uid, entry.pw_gid))
}

fn version_run_as(path: &Path, ids: Option<(u32, u32)>) -> Option<String> {
    let mut command = std::process::Command::new(path);
    command.arg("--version").stdin(std::process::Stdio::null());
    #[cfg(unix)]
    if let Some((uid, gid)) = ids {
        use std::os::unix::process::CommandExt;
        command.uid(uid).gid(gid).env_clear().current_dir("/");
    }
    #[cfg(not(unix))]
    let _ = ids;
    let out = command.output().ok()?;
    super::upgrade_cmd::parse_version(&String::from_utf8_lossy(&out.stdout)).map(|v| v.text)
}

/// Said when the open-file limit in the definition of a running broker service was raised.
pub fn limit_later_line(os: Os) -> String {
    format!(
        "open-file limit: at least {} in the definition of the service, from its next start; it was not restarted, since jobs may run. When no job runs: {}",
        plans::OPEN_FILES,
        plans::reload_by_hand(os)
    )
}

/// The line printed before the service restarts: how many jobs run now, so the person sees what
/// the restart touches.
pub fn jobs_line(running: usize) -> String {
    match running {
        0 => "no job runs now".to_string(),
        1 => "1 job runs now: the broker is down for the restart, see `localrunner status`"
            .to_string(),
        n => format!(
            "{n} jobs run now: the broker is down for the restart, see `localrunner status`"
        ),
    }
}

/// `runner restart-service <names>`: starts the OS service of each runner again. Without
/// administrator rights it is refused before any change.
pub fn restart_runner_services(names: &[String], elevated: bool) -> Result<i32, String> {
    needs_admin("runner restart-service", false, elevated)?;
    Ok(restart_runner_services_on(
        &OsSystem,
        Os::current(),
        names,
        &|line| println!("{line}"),
    ))
}

/// Starts the OS service of each runner of `names` again through `system`, saying so for
/// each through `say`; the exit code is 1 when one of them did not start.
pub fn restart_runner_services_on(
    system: &dyn System,
    os: Os,
    names: &[String],
    say: &dyn Fn(&str),
) -> i32 {
    let mut code = 0;
    for name in names {
        let service = runner_service::service_name(os, name);
        match apply_all(system, &plans::restart_runner_service(os, &service)) {
            Ok(()) => say(&format!("runner {name}: OS service {service} restarted")),
            Err(e) => {
                code = 1;
                say(&format!(
                    "runner {name}: OS service {service} did not restart: {e}"
                ));
            }
        }
    }
    code
}

/// The command that starts the installed broker service of `os` by hand.
pub fn start_service_by_hand(os: Os) -> String {
    let name = service_name(os);
    match os {
        Os::Windows => format!("sc.exe start {name} (as administrator)"),
        Os::Linux => format!("sudo systemctl start {name}.service"),
        Os::MacOs => format!("sudo launchctl bootstrap system /Library/LaunchDaemons/{name}.plist"),
    }
}

/// What `broker update-service` did to the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReport {
    /// The version of the service binary before, when it printed one.
    pub old: Option<String>,
    /// The version installed.
    pub new: String,
    /// From the stop of the service to its start.
    pub down: Duration,
    /// Whether the service binary reports the new version after the start.
    pub running_new: bool,
    /// The service already had this version: it was not stopped.
    pub unchanged: bool,
}

/// `service: <old> -> <new>`.
pub fn version_line(old: Option<&str>, new: &str) -> String {
    format!("service: {} -> {new}", old.unwrap_or("unknown"))
}

/// The lines printed after an update.
pub fn report_lines(report: &UpdateReport) -> Vec<String> {
    if report.unchanged {
        return vec![format!(
            "service: {} is already current, not stopped",
            report.new
        )];
    }
    let mut out = vec![
        version_line(report.old.as_deref(), &report.new),
        format!(
            "service stopped and started, down for {} s",
            report.down.as_secs()
        ),
    ];
    if !report.running_new {
        out.push(format!(
            "the service binary still runs another version than {}: check `localrunner doctor`",
            report.new
        ));
    }
    out
}

/// [`update_service_on`] unless `upgrade` no longer waits for the step: then nothing is applied.
pub fn update_service_before(
    deadline: &Deadline<'_>,
    system: &dyn System,
    os: Os,
    exe: &Path,
    binary: &Path,
    read: &dyn Fn(&Path) -> Option<String>,
    new: &str,
) -> Result<UpdateReport, String> {
    if let Some(window) = deadline.window {
        window.begin(deadline.clock)?;
    }
    update_service_on(system, os, exe, binary, read, new)
}

/// Stops the service, replaces its binary and starts it again through `system`, timing the
/// stop; `read` gives the version of a binary, asked before the plan and after the start.
pub fn update_service_on(
    system: &dyn System,
    os: Os,
    exe: &Path,
    binary: &Path,
    read: &dyn Fn(&Path) -> Option<String>,
    new: &str,
) -> Result<UpdateReport, String> {
    let old = read(binary);
    if let Some(old_text) = old.as_deref() {
        let number = |t: &str| super::upgrade_cmd::parse_version(t).map(|v| v.number);
        if old_text == new {
            repair_service(system, os, exe, binary)?;
            return Ok(UpdateReport {
                old,
                new: new.to_string(),
                down: Duration::ZERO,
                running_new: true,
                unchanged: true,
            });
        }
        if matches!((number(old_text), number(new)), (Some(o), Some(n)) if o > n) {
            return Err(format!(
                "the service runs {old_text}, which is newer than this binary ({new}); \
                 run `localrunner upgrade` from the newer binary instead"
            ));
        }
    }
    let plan = plans::update_service(os, exe, binary);
    let (mut stopped, mut down) = (None, Duration::ZERO);
    for (i, action) in plan.iter().enumerate() {
        if let Err(e) = apply_one(system, action) {
            let mut message = format!("{action}: {e}");
            if i > 0 && i + 1 < plan.len() {
                let restart = &plan[plan.len() - 1];
                message.push_str(&match apply_one(system, restart) {
                    Ok(()) => "; the service was started again with its old binary".to_string(),
                    Err(e2) => format!("; starting the service again failed too: {e2}"),
                });
            }
            return Err(message);
        }
        if i == 0 {
            stopped = Some(Instant::now());
        }
        if i + 1 == plan.len() {
            down = stopped.map_or(Duration::ZERO, |t| t.elapsed());
        }
    }
    let running_new = read(binary).as_deref() == Some(new);
    Ok(UpdateReport {
        old,
        new: new.to_string(),
        down,
        running_new,
        unchanged: false,
    })
}

/// What `broker update-service` does to a service that already has its version, without a restart:
/// its directory is closed and its binary is replaced with `exe` (another user may have written the
/// old one) and given to root, its open-file limit is raised for the next start when it is too low,
/// and a macOS service that launchd does not hold is loaded.
fn repair_service(system: &dyn System, os: Os, exe: &Path, binary: &Path) -> Result<(), String> {
    let mut plan = match os {
        Os::Windows => Vec::new(),
        _ => plans::root_owned_binary(exe, binary),
    };
    plan.extend(plans::repair_open_files(os));
    if os == Os::MacOs {
        plan.extend(plans::start_service(os));
    }
    apply_all(system, &plan)
}

/// The plan that removes the broker service.
pub fn uninstall_service_plan() -> Vec<Action> {
    let os = Os::current();
    plans::uninstall_service(os, &service_binary(os))
}

/// The roles `role` names; without one, the roles `init` created.
pub fn chosen_roles(layout: &Layout, role: Option<RoleArg>) -> Result<Vec<NodeRole>, String> {
    let roles = match role {
        Some(RoleArg::Hub) => vec![NodeRole::Hub],
        Some(RoleArg::Broker) => vec![NodeRole::Broker],
        Some(RoleArg::Runner) => vec![NodeRole::Runner],
        Some(RoleArg::All) => NodeRole::ALL.to_vec(),
        None => init::roles(layout),
    };
    if roles.is_empty() {
        return Err("name a role (hub, broker, runner) or run `localrunner init` first".into());
    }
    Ok(roles)
}

/// The autostart entries of a hub or runner role: one per runner of the installation, or the
/// default runner when there is none yet.
pub fn entries(layout: &Layout, role: NodeRole) -> Vec<Entry> {
    match role {
        NodeRole::Hub => vec![Entry::Hub],
        NodeRole::Broker => Vec::new(),
        NodeRole::Runner => {
            let names = layout.runner_names();
            if names.is_empty() {
                vec![Entry::Runner(None)]
            } else {
                names.into_iter().map(|n| Entry::Runner(Some(n))).collect()
            }
        }
    }
}

/// The autostart plan of `entry` for this user.
pub fn autostart_plan(layout: &Layout, entry: Entry, on: bool) -> Result<Vec<Action>, String> {
    let inputs = autostart_inputs(layout, entry)?;
    let exe = &inputs.exe;
    let launcher = exe.with_file_name(crate::os_service::autostart::WINDOWS_LAUNCHER);
    if on && Os::current() == Os::Windows && !launcher.is_file() {
        return Err(format!(
            "{} is missing next to this binary; install both files again",
            launcher.display()
        ));
    }
    Ok(if on {
        plans::autostart_on(&inputs)
    } else {
        plans::autostart_off(&inputs)
    })
}

pub(crate) fn autostart_inputs(layout: &Layout, entry: Entry) -> Result<AutostartInputs, String> {
    Ok(AutostartInputs {
        os: Os::current(),
        exe: exe()?,
        entry,
        state_dir: layout.root.clone(),
        config_dir: (layout.config != layout.root).then(|| layout.config.clone()),
        home: home_dir()?,
        uid: current_uid(),
        user: lr_net::current_os_user().map_err(|e| e.to_string())?,
        principal: lr_net::current_os_principal().map_err(|e| e.to_string())?,
    })
}

fn task_hint(e: String) -> String {
    if Os::current() != Os::Windows {
        return e;
    }
    format!(
        "{e}\nTask Scheduler did not take the task. Run the command as the user the role is for, \
         in that user's session; where the machine's policy lets only administrators create \
         tasks, run it from an elevated prompt of that same user"
    )
}

fn runner_may_start(layout: &Layout, name: &str) -> Result<(), String> {
    let os = Os::current();
    if let Some(why) =
        runner_service::service_conflict(os, name, runner_service::installed(os, name))
    {
        return Err(why);
    }
    let allowed = crate::doctor::runner_allows_same_user(layout, name);
    match crate::doctor::same_user_verdict(layout, allowed) {
        Ok(Some(risk)) => {
            eprintln!("runner {name}: warning: {risk}");
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(refusal) => Err(format!("autostart runner {name}: {refusal}")),
    }
}

/// `autostart on|off [role [runner-name]] [--service] [--dry-run]`: the broker becomes or stops
/// being the OS service, hubs and runners start at the user's logon; `runner <name>` is one
/// runner, and with `service` that runner becomes or stops being an OS service
/// ([`runner_service_with`]). A runner the same-user rule of spec 3.12 refuses gets no
/// autostart entry.
pub fn autostart(
    layout: &Layout,
    switch: Switch,
    role: Option<RoleArg>,
    runner: Option<String>,
    service: bool,
    dry_run: bool,
) -> Result<i32, String> {
    if service {
        let verb = if switch == Switch::On { "on" } else { "off" };
        let usage =
            format!("--service is for one runner: autostart {verb} runner <name> --service");
        return match (role, runner) {
            (Some(RoleArg::Runner), Some(name)) => {
                runner_service_with(layout, switch, &name, dry_run, crate::host::is_elevated())
            }
            _ => Err(usage),
        };
    }
    autostart_with(
        layout,
        switch,
        role,
        runner,
        dry_run,
        crate::host::is_elevated(),
    )
}

/// What `autostart on|off` asks about the system units localrunner did not install, and where
/// its note about one that `off` leaves or `on` skips goes.
pub struct Units<'a> {
    /// The service managers of the machine.
    pub probe: &'a dyn ServiceProbe,
    /// Prints one note line.
    pub say: &'a dyn Fn(&str),
}

/// `autostart` in a process whose rights are `elevated`: the broker service needs them unless
/// `--dry-run` (spec 16.5).
pub fn autostart_with(
    layout: &Layout,
    switch: Switch,
    role: Option<RoleArg>,
    runner: Option<String>,
    dry_run: bool,
    elevated: bool,
) -> Result<i32, String> {
    let units = Units {
        probe: &SystemProbe,
        say: &|line| println!("{line}"),
    };
    autostart_units(layout, switch, role, runner, dry_run, elevated, &units)
}

/// [`autostart_with`] that learns about system units from `units`: `on` refuses a named hub or
/// runner an enabled one already starts and skips it otherwise, `off` names the one it leaves.
#[allow(clippy::too_many_arguments)]
pub fn autostart_units(
    layout: &Layout,
    switch: Switch,
    role: Option<RoleArg>,
    runner: Option<String>,
    dry_run: bool,
    elevated: bool,
    units: &Units<'_>,
) -> Result<i32, String> {
    let on = switch == Switch::On;
    let requested = role;
    if let Some(name) = runner {
        if role != Some(RoleArg::Runner) {
            return Err(
                "a name only goes with the role `runner`: autostart on runner <name>".into(),
            );
        }
        crate::runner_config::check_runner_name(&name)?;
        let who = format!("runner {name}");
        let entry = Entry::Runner(Some(name.clone()));
        let managed = runner_service::installed(Os::current(), &name);
        let unit = unmanaged_unit(&entry, managed, units.probe);
        if on {
            if let Some(unit) = &unit {
                return Err(unit_refusal(&who, &unit.name));
            }
            runner_may_start(layout, &name)?;
        }
        let label = entry.name();
        apply(&autostart_plan(layout, entry, on)?, dry_run).map_err(task_hint)?;
        if !dry_run {
            println!("{}", autostart_line(on, &label));
        }
        if let Some(unit) = unit {
            (units.say)(&unit_left(&who, &unit.name));
        }
        return Ok(0);
    }
    let mut left_for_admin = false;
    let mut broker_skipped = false;
    for role in chosen_roles(layout, role)? {
        if role == NodeRole::Broker {
            if !broker_in_scope(requested, on) {
                broker_skipped = true;
                continue;
            }
            if broker_left_for_admin(requested, dry_run, elevated) {
                left_for_admin = true;
                continue;
            }
            if on {
                install_service_with(layout, dry_run, elevated)?;
            } else {
                needs_admin("autostart off broker", dry_run, elevated)?;
                admin_marker(dry_run, elevated);
                apply(&uninstall_service_plan(), dry_run)?;
            }
            continue;
        }
        for entry in entries(layout, role) {
            let os = Os::current();
            let runner = match &entry {
                Entry::Hub | Entry::Freezer => None,
                Entry::Runner(n) => Some(
                    n.clone()
                        .unwrap_or_else(|| crate::roles::runner_base_name(layout, None, None)),
                ),
            };
            let managed = runner
                .as_deref()
                .is_some_and(|name| runner_service::installed(os, name));
            let who = runner
                .as_deref()
                .map_or_else(|| "hub".to_string(), |name| format!("runner {name}"));
            let unit = unmanaged_unit(&entry, managed, units.probe);
            if on {
                if let (Some(name), true) = (&runner, managed) {
                    println!(
                        "{who}: skipped, it runs as the OS service {}",
                        runner_service::service_name(os, name)
                    );
                    continue;
                }
                if let Some(unit) = &unit {
                    if entry == Entry::Hub && requested == Some(RoleArg::Hub) {
                        return Err(unit_refusal(&who, &unit.name));
                    }
                    (units.say)(&format!(
                        "{who}: skipped, the system unit {} (not installed by localrunner) starts it",
                        unit.name
                    ));
                    continue;
                }
                if let Some(name) = &runner {
                    runner_may_start(layout, name)?;
                }
            }
            let name = entry.name();
            apply(&autostart_plan(layout, entry, on)?, dry_run).map_err(task_hint)?;
            if !dry_run {
                println!("{}", autostart_line(on, &name));
            }
            if let Some(unit) = unit {
                (units.say)(&unit_left(&who, &unit.name));
            }
        }
    }
    if let Some(hint) = linger_hint(Os::current(), on, dry_run) {
        println!("{hint}");
    }
    if left_for_admin {
        println!("{}", admin_left(on));
    }
    if broker_skipped {
        println!(
            "broker: not touched; `localrunner autostart on broker` installs it as an OS service (administrator rights)"
        );
    }
    Ok(0)
}

fn unit_refusal(who: &str, unit: &str) -> String {
    format!(
        "autostart on {who}: the system unit {unit} is enabled (not installed by localrunner), \
         and a login autostart would start {who} twice; keep the unit, or disable it first: \
         sudo systemctl disable --now {unit}"
    )
}

fn unit_left(who: &str, unit: &str) -> String {
    format!(
        "{who}: the system unit {unit} (not installed by localrunner) is left enabled; to stop it \
         starting: sudo systemctl disable --now {unit}"
    )
}

/// The line `autostart on|off` prints for a login entry: `on` says when it starts.
pub fn autostart_line(on: bool, entry: &str) -> String {
    if on {
        format!("autostart on: {entry} (starts at user login)")
    } else {
        format!("autostart off: {entry}")
    }
}

fn runner_table(layout: &Layout, name: &str) -> Option<toml::Table> {
    let text = crate::build::runner_config_path(layout, name, None)
        .and_then(|p| std::fs::read_to_string(p).ok())?;
    toml::from_str::<toml::Table>(&text).ok()
}

fn runner_needs(table: &toml::Table) -> Vec<String> {
    let words = |key: &str| -> Vec<String> {
        table
            .get(key)
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let services = table
        .get("service")
        .and_then(toml::Value::as_table)
        .map(|t| t.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    words("tags")
        .into_iter()
        .chain(words("platforms"))
        .chain(services)
        .collect()
}

fn shell_safe(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c));
    if safe {
        word.to_string()
    } else {
        crate::os_service::quote::shell_word(word)
    }
}

/// The one command that runs `autostart on|off runner <name> --service` with administrator
/// rights on `os` for the installation of `layout` (its directories are named, so the elevated
/// run does not fall back to the administrator's own); printed, never run by this binary.
pub fn runner_service_command(
    os: Os,
    exe: &Path,
    switch: Switch,
    name: &str,
    layout: &Layout,
) -> String {
    let verb = if switch == Switch::On { "on" } else { "off" };
    let mut dirs = vec![("--state-dir", &layout.root)];
    if layout.config != layout.root {
        dirs.push(("--config-dir", &layout.config));
    }
    let tail = format!("autostart {verb} runner {name} --service");
    match os {
        Os::Windows => {
            let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "''"));
            let dirs: String = dirs
                .iter()
                .map(|(flag, p)| format!(" {flag} {}", q(p)))
                .collect();
            format!("& {} {tail}{dirs}", q(exe))
        }
        _ => {
            let dirs: String = dirs
                .iter()
                .map(|(flag, p)| format!(" {flag} {}", shell_safe(&p.display().to_string())))
                .collect();
            format!(
                "sudo {} {tail}{dirs}",
                shell_safe(&exe.display().to_string())
            )
        }
    }
}

/// `autostart on|off runner <name> --service` in a process whose rights are `elevated`: the
/// runner becomes or stops being an OS service ([`runner_service`]). `on` refuses the `ci`
/// runner, a runner that needs a desktop session, a runner the same-user rule of spec 3.12
/// refuses, and root or `SYSTEM` as its identity. Without administrator rights and without
/// `--dry-run` it is refused before any change, with the exact command to run.
pub fn runner_service_with(
    layout: &Layout,
    switch: Switch,
    name: &str,
    dry_run: bool,
    elevated: bool,
) -> Result<i32, String> {
    let user = original_user()?;
    let os = Os::current();
    let login = |n: &str| runner_service::login_entry(os, &user, n);
    let service = |n: &str| runner_service::service_config(os, n);
    let poll = |n: &str, polls: usize, settle: usize, want: bool| {
        runner_service::confirm_state(
            &mut || runner_service::running(os, n),
            &mut || std::thread::sleep(Duration::from_secs(1)),
            polls,
            settle,
            want,
        )
    };
    let started = |n: &str| poll(n, 15, 3, true);
    let stopped = |n: &str| poll(n, 30, 1, false).is_ok();
    let ctx = ServiceContext {
        user: user.clone(),
        elevated,
        principal: &runner_service::principal,
        access: &runner_service::key_state,
        login_entry: &login,
        service: &service,
        confirm_started: &started,
        confirm_stopped: &stopped,
        say: &|line| println!("{line}"),
    };
    runner_service_for(layout, switch, name, dry_run, &ctx)
}

/// What [`runner_service_for`] learns from the machine: the installing user (under `sudo` the
/// one who called it, elevated on Windows the session user), the rights of this process, the
/// id of a user, the ownership of a path, whether a login entry of that user starts a runner,
/// and the installed service of a runner.
pub struct ServiceContext<'a> {
    /// The installing OS user: the runner's owner and, on Linux and macOS, its account.
    pub user: String,
    /// Whether this process has administrator rights.
    pub elevated: bool,
    /// The id of an OS user: a SID on Windows, a uid elsewhere.
    pub principal: &'a dyn Fn(&str) -> Option<String>,
    /// The ownership of a path as this process sees it.
    pub access: &'a dyn Fn(&Path) -> runner_service::KeyState,
    /// Whether a login entry of [`ServiceContext::user`] starts the named runner.
    pub login_entry: &'a dyn Fn(&str) -> bool,
    /// The installed service of the named runner as the service manager holds it: `None`
    /// without a service, `Some(None)` when it cannot be read (always on Linux and macOS).
    pub service: &'a dyn Fn(&str) -> Option<Option<runner_service::ServiceConfig>>,
    /// Whether the started service of the named runner keeps running: `Err` with its last
    /// state otherwise (bounded).
    pub confirm_started: &'a dyn Fn(&str) -> Result<(), Option<bool>>,
    /// Whether the service of the named runner stopped (bounded).
    pub confirm_stopped: &'a dyn Fn(&str) -> bool,
    /// Prints one note line; the notes of an `on` run come before the rights are asked for, so
    /// they appear in `--dry-run` and in the refusal of a shell without them.
    pub say: &'a dyn Fn(&str),
}

/// [`runner_service_with`] for `ctx`. `on` refuses, in this order: root or `SYSTEM` as the
/// user (by name or id); the `ci` runner and a runner that needs a desktop session; a runner
/// missing from the installation or whose directory the user does not own; on Windows a runner
/// without its own broker key, or whose key is not the user's (a re-run over the user's own
/// service excepted); a runner a login entry also starts; a runner the same-user rule of spec
/// 3.12 refuses for the installing user. Then the rights. `off` on Windows gives the key back to
/// the user the service was installed for, and is refused when that user cannot be told;
/// otherwise only without the rights.
pub fn runner_service_for(
    layout: &Layout,
    switch: Switch,
    name: &str,
    dry_run: bool,
    ctx: &ServiceContext<'_>,
) -> Result<i32, String> {
    let on = switch == Switch::On;
    let verb = if on { "on" } else { "off" };
    let elevated = ctx.elevated;
    crate::runner_config::check_runner_name(name)?;
    let os = Os::current();
    let exe = exe()?;
    let table = runner_table(layout, name).unwrap_or_default();
    let needs = runner_needs(&table);
    let secrets = crate::runner_config::secret_sources(&table);
    let mut inputs = RunnerServiceInputs {
        os,
        exe: exe.clone(),
        name: name.to_string(),
        state_dir: layout.root.clone(),
        config_dir: (layout.config != layout.root).then(|| layout.config.clone()),
        user: ctx.user.clone(),
        secret_files: secrets
            .values()
            .filter_map(|from| match from {
                SecretFrom::File(path) => Some(path.clone()),
                _ => None,
            })
            .collect(),
        granted_files: Vec::new(),
    };
    inputs.granted_files =
        runner_service::read_grants_record(&runner_service::grants_record(&inputs));
    let key = runner_service::key_path(&inputs);
    let account = runner_service::account(&inputs);
    let user_id = (ctx.principal)(&ctx.user);
    let service_id = (ctx.principal)(&account);
    let installed = (ctx.service)(name);
    let owner = installed.as_ref().map(|c| {
        c.as_ref()
            .and_then(|c| runner_service::owner_from_command_line(&c.command))
    });
    if os == Os::Windows {
        let service = runner_service::service_name(os, name);
        let theirs = match &installed {
            Some(Some(config)) => runner_service::not_ours(name, config, &inputs),
            Some(None) => Some(format!(
                "cannot read the configuration of the service {service}, so it is left alone; \
                 check it as administrator: {}",
                named_status_command(os, &service)
            )),
            None => None,
        };
        if let Some(why) = theirs {
            return Err(format!("autostart {verb} runner {name} --service: {why}"));
        }
    }
    let mut restore_key = false;
    if on {
        let refused = |why: String| format!("autostart on runner {name} --service: {why}");
        if let Some(why) = runner_service::identity_refusal(&ctx.user, user_id.as_deref()) {
            return Err(refused(why));
        }
        let dir = layout.runner_dir(name);
        let joined = dir.join(crate::build::BROKER_FILE).is_file();
        let why = runner_service::refusal(name, &needs)
            .or_else(|| {
                runner_service::runner_dir_refusal(
                    name,
                    dir.is_dir(),
                    dir.is_dir()
                        && runner_service::dir_owned(os, &(ctx.access)(&dir), user_id.as_deref()),
                    &ctx.user,
                )
            })
            .or_else(|| runner_service::local_runner_refusal(os, name, joined))
            .or_else(|| {
                (os == Os::Windows)
                    .then(|| {
                        runner_service::key_handover_refusal(
                            name,
                            &ctx.user,
                            user_id.as_deref(),
                            service_id.as_deref(),
                            &key,
                            &(ctx.access)(&key),
                            owner.clone(),
                        )
                    })
                    .flatten()
            })
            .or_else(|| {
                runner_service::login_entry_refusal(name, (ctx.login_entry)(name), &ctx.user)
            });
        if let Some(why) = why {
            return Err(refused(why));
        }
        let allowed = crate::doctor::runner_allows_same_user(layout, name);
        if let Some(risk) = crate::doctor::same_user_verdict_for(layout, allowed, Some(&ctx.user))
            .map_err(|e| format!("autostart runner {name}: {e}"))?
        {
            eprintln!("runner {name}: warning: {risk}");
        }
        for note in runner_service::service_notes(&inputs, &needs, &secrets) {
            (ctx.say)(&note);
        }
    } else if os == Os::Windows {
        let exists = (ctx.access)(&key) != runner_service::KeyState::Missing;
        if let Some(owner) = runner_service::restore_owner(name, &key, exists, owner.clone())
            .map_err(|e| format!("autostart off runner {name} --service: {e}"))?
        {
            inputs.user = owner;
            restore_key = true;
        }
    }
    if !on && os == Os::Windows && installed.is_none() {
        let service = runner_service::service_name(os, name);
        let left = runner_service::restore_verdict(
            name,
            &key,
            &(ctx.access)(&key),
            &ctx.user,
            user_id.as_deref(),
            &account,
        )
        .map_err(|e| {
            format!("autostart off runner {name} --service: there is no OS service {service}; {e}")
        })?;
        if let Some(note) = left {
            println!("{note}");
        }
        println!("autostart off: runner {name} has no OS service {service}; nothing to stop");
        return Ok(0);
    }
    if !dry_run && !elevated {
        let how = if os == Os::Windows {
            "run it in a terminal started as administrator"
        } else {
            "run"
        };
        return Err(format!(
            "autostart {verb} runner {name} --service needs administrator rights; {how}: {}",
            runner_service_command(os, &exe, switch, name, layout)
        ));
    }
    admin_marker(dry_run, elevated);
    let system: &dyn System = if dry_run { &DryRun } else { &OsSystem };
    if on {
        runner_service::apply_install(
            system,
            &inputs,
            installed.is_some(),
            &mut || (ctx.service)(name),
            &mut || dry_run || (ctx.confirm_stopped)(name),
        )?;
        if os == Os::Windows && !dry_run {
            runner_service::handover_verdict(
                name,
                &key,
                &(ctx.access)(&key),
                &account,
                (ctx.principal)(&account).as_deref(),
                &ctx.user,
                &runner_service::off_command(&inputs),
            )?;
        }
        if !dry_run {
            (ctx.confirm_started)(name).map_err(|state| {
                runner_service::start_failure(
                    os,
                    name,
                    state,
                    &crate::os_service::service_run::runner_service_log(layout, name),
                )
            })?;
        }
    } else {
        runner_service::apply_uninstall(system, &inputs, restore_key, &mut || {
            dry_run || (ctx.confirm_stopped)(name)
        })?;
        if restore_key && !dry_run {
            let owner_id = (ctx.principal)(&inputs.user);
            if let Some(note) = runner_service::restore_verdict(
                name,
                &key,
                &(ctx.access)(&key),
                &inputs.user,
                owner_id.as_deref(),
                &account,
            )? {
                println!("{note}");
            }
        }
    }
    let existed = on && installed.is_some();
    if dry_run {
        return Ok(0);
    }
    let service = runner_service::service_name(os, name);
    if on {
        println!(
            "autostart on: runner {name} started as the OS service {service} under {} and kept \
             running for a few seconds; it starts after a reboot and keeps running after logout; \
             whether it reached its broker: localrunner status",
            runner_service::account(&inputs)
        );
        println!("its state: {}", named_status_command(os, &service));
        if existed {
            println!(
                "the service existed already: restart it so the running runner takes this \
                 definition: {}",
                named_restart_command(os, &service)
            );
        }
    } else {
        println!("autostart off: runner {name} is no longer an OS service");
        if let Some(root) = runner_service::job_root(&inputs) {
            println!(
                "the job directory {} and what jobs left in it stay; delete it by hand when it is \
                 no longer needed",
                root.display()
            );
        }
    }
    Ok(0)
}

/// Whether `autostart` leaves the broker service to an administrator: the role was not named
/// (`all` or the roles of `init`), so the user part still goes ahead, and the shell cannot do it.
pub fn broker_left_for_admin(requested: Option<RoleArg>, dry_run: bool, elevated: bool) -> bool {
    !dry_run && !elevated && requested != Some(RoleArg::Broker)
}

/// One line of `autostart status`: a role or runner and how the OS starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartRow {
    /// `hub`, `runner` or `broker`.
    pub role: String,
    /// The runner's name, else the role's.
    pub name: String,
    /// `login`, `service`, `unit` (a system unit localrunner did not install) or `none`.
    pub kind: String,
    /// For a service or a unit: whether it runs now, when the manager said.
    pub running: Option<bool>,
    /// For `unit`: the system unit's name.
    pub unit: Option<String>,
}

impl AutostartRow {
    /// A row.
    pub fn new(role: &str, name: &str, kind: &str, running: Option<bool>) -> AutostartRow {
        AutostartRow {
            role: role.into(),
            name: name.into(),
            kind: kind.into(),
            running,
            unit: None,
        }
    }
}

/// How the OS starts `entry`, shown as `role` `name`: `service` is the runner's OS service and
/// whether it runs, `login` whether a login entry starts it, and `probe` answers for a system
/// unit localrunner did not install.
pub fn autostart_row(
    role: &str,
    name: &str,
    entry: &Entry,
    service: Option<Option<bool>>,
    login: bool,
    probe: &dyn ServiceProbe,
) -> AutostartRow {
    if let Some(unit) = unmanaged_unit(entry, service.is_some(), probe) {
        return AutostartRow {
            unit: Some(unit.name),
            ..AutostartRow::new(role, name, "unit", unit.running)
        };
    }
    let (kind, running) = match (service, login) {
        (Some(running), _) => ("service", running),
        (None, true) => ("login", None),
        _ => ("none", None),
    };
    AutostartRow::new(role, name, kind, running)
}

/// The lines `autostart status` prints, one per row.
pub fn autostart_status_lines(rows: &[AutostartRow]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let who = if r.role == "runner" {
                format!("runner {}", r.name)
            } else {
                r.role.clone()
            };
            let state = match r.running {
                Some(true) => ", running",
                Some(false) => ", stopped",
                None => "",
            };
            match r.kind.as_str() {
                "login" => format!("{who}: on (starts at user login)"),
                "service" => format!("{who}: on (OS service{state})"),
                "unit" => format!(
                    "{who}: on (system unit {}{state}; not installed by localrunner)",
                    r.unit.as_deref().unwrap_or_default()
                ),
                _ => format!("{who}: off"),
            }
        })
        .collect()
}

/// The rows of `autostart status --json`.
pub fn autostart_status_json(rows: &[AutostartRow]) -> serde_json::Value {
    rows.iter()
        .map(|r| {
            let mut row = serde_json::json!({
                "role": r.role,
                "name": r.name,
                "kind": r.kind,
                "on": r.kind != "none",
                "running": r.running,
            });
            if let Some(unit) = &r.unit {
                row["unit"] = serde_json::Value::from(unit.as_str());
            }
            row
        })
        .collect::<Vec<_>>()
        .into()
}

/// `autostart status [role] [--json]`: reads the OS and changes nothing, no rights needed.
pub fn autostart_status(layout: &Layout, role: Option<RoleArg>, json: bool) -> Result<i32, String> {
    let os = Os::current();
    let user = lr_net::current_os_user().map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for role in chosen_roles(layout, role)? {
        if role == NodeRole::Broker {
            let installed = service_installed(os);
            rows.push(AutostartRow::new(
                "broker",
                "broker",
                if installed { "service" } else { "none" },
                None,
            ));
            continue;
        }
        for entry in entries(layout, role) {
            let (role_name, name) = match &entry {
                Entry::Hub | Entry::Freezer => ("hub", entry.name()),
                Entry::Runner(n) => (
                    "runner",
                    n.clone()
                        .unwrap_or_else(|| crate::roles::runner_base_name(layout, None, None)),
                ),
            };
            let service = matches!(entry, Entry::Runner(_))
                .then(|| {
                    runner_service::installed(os, &name).then(|| runner_service::running(os, &name))
                })
                .flatten();
            let login = crate::os_service::runner_service::login_entry_of(os, &user, &entry);
            rows.push(autostart_row(
                role_name,
                &name,
                &entry,
                service,
                login,
                &SystemProbe,
            ));
        }
    }
    if json {
        println!("{}", autostart_status_json(&rows));
    } else {
        for line in autostart_status_lines(&rows) {
            println!("{line}");
        }
    }
    Ok(0)
}

/// Whether `autostart on|off` with this `role` touches the broker service: `autostart on` without
/// a role enables only the hub and the runners, the broker needs `autostart on broker` (or
/// `all`) because it installs a system service under an account of its own.
pub fn broker_in_scope(role: Option<RoleArg>, on: bool) -> bool {
    !(on && role.is_none())
}

/// Whether `autostart` leaves the broker service step for an administrator in this session.
pub fn broker_step_pending(
    layout: &Layout,
    role: Option<RoleArg>,
    on: bool,
    dry_run: bool,
) -> bool {
    let elevated = crate::host::is_elevated();
    broker_in_scope(role, on)
        && chosen_roles(layout, role).is_ok_and(|r| r.contains(&NodeRole::Broker))
        && broker_left_for_admin(role, dry_run, elevated)
}

/// The hint `autostart on` prints on Linux once the user units are in place: without
/// `loginctl enable-linger` they start only when the user logs in.
pub fn linger_hint(os: Os, on: bool, dry_run: bool) -> Option<&'static str> {
    (on && !dry_run && os == Os::Linux)
        .then_some("to start without logging in: loginctl enable-linger")
}

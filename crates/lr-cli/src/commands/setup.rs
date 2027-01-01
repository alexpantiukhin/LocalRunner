//! `init`, `install` and `uninstall` (spec 10.1, 10.2, 10.5, 11.1).

use super::confirm::{confirm, Console, Strength};
use super::service_cmd::{autostart_plan, entries, uninstall_service_plan};
use super::upgrade_hooks::Registrations;
use super::RoleArg;
use crate::actions_runner::helper_control::{
    daemons_refusal, helper_daemons, remove_daemon, serves, uninstall_daemons, HelperDaemons,
    HelperHost, OsHelper,
};
use crate::init::{self, NodeRole};
use crate::os_service::autostart::WINDOWS_LAUNCHER;
use crate::os_service::plans::Entry;
use crate::os_service::{
    apply_all, original_user, service_installed, Action, DryRun, Os, OsSystem, System,
};
use crate::paths::Layout;
use crate::purge::{purge_target, Protected};
use crate::unmanaged_hooks::{
    other_owner, plan_take_back, quote, take_back, Account, HookFlags, TakeBack,
};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

fn roles_of(role: RoleArg) -> Vec<NodeRole> {
    match role {
        RoleArg::Hub => vec![NodeRole::Hub],
        RoleArg::Broker => vec![NodeRole::Broker],
        RoleArg::Runner => vec![NodeRole::Runner],
        RoleArg::All => NodeRole::ALL.to_vec(),
    }
}

/// `init [--role ...]`.
pub fn init(layout: &Layout, role: RoleArg) -> Result<i32, String> {
    let roles = roles_of(role);
    for c in init::init(layout, &roles, &original_user()?)? {
        let what = if c.written { "created" } else { "kept   " };
        println!("{what} {}", c.path.display());
    }
    println!("next: localrunner doctor");
    Ok(0)
}

/// Where `install` puts the binary by default (spec 10.3).
pub fn default_bin_dir() -> Result<PathBuf, String> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("Programs").join("Al.LocalRunner"))
            .ok_or_else(|| "LOCALAPPDATA is not set".into())
    } else {
        Ok(crate::os_service::home_dir()?.join(".local").join("bin"))
    }
}

/// The directory of the installed binary for `upgrade` and `uninstall`: `flag` (`--dir`), else
/// the one the OS services of this state directory start (`services`: their programs), else
/// `default`. Services in several directories, or in another one than the installation this
/// binary runs from (`running`), are refused.
pub fn bin_dir(
    flag: Option<PathBuf>,
    services: &[PathBuf],
    running: Option<&Path>,
    default: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        return Ok(dir);
    }
    let mut dirs: Vec<&Path> = Vec::new();
    for dir in services.iter().filter_map(|p| p.parent()) {
        if !dirs.iter().any(|d| same_dir(d, dir)) {
            dirs.push(dir);
        }
    }
    const FROM: &str =
        "the OS services of the runners of this state directory start localrunner from";
    match dirs.as_slice() {
        [] => default(),
        [dir] => match running.filter(|r| !same_dir(r, dir)) {
            None => Ok(dir.to_path_buf()),
            Some(running) => Err(format!(
                "{FROM} {}, while this binary is installed in {}: name the installation with --dir",
                dir.display(),
                running.display()
            )),
        },
        several => Err(format!(
            "{FROM} several directories: {}; name the installation with --dir",
            several
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn running_install() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let on_path = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| same_dir(&d, &dir)));
    (on_path || default_bin_dir().is_ok_and(|d| same_dir(&d, &dir))).then_some(dir)
}

/// [`bin_dir`] for the installation of `layout` on this machine.
pub fn installation_dir(layout: &Layout, flag: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        return Ok(dir);
    }
    let services = crate::os_service::runner_service::programs_of(Os::current(), layout);
    bin_dir(
        None,
        &services,
        running_install().as_deref(),
        default_bin_dir,
    )
}

pub(crate) fn binary_name() -> &'static str {
    if cfg!(windows) {
        "localrunner.exe"
    } else {
        "localrunner"
    }
}

fn binaries() -> Vec<&'static str> {
    let mut out = vec![binary_name()];
    if cfg!(windows) {
        out.push(WINDOWS_LAUNCHER);
    }
    out
}

/// The plan of `install`: the binary (on Windows with its windowless launcher) into `dir`,
/// `dir` on the user's `PATH`.
pub fn install_plan(exe: PathBuf, dir: PathBuf) -> Vec<Action> {
    let mut out = vec![Action::CreateDir(dir.clone())];
    for name in binaries() {
        let from = exe.with_file_name(name);
        let to = dir.join(name);
        if from != to {
            out.push(Action::Copy { from, to });
        }
    }
    out.push(Action::AddToUserPath(dir));
    out
}

/// The plan of `upgrade`: each binary of the new build replaces the installed one by renaming
/// that aside, so a running client keeps its file. The main binary is copied from `exe` itself,
/// whatever it is named; the others from the files beside it.
pub fn upgrade_plan(exe: PathBuf, dir: PathBuf) -> Vec<Action> {
    binaries()
        .into_iter()
        .filter_map(|name| {
            let from = match name == binary_name() {
                true => exe.clone(),
                false => exe.with_file_name(name),
            };
            let to = dir.join(name);
            (from != to).then_some(Action::ReplaceBinary { from, to })
        })
        .collect()
}

fn system(dry_run: bool) -> &'static dyn System {
    if dry_run {
        &DryRun
    } else {
        &OsSystem
    }
}

/// `install [--dir] [--role] [--allow-elevated] [--dry-run]`: idempotent, as an ordinary user;
/// it starts no role and enables no autostart (spec 10.1).
pub fn install(
    layout: &Layout,
    dir: Option<PathBuf>,
    role: RoleArg,
    allow_elevated: bool,
    dry_run: bool,
) -> Result<i32, String> {
    let elevated = crate::host::is_elevated();
    install_with(layout, dir, role, allow_elevated, dry_run, elevated)
}

/// `install` in a process whose rights are `elevated`: as root or administrator it is refused
/// unless `allow_elevated` (spec 10.1).
pub fn install_with(
    layout: &Layout,
    dir: Option<PathBuf>,
    role: RoleArg,
    allow_elevated: bool,
    dry_run: bool,
    elevated: bool,
) -> Result<i32, String> {
    if elevated && !allow_elevated {
        return Err("install refuses to run as root or administrator; add --allow-elevated".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    install_from(layout, dir, role, dry_run, exe, system(dry_run))
}

/// `install` of the binary `exe` whose plan is applied by `apply` (the user's `PATH` among
/// it); then `init` of `role`.
pub fn install_from(
    layout: &Layout,
    dir: Option<PathBuf>,
    role: RoleArg,
    dry_run: bool,
    exe: PathBuf,
    apply: &dyn System,
) -> Result<i32, String> {
    let dir = match dir {
        Some(d) => d,
        None => default_bin_dir()?,
    };
    apply_all(apply, &install_plan(exe, dir.clone()))?;
    if dry_run {
        println!("init --role {role:?} in {}", layout.root.display());
        return Ok(0);
    }
    init(layout, role)?;
    println!("{}", installed_line(&dir));
    if let Some(hint) = non_interactive_hint(&dir, cfg!(windows)) {
        println!("{hint}");
    }
    Ok(0)
}

/// The line `install` ends with.
pub fn installed_line(dir: &Path) -> String {
    format!(
        "installed in {}; open a new terminal for PATH, then: up, broker add or hub join",
        dir.display()
    )
}

/// The second line of `install` on Unix: a shell that runs one command (`ssh host 'localrunner status'`,
/// a script, an agent) does not read the profile files that got `dir` on `PATH`, so it needs the
/// full path or a `PATH` set where it reads it. `None` on Windows, whose user `Path` every process gets.
pub fn non_interactive_hint(dir: &Path, windows: bool) -> Option<String> {
    (!windows).then(|| {
        format!(
            "a shell that runs a single command (ssh host 'localrunner status', a script) does not read the profile: call {} by its full path, or put {} on PATH where that shell reads it",
            dir.join("localrunner").display(),
            dir.display()
        )
    })
}

/// Whether `uninstall --purge` may delete the state directory `root`: `--yes`, or `yes`
/// typed at the prompt written to `out`; without a terminal only `--yes` confirms.
pub fn purge_confirmed(
    root: &Path,
    yes: bool,
    terminal: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, String> {
    let question = format!("delete {} with keys, databases and logs?", root.display());
    let mut console = Console {
        terminal,
        input,
        out,
    };
    confirm(
        "--purge deletes the state directory",
        &question,
        Strength::Destructive,
        yes,
        &mut console,
    )
}

fn confirmed(root: &Path, yes: bool) -> Result<bool, String> {
    let terminal = std::io::stdin().is_terminal();
    purge_confirmed(
        root,
        yes,
        terminal,
        &mut std::io::stdin().lock(),
        &mut super::slow::stdout(),
    )
}

/// The plan of `uninstall` without stopping roles: autostart entries (the helper's too) off, the broker service
/// removed when `with_service`, the binary of `dir` removed, and `purge`, the state directory
/// [`crate::purge::purge_target`] allowed, deleted last.
pub fn uninstall_plan(
    layout: &Layout,
    dir: PathBuf,
    with_service: bool,
    purge: Option<PathBuf>,
) -> Result<Vec<Action>, String> {
    let mut out = Vec::new();
    let mut all = entries(layout, NodeRole::Runner);
    all.push(Entry::Hub);
    all.push(Entry::Freezer);
    if !all.contains(&Entry::Runner(None)) {
        all.push(Entry::Runner(None));
    }
    for e in all {
        out.extend(autostart_plan(layout, e, false)?);
    }
    if with_service {
        out.extend(uninstall_service_plan());
    }
    for name in binaries() {
        out.push(Action::RemoveFile(dir.join(name)));
    }
    out.push(Action::RemoveFromUserPath(dir));
    if let Some(root) = purge {
        out.push(Action::RemoveDirAll(root));
    }
    Ok(out)
}

/// Applies an `uninstall` plan with `system`; the state directory of a `RemoveDirAll` is checked
/// again by [`purge_target`] right before it goes, so a directory that changed since the
/// confirmation stays. Returns the exit code (1 when a step failed or was refused) and whether
/// the state directory was deleted.
pub fn apply_uninstall(plan: &[Action], system: &dyn System, protected: &Protected) -> (i32, bool) {
    let mut code = 0;
    let mut purged = false;
    for a in plan {
        if let Action::RemoveDirAll(root) = a {
            match purge_target(root, protected) {
                Ok(again) if &again == root => {}
                Ok(again) => {
                    eprintln!("{a}: the state directory is now {}", again.display());
                    code = 1;
                    continue;
                }
                Err(why) => {
                    eprintln!("{why}");
                    code = 1;
                    continue;
                }
            }
        }
        match system.apply(a) {
            Ok(()) => purged |= matches!(a, Action::RemoveDirAll(_)),
            Err(e) => {
                eprintln!("{a}: {e}");
                code = 1;
            }
        }
    }
    (code, purged)
}

/// Whether `uninstall` goes on after `down` answered `stopped`: only when every role stopped
/// (or did not run), so the binary is never removed under a running hub, broker or runner.
pub fn uninstall_may_go_on(stopped: Result<i32, String>) -> Result<(), String> {
    let hint = "nothing was removed; stop the roles with `localrunner down` and run \
                `localrunner uninstall` again";
    match stopped {
        Ok(0) => Ok(()),
        Ok(_) => Err(format!("some roles did not stop: {hint}")),
        Err(e) => Err(format!("stopping the roles: {e}; {hint}")),
    }
}

/// `uninstall [--purge] [--yes] [--dir] [--dry-run]` (spec 10.5): stops the roles (`down`), takes
/// back the job hooks of unmanaged runners (refusing before anything when one cannot be written),
/// removes autostart, the broker service (as administrator) and the binary; keys and history stay
/// unless `--purge` is confirmed. Keys stay registered at brokers until `runner remove`.
pub async fn uninstall(
    layout: &Layout,
    purge: bool,
    yes: bool,
    dir: Option<PathBuf>,
    dry_run: bool,
) -> Result<i32, String> {
    let found = helper_daemons();
    let by_daemon = serves(&found, &layout.root);
    let stop = async {
        let stopped = super::down_cmd::down_as(layout, Vec::new(), true, "uninstall").await;
        if stopped == Ok(0) && !by_daemon {
            for line in OsHelper.turn_off(layout)? {
                println!("{line}");
            }
        }
        stopped
    };
    let installed = service_installed(Os::current());
    let rights = ServiceRights {
        installed,
        elevated: installed && !dry_run && crate::host::is_elevated(),
    };
    let flags = UninstallFlags {
        purge,
        yes,
        dir,
        dry_run,
    };
    let registrations = super::upgrade_hooks::registrations(layout, true).await;
    let daemons = HelperDaemons {
        elevated: !found.is_empty() && crate::host::is_elevated(),
        found,
    };
    uninstall_with(
        layout,
        flags,
        rights,
        registrations,
        daemons,
        stop,
        system(dry_run),
    )
    .await
}

fn hooks_to_take_back(
    layout: &Layout,
    dir: &Path,
    registrations: &Registrations,
) -> Result<Vec<TakeBack>, String> {
    let found = match registrations {
        Registrations::Known(found) => found,
        Registrations::Unknown(why) => {
            let flags = HookFlags::of_layout(layout, layout.default_root().as_deref());
            let bin = quote(
                Os::current(),
                &dir.join(binary_name()).display().to_string(),
            );
            return Err(format!(
                "nothing was removed: the unmanaged runners of this machine cannot be listed ({why}), and the job hooks of one would go on calling the removed binary; start the hub with `{bin}{} up`, or make that broker database readable, then run `localrunner uninstall` again",
                flags.quoted(Os::current())
            ));
        }
    };
    let os = Os::current();
    let exe = dir.join(binary_name());
    let mut hooks = Vec::new();
    let mut refused = Vec::new();
    for r in found {
        let at = Path::new(&r.dir);
        match plan_take_back(os, at, &r.name, &exe) {
            Ok(plan) => hooks.extend(plan),
            Err(why) => {
                let owner = other_owner(at, &exe, None);
                let program = owner.as_ref().and_then(|o| o.copy.clone());
                let flags = HookFlags::of_layout(layout, layout.default_root().as_deref());
                let who = match owner.map(|o| o.account) {
                    Some(Account::Name(name)) => name,
                    Some(Account::Uid(uid)) => format!("uid {uid}"),
                    Some(Account::Unknown) | None => format!("the OS user that owns {}", r.dir),
                };
                refused.push(format!(
                    "the job hooks of unmanaged runner {} cannot be taken back ({why}): run `{}{} unmanaged remove {}` as {who} and restart that Actions runner",
                    r.name,
                    quote(os, &program.unwrap_or_else(|| exe.clone()).display().to_string()),
                    flags.quoted(os),
                    r.name
                ));
            }
        }
    }
    match refused.is_empty() {
        true => Ok(hooks),
        false => Err(format!(
            "nothing was removed: {}; then run `localrunner uninstall` again",
            refused.join("; ")
        )),
    }
}

fn take_back_hooks(hooks: &[TakeBack], dry_run: bool) -> bool {
    let mut done = true;
    for hook in hooks {
        let (name, dir) = (&hook.name, hook.dir.display());
        if dry_run {
            println!("unmanaged runner {name}: remove the job hook lines from the .env in {dir} and make its hook scripts do nothing");
            continue;
        }
        match take_back(Os::current(), hook) {
            Ok(()) => println!("unmanaged runner {name}: the job hook lines are removed from the .env in {dir} and its hook scripts do nothing now; restart that Actions runner"),
            Err(e) => {
                eprintln!("unmanaged runner {name}: its job hooks were not taken back: {e}");
                done = false;
            }
        }
    }
    done
}

/// The flags of `uninstall`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallFlags {
    /// `--purge`: also delete the state directory once confirmed.
    pub purge: bool,
    /// `--yes`: confirm `--purge` without asking.
    pub yes: bool,
    /// `--dir`: the directory of the binary; the default one when absent.
    pub dir: Option<PathBuf>,
    /// `--dry-run`: print the plan, change nothing.
    pub dry_run: bool,
}

/// The broker service of this machine as `uninstall` finds it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServiceRights {
    /// The broker is installed as an OS service.
    pub installed: bool,
    /// This process runs with administrator rights.
    pub elevated: bool,
}

/// What `uninstall` says when the broker service stays because it runs without administrator
/// rights.
pub fn service_stays_hint() -> &'static str {
    "the broker service stays: run `localrunner autostart off broker` as administrator"
}

/// Releases the held slot of each of the runners `names`, in order; the first release the broker
/// does not confirm ends it with the refusal of `uninstall`.
pub async fn release_held_slots(layout: &Layout, names: &[&str]) -> Result<(), String> {
    let mut released = Vec::new();
    for &name in names {
        match super::slot_cmd::release_held(layout, name).await {
            Ok(true) => {
                println!("unmanaged runner {name}: its held slot is released");
                released.push(name);
            }
            Ok(false) => {}
            Err(why) => {
                let gone = match released.is_empty() {
                    true => String::new(),
                    false => format!(
                        "; slots already released: {}, so their jobs are no longer counted",
                        released.join(", ")
                    ),
                };
                return Err(format!(
                    "nothing was removed: the slot of unmanaged runner {name} could not be released ({why}), and without its job hooks nothing would release it{gone}; start the broker with `localrunner up` and run `localrunner uninstall` again, or run it after the TTL of the slot has passed"
                ));
            }
        }
    }
    Ok(())
}

/// `uninstall` whose roles are stopped by `stop` (the `down --cancel` of every role) and whose
/// plan is applied by `apply`; nothing is applied unless `stop` says every role stopped. The
/// job hooks of `registrations` that call the binary are replaced with stubs before the plan is
/// applied. An installed broker service goes only when `rights` say administrator, else it stays with
/// [`service_stays_hint`] and exit code 1. Every helper LaunchDaemon of `daemons` that serves
/// this state directory or starts the binary is removed with root rights; without them nothing is
/// removed. Nothing is removed either when a slot held for one of the hooks cannot be released.
pub async fn uninstall_with(
    layout: &Layout,
    flags: UninstallFlags,
    rights: ServiceRights,
    registrations: Registrations,
    daemons: HelperDaemons,
    stop: impl std::future::Future<Output = Result<i32, String>>,
    apply: &dyn System,
) -> Result<i32, String> {
    let UninstallFlags {
        purge,
        yes,
        dir,
        dry_run,
    } = flags;
    let dir = installation_dir(layout, dir)?;
    println!("directory: {}", dir.display());
    let protected = Protected::of_process(&dir);
    let target = if purge {
        Some(purge_target(&layout.root, &protected)?)
    } else {
        None
    };
    let hooks = match hooks_to_take_back(layout, &dir, &registrations) {
        Ok(hooks) => hooks,
        Err(refused) => {
            eprintln!("{refused}");
            return Ok(1);
        }
    };
    let exe = dir.join(binary_name());
    let left = uninstall_daemons(&daemons.found, &layout.root, &exe);
    if !left.is_empty() && !daemons.elevated {
        eprintln!("{}", daemons_refusal(&left, &exe));
        return Ok(1);
    }
    let mut code = 0;
    if !dry_run {
        let names: Vec<&str> = hooks.iter().map(|h| h.name.as_str()).collect();
        if let Err(refused) = release_held_slots(layout, &names).await {
            eprintln!("{refused}");
            return Ok(1);
        }
        let stopped = stop.await;
        if let Err(why) = uninstall_may_go_on(stopped) {
            eprintln!("{why}");
            return Ok(1);
        }
    }
    let with_service = rights.installed && (dry_run || rights.elevated);
    if rights.installed && !with_service {
        eprintln!("{}", service_stays_hint());
        code = 1;
    }
    let target = match target {
        Some(t) if dry_run || confirmed(&t, yes)? => Some(t),
        _ => None,
    };
    if let Some(t) = target.as_ref().filter(|_| !dry_run) {
        println!("deleting the state directory {}", t.display());
    }
    for (at, daemon) in left.iter().enumerate() {
        let others: Vec<_> = daemons
            .found
            .iter()
            .filter(|d| !left[..at].iter().any(|gone| gone.user == d.user))
            .cloned()
            .collect();
        match remove_daemon(layout, daemon, &others, apply, dry_run) {
            Ok(lines) => lines.iter().for_each(|line| println!("{line}")),
            Err(e) => {
                eprintln!("the helper daemon of the OS user {}: {e}", daemon.user);
                return Ok(1);
            }
        }
    }
    if !take_back_hooks(&hooks, dry_run) {
        eprintln!("the binary stays, since the job hooks still call it");
        return Ok(1);
    }
    let plan = uninstall_plan(layout, dir, with_service, target.clone())?;
    let (failed, purged) = apply_uninstall(&plan, apply, &protected);
    code = code.max(failed);
    if !dry_run {
        match target.filter(|_| purged) {
            Some(t) => println!("uninstalled; deleted {}", t.display()),
            None => println!("uninstalled"),
        }
        if cfg!(windows) {
            for root in
                crate::os_service::runner_service::leftover_job_roots(&crate::paths::jobs_parent())
            {
                println!(
                    "the job directory {} stays; delete it by hand when it is no longer needed",
                    root.display()
                );
            }
        }
    }
    Ok(code)
}

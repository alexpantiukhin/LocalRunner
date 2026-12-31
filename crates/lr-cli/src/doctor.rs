//! `doctor` (spec 10.2): checks this node and prints what is wrong — OS, privileges,
//! directories, tree containment (cgroup v2 on Linux), `policy.toml` and its ports, runners
//! with their programs, and the reachability and certificate of every joined broker.

use crate::actions_runner::helper::HelperFiles;
use crate::actions_runner::{OsProcessTable, ProcessTable};
use crate::build::{BROKER_FILE, KEY_FILE};
use crate::commands::upgrade_copies::{self, Age};
use crate::commands::upgrade_hooks::{from_db, hooks_root, HostServices, NodeServices};
use crate::config_edit::elevated_command_line;
use crate::os_service::Os;
use crate::paths::Layout;
use crate::render::{Level, Out, Report};
use crate::runner_config::RunnerConfig;
use crate::unmanaged_hooks::{
    add_advice, review_hooks, Account, HookFlags, HookReview, HookState, OtherOwner,
};
use lr_abstractions::{Clock, Dialer, HubStore};
use lr_core::Timestamp;
use lr_exec::RunState;
use lr_net::TlsDialer;
use lr_proto::{FreezeState, UnmanagedState};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DIAL_LIMIT: Duration = Duration::from_secs(5);

/// The verdict of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Fine.
    Ok,
    /// Works, with a caveat.
    Warn,
    /// Broken.
    Fail,
}

/// One check and what it found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// What was checked.
    pub name: String,
    /// The verdict.
    pub status: Status,
    /// What was found.
    pub detail: String,
}

fn check(name: impl Into<String>, status: Status, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        status,
        detail: detail.into(),
    }
}

fn writable(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let probe = dir.join(format!(".doctor-{}", std::process::id()));
    std::fs::write(&probe, b"").map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

fn basics(layout: &Layout, elevated: bool, out: &mut Vec<Check>) {
    out.push(check(
        "os",
        Status::Ok,
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    ));
    out.push(if elevated {
        check(
            "privileges",
            Status::Warn,
            "running as root or administrator: runners refuse to start without allow_elevated",
        )
    } else {
        check("privileges", Status::Ok, "ordinary user")
    });
    out.push(match writable(&layout.root) {
        Ok(()) => check(
            "state directory",
            Status::Ok,
            layout.root.display().to_string(),
        ),
        Err(e) => check(
            "state directory",
            Status::Fail,
            format!("{}: {e}", layout.root.display()),
        ),
    });
    use lr_exec::Containment;
    out.push(match lr_exec::containment() {
        Containment::JobObject => check("process tree", Status::Ok, "Job Object"),
        Containment::CgroupScope => check(
            "process tree",
            Status::Ok,
            "cgroup v2 scope (systemd-run --user --scope)",
        ),
        Containment::DelegatedCgroup => check(
            "process tree",
            Status::Ok,
            "cgroup v2 subtree delegated to this process (Delegate=yes)",
        ),
        Containment::ProcessGroup => check(
            "process tree",
            Status::Warn,
            "process group only: this check ran from your shell, not from the runner service, so \
             it says nothing about the service (see the `runner <name> memory limit` line and \
             `enforcement` in `localrunner runners`); for a process started like this, detached \
             descendants may survive and `limit` runs as `warn` (Linux: no cgroup v2 user scope \
             and no delegated subtree with the memory controller)",
        ),
    });
}

/// The files of a broker that ran in the state directory `root`: its database with the journal
/// files, certificate and key; only those that exist.
pub fn stale_broker_files(root: &Path) -> Vec<std::path::PathBuf> {
    [
        "broker.db",
        "broker.db-wal",
        "broker.db-shm",
        "broker-cert.pem",
        "broker-key.pem",
    ]
    .iter()
    .map(|n| root.join(n))
    .filter(|p| p.exists())
    .collect()
}

/// The warning for a broker database left in the state directory of a user while the broker
/// runs as the OS service: nothing uses it, and `up broker --state-dir` would start a second
/// broker on it.
pub fn stale_broker_db(
    root: &Path,
    broker_is_service: bool,
    root_is_service: bool,
) -> Option<Check> {
    let db = root.join("broker.db");
    (broker_is_service && !root_is_service && db.exists()).then(|| {
        check(
            "broker.db",
            Status::Warn,
            format!(
                "{} is left over: the broker runs as a service with its own state; nothing uses this database, remove it with its -wal/-shm files, certificate and key once you do not need the old history",
                db.display()
            ),
        )
    })
}

/// The warning for a broker service binary that a user other than root can replace.
fn service_binary_check(layout: &Layout) -> Option<Check> {
    let os = Os::current();
    if os == Os::Windows || !layout.broker_is_service() {
        return None;
    }
    let binary = crate::os_service::service_binary(os);
    let found = crate::os_service::trust::service_binary_problem(&binary, usize::MAX)?;
    Some(check(
        "broker service binary",
        Status::Warn,
        format!(
            "{found}: a user other than root can replace the program the broker service runs; `sudo localrunner broker update-service` repairs the binary and its directory, for any other path named here run `sudo chown root` and `sudo chmod go-w` on it"
        ),
    ))
}

async fn policy(layout: &Layout, out: &mut Vec<Check>) {
    out.extend(stale_broker_db(
        &layout.root,
        layout.broker_is_service(),
        layout.is_service(),
    ));
    match crate::commands::admin_cmd::broker_policy(layout).await {
        Some(Ok(found)) => {
            let (path, warnings) = (found.path, found.warnings);
            out.push(check(
                "policy.toml",
                Status::Ok,
                format!("{path} (the file the running broker uses)"),
            ));
            for w in warnings {
                out.push(check("policy.toml", Status::Warn, w));
            }
            return;
        }
        Some(Err(e)) => {
            out.push(check("policy.toml", Status::Fail, e));
            return;
        }
        None => {}
    }
    if let Some(note) = crate::commands::admin_cmd::service_policy_note(layout) {
        if crate::commands::admin_cmd::service_running(layout).await {
            out.push(check(
                "policy.toml",
                Status::Ok,
                crate::commands::admin_cmd::service_running_note(),
            ));
            return;
        }
        out.push(check("policy.toml", Status::Warn, note));
    }
    let path = layout.config_file("policy.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let file = match lr_broker::policy::load(&text) {
        Ok(f) => f,
        Err(e) => {
            out.push(check("policy.toml", Status::Fail, e.to_string()));
            return;
        }
    };
    out.push(check("policy.toml", Status::Ok, path.display().to_string()));
    let in_container = crate::host::in_container();
    let addresses = crate::broker_admin::listen_addresses(&file.listen.addresses, in_container);
    for a in addresses.unwrap_or_default() {
        let addr = a.socket_addr();
        if addr.port() == 0 {
            continue;
        }
        out.push(match std::net::TcpListener::bind(addr) {
            Ok(_) => check(format!("port {addr}"), Status::Ok, "free"),
            Err(e) => check(
                format!("port {addr}"),
                Status::Warn,
                format!("{e} (the broker itself, or another program)"),
            ),
        });
    }
}

fn names_another_user(entry: &lr_broker::policy::LocalUserEntry, owner: Option<&str>) -> bool {
    let Some(owner) = owner else {
        return true;
    };
    let users = lr_net::LocalUsers::new(vec![lr_net::LocalUser {
        name: entry.name.clone(),
        label: entry.label.clone(),
    }]);
    let me = lr_abstractions::Peer {
        endpoint: lr_core::Endpoint::Ipc {
            os_user: owner.to_string(),
        },
        key: None,
        access: lr_abstractions::PeerAccess::Local,
    };
    users.admit(&me).is_err()
}

static INSTALLATION_OWNER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Names the OS user the installation belongs to for this process, when the process runs under
/// another account (a runner service under its Windows virtual account): [`same_user_risk`]
/// then compares the policy's users with that user instead of the process's own.
pub fn set_installation_owner(user: String) {
    let _ = INSTALLATION_OWNER.set(user);
}

/// The user named with [`set_installation_owner`]; `None` in a process of the user itself.
pub fn installation_owner() -> Option<String> {
    INSTALLATION_OWNER.get().cloned()
}

/// The risk of spec 3.12 when the broker of `layout` runs under this OS user, not as an OS
/// service, next to a runner of the same user (`with_runner`) while its policy (the default
/// one without `policy.toml`) admits clients other than the owner (a `[listen]` address or a
/// `[[local_user]]` naming another OS user) and lets some client run any command: the job of
/// such a client then acts as the pool owner (admin channel, broker key and databases). `None`
/// when that is not the case or the policy is unreadable.
pub fn same_user_risk(layout: &Layout, with_runner: bool) -> Option<String> {
    same_user_risk_for(layout, with_runner, None)
}

/// [`same_user_risk`] for the installation of OS user `owner`; `None` means the owner set by
/// [`set_installation_owner`], else the user of this process. An elevated run (`sudo`, another
/// administrator) names the installing user, since its own user is not the owner.
pub fn same_user_risk_for(
    layout: &Layout,
    with_runner: bool,
    owner: Option<&str>,
) -> Option<String> {
    use lr_broker::policy::CommandMode;
    if !with_runner || layout.broker_is_service() {
        return None;
    }
    let text = match std::fs::read_to_string(layout.config_file("policy.toml")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let file = lr_broker::policy::load(&text).ok()?;
    if file.accepts("same-os-user") {
        return None;
    }
    let owner = owner
        .map(str::to_string)
        .or_else(installation_owner)
        .or_else(|| lr_net::current_os_user().ok());
    let others = file
        .local_users
        .iter()
        .any(|u| names_another_user(u, owner.as_deref()));
    if file.listen.addresses.is_empty() && !others {
        return None;
    }
    let any = file.commands.default == CommandMode::Any
        || file
            .commands
            .client
            .iter()
            .any(|c| c.mode == CommandMode::Any);
    any.then(|| {
        [
            "the broker and a runner run under the same OS user and the policy lets clients run",
            "any command: a job of another client can use the broker admin channel, its key and",
            "its databases (spec 3.12); run the runner under its own OS user, or the broker as an",
            "OS service, or set [commands] default = \"named\"",
        ]
        .join(" ")
    })
}

/// Whether a runner of `layout` may start next to the broker of its OS user (spec 3.12): with
/// the risk of [`same_user_risk`] it is refused unless its `runner.toml` sets
/// `allow_same_user_as_broker = true` (`allowed`), which keeps the risk as a warning. `Ok(None)`
/// when there is no risk.
pub fn same_user_verdict(layout: &Layout, allowed: bool) -> Result<Option<String>, String> {
    same_user_verdict_for(layout, allowed, None)
}

/// [`same_user_verdict`] for the installation of OS user `owner` (see [`same_user_risk_for`]).
pub fn same_user_verdict_for(
    layout: &Layout,
    allowed: bool,
    owner: Option<&str>,
) -> Result<Option<String>, String> {
    match same_user_risk_for(layout, true, owner) {
        None => Ok(None),
        Some(risk) if allowed => Ok(Some(risk)),
        Some(risk) => Err(format!(
            "the runner refuses to start: {risk}; or set allow_same_user_as_broker = true in \
             runner.toml to accept the risk"
        )),
    }
}

/// `allow_same_user_as_broker` of the `runner.toml` that runner `name` of `layout` reads when it
/// is started without `--config`; `false` when the file is absent, unreadable or does not set
/// it.
pub fn runner_allows_same_user(layout: &Layout, name: &str) -> bool {
    crate::build::runner_config_path(layout, name, None)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|text| crate::runner_config::allows_same_user_as_broker(&text))
}

/// The verdict of [`same_user_verdict`] for each runner of `layout`, judged for the user of the
/// installation; nothing when its broker is the OS service.
pub fn same_user_checks(layout: &Layout, services: &dyn NodeServices) -> Vec<Check> {
    let mut out = Vec::new();
    if layout.broker_is_service_with(services.broker_installed()) {
        return out;
    }
    for name in layout.runner_names() {
        let label = format!("runner {name} and broker user");
        let Ok(text) = crate::runner_file::text_in_use(layout, &name) else {
            continue;
        };
        let allowed = crate::runner_config::allows_same_user_as_broker(&text);
        let owner = layout.owner().map(|o| o.user.as_str());
        match same_user_verdict_for(layout, allowed, owner) {
            Ok(None) => {}
            Ok(Some(risk)) => out.push(check(
                label,
                Status::Warn,
                format!("{risk} (allow_same_user_as_broker = true accepts it)"),
            )),
            Err(refusal) => out.push(check(label, Status::Fail, refusal)),
        }
    }
    out
}

/// One `warn` per secret of runner `name` whose source gives no value now (an `env:` variable
/// unset in this process, a missing `file:`), naming the secret and the way to store it that
/// survives restarts; never a value.
pub fn secret_checks(
    name: &str,
    sources: &std::collections::BTreeMap<String, crate::runner_config::SecretFrom>,
) -> Vec<Check> {
    secret_checks_in(name, sources, None)
}

/// [`secret_checks`] against the environment of the unit that starts the runner (`unit`, see
/// [`crate::unit_env`]) when there is one; without a unit against the environment of this shell,
/// and the text says so.
pub fn secret_checks_in(
    name: &str,
    sources: &std::collections::BTreeMap<String, crate::runner_config::SecretFrom>,
    unit: Option<&std::collections::BTreeMap<String, String>>,
) -> Vec<Check> {
    let env = match unit {
        Some(map) => crate::unit_env::RunnerEnv::Unit(map.clone()),
        None => crate::unit_env::RunnerEnv::Shell,
    };
    secret_checks_for(name, sources, &env)
}

/// [`secret_checks`] against `env`, the environment the runner has.
pub fn secret_checks_for(
    name: &str,
    sources: &std::collections::BTreeMap<String, crate::runner_config::SecretFrom>,
    env: &crate::unit_env::RunnerEnv,
) -> Vec<Check> {
    crate::secrets::ConfigSecrets::new(sources.clone())
        .unavailable_in(&|v| env.lookup(v), &|v| env.missing(v))
        .into_iter()
        .map(|(secret, why)| {
            check(
                format!("runner {name}"),
                Status::Warn,
                format!(
                    "secret {secret}: {why}; `localrunner secret set {name} {secret}` keeps it in a file that survives restarts"
                ),
            )
        })
        .collect()
}

/// The checks of the settings, programs and secrets of each runner of `layout`.
pub async fn runner_checks(layout: &Layout, services: &dyn NodeServices) -> Vec<Check> {
    let mut out = Vec::new();
    let host = crate::host::resources();
    for name in layout.runner_names() {
        let dir = layout.runner_dir(&name);
        let label = format!("runner {name}");
        let text = match crate::runner_file::text_in_use(layout, &name) {
            Ok(text) => text,
            Err(e) => {
                out.push(check(label, Status::Fail, e));
                continue;
            }
        };
        match RunnerConfig::parse(&text, Some(&name), &name, dir, host) {
            Err(e) => out.push(check(label, Status::Fail, e.to_string())),
            Ok(mut cfg) => {
                let problems = cfg.check_programs();
                let env_notes = cfg.env_notes(cfg!(windows), |n| std::env::var(n).ok());
                let env =
                    crate::unit_env::runner_env(layout, &name, || services.runner_runs(&name))
                        .await;
                let secrets = secret_checks_for(&name, &cfg.secrets, &env);
                if problems.is_empty()
                    && cfg.warnings.is_empty()
                    && env_notes.is_empty()
                    && secrets.is_empty()
                {
                    out.push(check(label.clone(), Status::Ok, "runner.toml and programs"));
                }
                for w in &cfg.warnings {
                    out.push(check(
                        label.clone(),
                        Status::Warn,
                        format!("runner.toml: {w}"),
                    ));
                }
                for n in env_notes {
                    out.push(check(label.clone(), Status::Warn, n));
                }
                for p in problems {
                    out.push(check(label.clone(), Status::Warn, p));
                }
                out.extend(secrets);
            }
        }
    }
    out
}

/// How runner autostart is set up for one runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartFound {
    /// The runner's OS service: `None` when it has none, else whether it runs (`None` when the
    /// service manager did not say).
    pub service: Option<Option<bool>>,
    /// A login entry starts it (a scheduler task, a systemd user unit, a LaunchAgent).
    pub login: bool,
    /// Linux: an enabled system unit localrunner did not install starts it.
    pub unit: Option<crate::os_service::launch::SystemUnit>,
    /// Linux: `Linger` of the user (`loginctl show-user -p Linger`), `None` when unknown.
    pub linger: Option<bool>,
    /// The runner reaches its broker over the user's local channel and this OS gives such a
    /// runner no service (a Windows service account cannot use that channel): it has to be
    /// joined to the broker with its own key first.
    pub local_channel: bool,
}

/// `Linger` from `loginctl show-user -p Linger` output: `None` when the output has no such line.
pub fn parse_linger(output: &str) -> Option<bool> {
    output.lines().find_map(|line| {
        let value = line.trim().strip_prefix("Linger=")?;
        Some(value.trim() == "yes")
    })
}

fn unit_autostart(
    name: &str,
    unit: &crate::os_service::launch::SystemUnit,
    login: bool,
) -> (Status, String) {
    let who = format!("system unit {} (not installed by localrunner)", unit.name);
    let mut warnings = Vec::new();
    if login {
        warnings.push(format!(
            "the {who} and a login autostart both start it: remove the login one with \
             `localrunner autostart off runner {name}`"
        ));
    }
    if unit.running == Some(false) {
        warnings.push(format!(
            "the {who} is enabled but not running; its state: {}",
            crate::os_service::state::named_status_command(
                crate::os_service::Os::Linux,
                &unit.name
            )
        ));
    }
    if unit.runtime {
        warnings.push(format!(
            "{who} is enabled until the next reboot only (enabled-runtime) and does not start \
             after one; to keep it: sudo systemctl enable {}",
            unit.name
        ));
    }
    if warnings.is_empty() {
        (Status::Ok, format!("{who}: starts after a reboot"))
    } else {
        (Status::Warn, warnings.join("; "))
    }
}

/// The `autostart` check of runner `name`: `ok` when it survives logout and starts after a
/// reboot (an OS service, or a Linux user unit with lingering), `warn` for a login autostart
/// only, a stopped service, or a service and a login entry at once; `None` without autostart.
pub fn autostart_check(name: &str, found: &AutostartFound) -> Option<Check> {
    let label = format!("runner {name} autostart");
    if let Some(unit) = &found.unit {
        let (status, detail) = unit_autostart(name, unit, found.login);
        return Some(check(label, status, detail));
    }
    let detail = match (found.service, found.login) {
        (Some(_), true) => (
            Status::Warn,
            format!(
                "an OS service and a login autostart both start it: remove the login one with \
                 `localrunner autostart off runner {name}`"
            ),
        ),
        (Some(Some(false)), false) => (
            Status::Warn,
            format!(
                "the OS service is installed but not running; its state: {}",
                crate::os_service::state::named_status_command(
                    crate::os_service::Os::current(),
                    &crate::os_service::runner_service::service_name(
                        crate::os_service::Os::current(),
                        name
                    )
                )
            ),
        ),
        (Some(_), false) => (
            Status::Ok,
            "OS service: survives logout and starts after a reboot".to_string(),
        ),
        (None, true) if found.linger == Some(true) => (
            Status::Ok,
            "user unit with lingering (loginctl enable-linger): survives logout and starts after a reboot"
                .to_string(),
        ),
        (None, true) if found.local_channel => (
            Status::Warn,
            format!(
                "starts at login only: it stops at logout and does not start after a reboot \
                 until someone logs in; it uses the local channel of this user, which a service \
                 cannot use, so `autostart on runner {name} --service` would be refused: {}",
                crate::os_service::runner_service::join_steps(name)
            ),
        ),
        (None, true) => (
            Status::Warn,
            format!(
                "starts at login only: it stops at logout and does not start after a reboot \
                 until someone logs in; to keep it running: `localrunner autostart on runner \
                 {name} --service` (administrator)"
            ),
        ),
        (None, false) => return None,
    };
    Some(check(label, detail.0, detail.1))
}

/// The `restart` check of runner `name`: `warn` when its systemd unit `unit` has
/// `Restart=always` (`always`), `None` otherwise.
pub fn restart_always_check(name: &str, unit: &str, always: bool) -> Option<Check> {
    always.then(|| {
        check(
            format!("runner {name} restart"),
            Status::Warn,
            format!(
                "{unit} has Restart=always, so systemd starts the runner again after `down` \
                 drained it and it takes new jobs: set Restart=on-failure in the unit"
            ),
        )
    })
}

/// The `limit` check of runner `name` installed as a Linux system service whose unit reads
/// `unit`: `ok` when the unit delegates its cgroup subtree (`Delegate=yes`); whether the
/// runner can use it (the memory controller, `cgroup.kill`, a writable subtree) is decided when
/// it starts and shown as its `enforcement`. `warn` otherwise, because a system service has no
/// user manager and `limit` then runs as `warn`.
pub fn delegation_check(name: &str, unit: &str, exe: &Path, layout: &Layout) -> Check {
    let label = format!("runner {name} memory limit");
    if unit.lines().any(|l| l.trim() == "Delegate=yes") {
        return check(
            label,
            Status::Ok,
            "the service unit has Delegate=yes; whether the runner holds job memory in it is \
             checked when the runner starts: `enforcement os` in `localrunner runners` means \
             yes, `watcher` means `limit` runs as `warn` (needs the memory controller and Linux \
             5.14+ for cgroup.kill)",
        );
    }
    let line = |verb: &str| {
        let mut args = crate::commands::rights::layout_args(layout);
        args.extend(["autostart", verb, "runner", name, "--service"].map(String::from));
        elevated_command_line(crate::os_service::Os::Linux, exe, &args)
    };
    check(
        label,
        Status::Warn,
        format!(
            "the service unit has no Delegate=yes and a system service has no user manager, so \
             `limit` runs as `warn` (enforcement watcher); reinstall the unit: `{}`, then `{}`",
            line("off"),
            line("on")
        ),
    )
}

fn output_of(program: &str, args: &[&str]) -> Option<std::process::Output> {
    let path = crate::os_service::programs::program_path(program).ok()?;
    std::process::Command::new(path).args(args).output().ok()
}

fn installation_user(layout: &Layout) -> Option<String> {
    match layout.owner() {
        Some(owner) => Some(owner.user.clone()),
        None => lr_net::current_os_user().ok(),
    }
}

fn login_entry(layout: &Layout, os: crate::os_service::Os, name: &str) -> bool {
    installation_user(layout)
        .is_some_and(|user| crate::os_service::runner_service::login_entry(os, &user, name))
}

fn linger(layout: &Layout, os: crate::os_service::Os) -> Option<bool> {
    if os != crate::os_service::Os::Linux {
        return None;
    }
    let user = installation_user(layout)?;
    let out = output_of("loginctl", &["show-user", "-p", "Linger", &user])?;
    parse_linger(&String::from_utf8_lossy(&out.stdout))
}

fn autostart(layout: &Layout, out: &mut Vec<Check>) {
    use crate::os_service::autostart::Entry;
    use crate::os_service::launch::{unmanaged_unit, SystemProbe};
    use crate::os_service::{runner_service, Os};
    let os = Os::current();
    for name in layout.runner_names() {
        let service =
            runner_service::installed(os, &name).then(|| runner_service::running(os, &name));
        let login = login_entry(layout, os, &name);
        let joined = layout.runner_dir(&name).join(BROKER_FILE).is_file();
        let found = AutostartFound {
            local_channel: runner_service::local_runner_refusal(os, &name, joined).is_some(),
            service,
            login,
            unit: unmanaged_unit(
                &Entry::Runner(Some(name.clone())),
                service.is_some(),
                &SystemProbe,
            ),
            linger: if login { linger(layout, os) } else { None },
        };
        out.extend(autostart_check(&name, &found));
        if os == Os::Linux && (found.service.is_some() || found.unit.is_some()) {
            let unit = match &found.unit {
                Some(unit) => unit.name.clone(),
                None => format!("{}.service", runner_service::service_name(os, &name)),
            };
            let always = crate::os_service::state::restarts_always(&unit);
            out.extend(restart_always_check(&name, &unit, always));
        }
        if os == Os::Linux && found.service.is_some() {
            let unit = runner_service::definition_path(os, &name)
                .and_then(|p| std::fs::read_to_string(p).ok());
            let exe = std::env::current_exe().unwrap_or_default();
            out.extend(unit.map(|u| delegation_check(&name, &u, &exe, layout)));
        }
    }
}

/// The text of a failed dial of `address`: a refused connection (`raw` is the OS error) says
/// that nothing listens there and how a broker service is started, instead of the OS number.
pub fn dial_failure_text(address: &str, raw: &str) -> String {
    let refused = ["os error 111", "os error 10061", "onnection refused"]
        .iter()
        .any(|m| raw.contains(m));
    if refused {
        format!(
            "{address}: nothing listens there (the broker is stopped, or the address is wrong); on a machine where the broker is a service start it with `systemctl start {}` (Linux), `Start-Service {}` (Windows, administrator) or `launchctl kickstart system/{}` (macOS)",
            crate::os_service::service_name(crate::os_service::Os::Linux),
            crate::os_service::service_name(crate::os_service::Os::Windows),
            crate::os_service::service_name(crate::os_service::Os::MacOs),
        )
    } else {
        format!("{address}: {raw}")
    }
}

async fn reach(name: String, key: &Path, address: &str, fingerprint: &str) -> Check {
    let key = match lr_net::ClientKey::load(key) {
        Ok(k) => std::sync::Arc::new(k),
        Err(e) => return check(name, Status::Fail, format!("{}: {e}", key.display())),
    };
    let dialer = TlsDialer::new(key);
    match tokio::time::timeout(DIAL_LIMIT, dialer.dial(address, Some(fingerprint))).await {
        Ok(Ok(t)) => {
            t.close().await;
            check(
                name,
                Status::Ok,
                format!("{address} reachable, certificate fingerprint matches, key accepted"),
            )
        }
        Ok(Err(e)) => check(
            name,
            Status::Fail,
            dial_failure_text(address, &e.to_string()),
        ),
        Err(_) => check(name, Status::Fail, format!("{address}: no answer in 5 s")),
    }
}

#[derive(serde::Deserialize)]
struct BrokerFile {
    address: String,
    fingerprint: Option<String>,
}

async fn brokers(layout: &Layout, out: &mut Vec<Check>) {
    for name in layout.runner_names() {
        let dir = layout.runner_dir(&name);
        let Ok(text) = std::fs::read_to_string(dir.join(BROKER_FILE)) else {
            continue;
        };
        let label = format!("runner {name} broker");
        let os = crate::os_service::Os::current();
        if os == crate::os_service::Os::Windows
            && crate::os_service::runner_service::installed(os, &name)
        {
            out.push(check(
                label,
                Status::Ok,
                "not checked: the runner runs as an OS service, which owns its key",
            ));
            continue;
        }
        match toml::from_str::<BrokerFile>(&text) {
            Ok(BrokerFile {
                address,
                fingerprint: Some(fp),
            }) => out.push(reach(label, &dir.join(KEY_FILE), &address, &fp).await),
            _ => out.push(check(
                label,
                Status::Fail,
                format!("{BROKER_FILE} is unreadable"),
            )),
        }
    }
    let db = layout.root.join("hub.db");
    if !db.exists() {
        return;
    }
    let links = match lr_store::SqliteHubStore::open(&db) {
        Ok(store) => store.brokers().await.unwrap_or_default(),
        Err(e) => {
            out.push(check("hub.db", Status::Fail, e.to_string()));
            return;
        }
    };
    for link in links {
        let label = format!("broker {}", link.name);
        let key = layout.root.join(KEY_FILE);
        out.push(reach(label, &key, &link.address, &link.fingerprint).await);
    }
}

/// One warning per broker whose registered runners run another version than `mine` (or an
/// unknown one); nothing when all agree.
pub fn runner_version_checks(
    per: &[(String, Vec<lr_proto::RunnerInfo>)],
    mine: &str,
) -> Vec<Check> {
    per.iter()
        .filter_map(|(broker, runners)| {
            let off: Vec<String> = runners
                .iter()
                .filter(|r| !crate::commands::read_cmd::is_unmanaged(r))
                .filter(|r| r.caps.version.as_deref() != Some(mine))
                .map(|r| {
                    format!(
                        "{} ({})",
                        r.name,
                        r.caps.version.as_deref().unwrap_or("unknown")
                    )
                })
                .collect();
            (!off.is_empty()).then(|| {
                check(
                    format!("broker {broker} runners"),
                    Status::Warn,
                    format!(
                        "runners not on version {mine}: {}; run `localrunner upgrade` on their machines",
                        off.join(", ")
                    ),
                )
            })
        })
        .collect()
}

/// One warning per runner that a broker lists with declared programs it did not find, for the
/// runners of other machines too; a runner named in `own` is left out, its `runner.toml` is
/// checked by `runners`. The runner stays online and keeps taking the orders it fits.
pub fn runner_program_checks(
    per: &[(String, Vec<lr_proto::RunnerInfo>)],
    own: &[String],
) -> Vec<Check> {
    per.iter()
        .flat_map(|(broker, runners)| {
            runners
                .iter()
                .filter(|r| !r.caps.programs_missing.is_empty())
                .filter(|r| {
                    !own.iter()
                        .any(|n| crate::commands::upgrade_pool::is_own_name(&r.name, n))
                })
                .map(move |r| {
                    check(
                        format!("broker {broker} runner {}", r.name),
                        Status::Warn,
                        crate::commands::read_cmd::missing_programs_text(&r.caps.programs_missing),
                    )
                })
        })
        .collect()
}

/// One warning per joined runner that its broker does not serve, with the reason the broker gives:
/// it is offline though it may be running, because the broker refuses it.
pub fn refused_runner_checks(per: &[(String, Vec<lr_proto::RunnerInfo>)]) -> Vec<Check> {
    per.iter()
        .flat_map(|(broker, runners)| {
            runners
                .iter()
                .filter(|r| !r.online && !r.unmet.is_empty())
                .map(move |r| {
                    check(
                        format!("broker {broker} runner {}", r.name),
                        Status::Warn,
                        r.unmet.join("; "),
                    )
                })
        })
        .collect()
}

fn floor_setting(floor: u64, own: Option<&lr_runner::RunnerSettings>) -> String {
    if let Some(s) = own {
        if s.accept_min_free_disk_mb == Some(floor) {
            return format!("min_free_disk_mb {floor}");
        }
        if s.cache_min_free_gb.map(|gb| gb.saturating_mul(1024)) == Some(floor) {
            return format!("[cache] min_free_gb ({floor} MB)");
        }
    }
    format!("the free disk floor {floor} MB (min_free_disk_mb or [cache] min_free_gb)")
}

/// What `doctor` says about the free disk of a runner: it takes no orders below its floor
/// (`[accept] min_free_disk_mb` or `[cache] min_free_gb`, the larger), and a warning comes
/// before that, at twice the floor (at 2 GB when none is set). `own` is the `runner.toml` of a
/// runner of this installation.
pub fn disk_note(
    free_mb: u64,
    floor_mb: Option<u64>,
    own: Option<&lr_runner::RunnerSettings>,
) -> Option<String> {
    match floor_mb {
        Some(floor) if free_mb < floor => Some(format!(
            "{free_mb} MB free, below {}: takes no orders; clear it with: localrunner runner cache clean",
            floor_setting(floor, own)
        )),
        Some(floor) if free_mb < floor.saturating_mul(2) => Some(format!(
            "{free_mb} MB free, close to {}: clear it with: localrunner runner cache clean",
            floor_setting(floor, own)
        )),
        None if free_mb < 2048 => Some(format!(
            "{free_mb} MB free and no [accept] min_free_disk_mb: jobs fail when the disk is full; set it and clear the cache with: localrunner runner cache clean"
        )),
        _ => None,
    }
}

/// What `doctor` and a runner start say when the cache limit `max_mb` is more than the cache
/// disk can hold: its free space `free_mb` and the `used_mb` of cache already on it. A free
/// space of 0 counts as not measured.
pub fn cache_fit_note(free_mb: u64, used_mb: u64, max_mb: u64) -> Option<String> {
    let sum = free_mb.saturating_add(used_mb);
    (free_mb != 0 && max_mb > sum).then(|| {
        format!(
            "max_size_gb {} does not fit on the cache disk: {free_mb} MB free and {used_mb} MB of cache make {sum} MB; lower it: localrunner config set runner:<name> cache.max_size_gb <GB>, or set cache.min_free_gb",
            max_mb / 1024
        )
    })
}

/// The disk warnings of the runners in `per`; `own` holds the settings of the runners of this
/// installation by name.
pub fn runner_disk_checks(
    per: &[(String, Vec<lr_proto::RunnerInfo>)],
    own: &[(String, lr_runner::RunnerSettings)],
) -> Vec<Check> {
    per.iter()
        .flat_map(|(broker, runners)| {
            runners
                .iter()
                .filter(|r| r.online && !crate::commands::read_cmd::is_unmanaged(r))
                .flat_map(move |r| {
                    let mine = own
                        .iter()
                        .find(|(n, _)| crate::commands::upgrade_pool::is_own_name(&r.name, n))
                        .map(|(_, s)| s);
                    let disk = disk_note(r.caps.disk_mb, r.caps.accept_min_free_disk_mb, mine)
                        .map(|note| ("disk", note));
                    let cache = r
                        .caps
                        .cache_used_mb
                        .zip(r.caps.cache_max_mb)
                        .and_then(|(used, max)| {
                            cache_fit_note(
                                r.caps.cache_free_mb.unwrap_or(r.caps.disk_mb),
                                used,
                                max,
                            )
                        })
                        .map(|note| ("cache", note));
                    disk.into_iter().chain(cache).map(move |(what, note)| {
                        check(
                            format!("broker {broker} runner {} {what}", r.name),
                            Status::Warn,
                            note,
                        )
                    })
                })
        })
        .collect()
}

fn own_runner_settings(layout: &Layout) -> Vec<(String, lr_runner::RunnerSettings)> {
    let host = crate::host::resources();
    layout
        .runner_names()
        .into_iter()
        .filter_map(|name| {
            let text = crate::runner_file::text_in_use(layout, &name).ok()?;
            let dir = layout.runner_dir(&name);
            let cfg = RunnerConfig::parse(&text, Some(&name), &name, dir, host).ok()?;
            Some((name, cfg.settings))
        })
        .collect()
}

/// A copy of `localrunner` the hooks call that belongs to the owner of the hook files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnersCopy {
    /// Its bytes are those of the binary the hooks are to call.
    Identical,
    /// The version it reports.
    Version(String),
    /// Its version cannot be told; why.
    Unread(String),
}

/// What `doctor` needs to know about the machine to judge the hook files of unmanaged runners.
pub trait HookFacts {
    /// The OS whose hook file names apply.
    fn os(&self) -> Os;
    /// The time now.
    fn now(&self) -> Timestamp;
    /// The binary the hooks are to call.
    fn exe(&self) -> PathBuf;
    /// The directory flags hooks of this installation need.
    fn flags(&self) -> HookFlags;
    /// The user that owns the hook files of the runner directory `dir`, when it is not the
    /// user of this process; `hooks_exe` is the binary the hooks call.
    fn other_owner(&self, dir: &Path, hooks_exe: Option<&Path>) -> Option<OtherOwner> {
        let _ = (dir, hooks_exe);
        None
    }
    /// The binary `copy` that the hooks of the runner directory `dir` call, when it belongs to the
    /// user other than this one who owns those hook files.
    fn owners_copy(&self, dir: &Path, copy: &Path) -> Option<OwnersCopy> {
        let _ = (dir, copy);
        None
    }
    /// Whether this process has administrator rights.
    fn elevated(&self) -> bool {
        false
    }
    /// The bytes of the hook file `path`.
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>>;
    /// Whether `<dir>/.env` sets both hook variables.
    fn env_sets_both_hooks(&self, dir: &Path) -> bool;
    /// The non-empty lines of the hook log `path`, oldest first; none when the file is missing,
    /// an error when it cannot be read. This machine leaves the wait lines out and keeps the
    /// last mebibyte of the others.
    fn log_lines(&self, path: &Path) -> std::io::Result<Vec<String>>;
}

/// The facts of this machine.
#[derive(Debug, Clone, Default)]
pub struct HostHookFacts {
    /// The directory flags hooks of the checked installation need.
    pub flags: HookFlags,
}

impl HookFacts for HostHookFacts {
    fn os(&self) -> Os {
        Os::current()
    }
    fn now(&self) -> Timestamp {
        lr_exec::SystemClock.now()
    }
    fn exe(&self) -> PathBuf {
        std::env::current_exe().unwrap_or_default()
    }
    fn flags(&self) -> HookFlags {
        self.flags.clone()
    }
    fn elevated(&self) -> bool {
        crate::host::is_elevated()
    }
    fn other_owner(&self, dir: &Path, hooks_exe: Option<&Path>) -> Option<OtherOwner> {
        crate::unmanaged_hooks::other_owner(dir, &self.exe(), hooks_exe)
    }
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn env_sets_both_hooks(&self, dir: &Path) -> bool {
        crate::unmanaged_hooks::env_sets_both_hooks(dir)
    }
    fn owners_copy(&self, dir: &Path, copy: &Path) -> Option<OwnersCopy> {
        let hook = crate::unmanaged_hooks::HookFiles::of(self.os(), dir).started;
        upgrade_copies::owners_copy(
            &upgrade_copies::OsMachine::default(),
            &hook,
            &self.exe(),
            copy,
            self.elevated(),
        )
    }
    fn log_lines(&self, path: &Path) -> std::io::Result<Vec<String>> {
        use std::io::BufRead;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut reader = std::io::BufReader::new(file);
        let mut kept = std::collections::VecDeque::new();
        let mut size = 0;
        let mut bytes = Vec::new();
        while reader.read_until(b'\n', &mut bytes)? > 0 {
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim_end_matches(['\r', '\n']);
            if !line.trim().is_empty() && !is_wait_line(line) {
                size += line.len();
                kept.push_back(line.to_string());
                while size > HOOK_LOG_BYTES {
                    size -= kept.pop_front().map_or(size, |old| old.len());
                }
            }
            bytes.clear();
        }
        Ok(kept.into())
    }
}

fn is_wait_line(line: &str) -> bool {
    use crate::commands::slot_cmd::{ENDED, GONE, WAITING};
    line.split_once(": ")
        .is_some_and(|(_, said)| [WAITING, ENDED, GONE].iter().any(|p| said.starts_with(p)))
}

const HOOK_LOG_BYTES: usize = 1024 * 1024;

const HOOK_LOG_WINDOW_MS: u64 = 24 * 3600 * 1000;

/// One check per unmanaged runner in `infos`: whether a hook has reached the broker, whether the
/// hook files and the `.env` lines are in place and the files are what this version writes (for
/// the runners of this machine), and whether
/// the hook log has failures of the last 24 hours (the hooks write nothing on a granted or
/// released slot, and lines of a job that waits for the pool , whose wait a release ended or that no
/// longer exists are not failures; the oldest failure, the cause, is quoted);
/// `ok` when all is in place.
pub fn unmanaged_checks(infos: &[lr_proto::RunnerInfo], facts: &dyn HookFacts) -> Vec<Check> {
    unmanaged_checks_of(infos, true, facts)
}

/// Whether each unmanaged runner of the broker of this machine that may be frozen can be, and
/// whether one is frozen while no slot is held.
pub fn freeze_checks(per: &[(String, Vec<lr_proto::RunnerInfo>)]) -> Vec<Check> {
    let Some((_, infos)) = per
        .iter()
        .find(|(broker, _)| broker == lr_hub::LOCAL_BROKER)
    else {
        return Vec::new();
    };
    let states = || {
        infos
            .iter()
            .filter(|r| crate::commands::read_cmd::is_unmanaged(r))
            .filter_map(|r| r.unmanaged.as_ref().map(|u| (r, u)))
    };
    let held = states().any(|(_, u)| u.state == UnmanagedState::Held);
    let on = "`localrunner unmanaged helper on`";
    states()
        .filter_map(|(r, u)| {
            let (status, detail) = match u.freeze? {
                FreezeState::NoHelper => (
                    Status::Warn,
                    format!("no helper can freeze this runner: none is connected to the broker, so it may take a job while another runner holds the slot; as the OS user the runner runs under: {on}"),
                ),
                FreezeState::NotFound => (
                    Status::Warn,
                    format!("no helper can freeze this runner: its Runner.Listener was not seen yet among the processes a helper may stop (the helper looks every 5 seconds, so a runner that just started is found shortly). Start the runner if it is stopped; when it runs under another OS user, run {on} as that user; when it runs in a container, register it again inside the container; `unmanaged add ... --no-freeze` leaves it alone"),
                ),
                FreezeState::Frozen if !held => (
                    Status::Warn,
                    format!("it is frozen although no slot is held: check again in a few seconds, then let it run with {on}, which starts the helper again"),
                ),
                FreezeState::LeftFrozen => (
                    Status::Warn,
                    format!("it may still be frozen, and then it takes no jobs: its helper went away without letting it run; as the OS user the runner runs under: {on}"),
                ),
                FreezeState::Frozen => (
                    Status::Ok,
                    "frozen while another runner holds the slot".to_string(),
                ),
                FreezeState::Ready => (
                    Status::Ok,
                    "frozen when another runner takes the slot".to_string(),
                ),
                FreezeState::Container => (
                    Status::Ok,
                    "not freezable: it runs in a container".to_string(),
                ),
                FreezeState::Off => (Status::Ok, "off (--no-freeze)".to_string()),
                FreezeState::NoDirectory | FreezeState::Unknown => return None,
            };
            Some(check(format!("freezing of runner {}", r.name), status, detail))
        })
        .collect()
}

/// The listeners a helper that does not run any more left frozen, from its record.
pub fn left_frozen_checks(files: &HelperFiles, table: &dyn ProcessTable) -> Vec<Check> {
    if files.runs() {
        return Vec::new();
    }
    let on = "`localrunner unmanaged helper on`";
    let left = match crate::actions_runner::record::read(&files.record()) {
        Ok(left) => left,
        Err(e) => {
            return vec![check(
                "freezing of runners",
                Status::Warn,
                format!("the record of the frozen listeners cannot be read, a runner may be left frozen: {e}; {on} says why it is not freezing"),
            )]
        }
    };
    left.into_iter()
        .filter(|f| {
            matches!(
                table.state(f.pid, f.start),
                RunState::Suspended | RunState::Unknown
            )
        })
        .map(|f| {
            check(
                format!("freezing of runner {}", f.runner),
                Status::Warn,
                format!(
                    "its listener (pid {}) is left frozen since {} and no helper runs to let it go, so it takes no jobs: run {on}, or `localrunner unmanaged helper off` to let it go without a helper",
                    f.pid,
                    crate::commands::timefmt::format_time(f.since)
                ),
            )
        })
        .collect()
}

/// [`unmanaged_checks`] over the runners of every broker in `per`: the hook files and the hook
/// log are looked at only for the runners of the broker of this machine, never for a runner a
/// remote broker reports in its own zone `local`.
pub fn unmanaged_checks_in(
    per: &[(String, Vec<lr_proto::RunnerInfo>)],
    facts: &dyn HookFacts,
) -> Vec<Check> {
    per.iter()
        .flat_map(|(broker, infos)| {
            unmanaged_checks_of(infos, broker == lr_hub::LOCAL_BROKER, facts)
        })
        .collect()
}

fn unmanaged_checks_of(
    infos: &[lr_proto::RunnerInfo],
    broker_here: bool,
    facts: &dyn HookFacts,
) -> Vec<Check> {
    let mut out = Vec::new();
    for r in infos {
        let Some(u) = r
            .unmanaged
            .as_ref()
            .filter(|_| crate::commands::read_cmd::is_unmanaged(r))
        else {
            continue;
        };
        let label = format!("unmanaged runner {}", r.name);
        let here = broker_here && r.zone.is_none_or(|z| z == lr_core::Zone::Local);
        let os = facts.os();
        let review = u.dir.as_deref().filter(|_| here).map(|dir| {
            let read = |path: &Path| facts.read(path);
            let dir = Path::new(dir);
            review_hooks(os, dir, &facts.exe(), &r.name, &facts.flags(), &read)
        });
        let other = u.dir.as_deref().filter(|_| here).and_then(|dir| {
            let hooks_exe = review.as_ref().and_then(|v| hooks_binary(&v.state));
            facts.other_owner(Path::new(dir), hooks_exe)
        });
        let exe = match here {
            true => facts.exe(),
            false => PathBuf::from("localrunner"),
        };
        let shown = u.dir.as_deref().unwrap_or("<dir>");
        let flags = facts.flags();
        let registration = Reviewed {
            name: &r.name,
            dir: shown,
            ttl_s: u.ttl_s,
            flags: &flags,
        };
        let (judged, reviewed) = match review {
            Some(review) => (judge(facts, &registration, review, &exe, other), true),
            None => {
                let settings = HookFlags::default();
                let fix = add_advice(os, &exe, &r.name, shown, u.ttl_s, &settings, None);
                let judged = Judged {
                    state: HookState::Current,
                    fix,
                    other,
                    copy: None,
                };
                (judged, false)
            }
        };
        let fix = judged.fix.clone();
        let mut found = Vec::new();
        if u.hooks_seen_at.is_none() {
            found.push(format!(
                "no hook has reached the broker yet; {}",
                if here {
                    for_the_owner(&fix, facts)
                } else {
                    fix.clone()
                }
            ));
        }
        if let (Some(dir), true) = (u.dir.as_deref(), reviewed) {
            found.extend(judged.copy.clone());
            found.extend(hook_findings(
                Path::new(dir),
                judged.state,
                &fix,
                judged.other.as_ref(),
                facts,
            ));
        }
        if found.is_empty() {
            let seen = u.hooks_seen_at.map_or(String::new(), |t| {
                format!("hooks seen {}, ", crate::commands::timefmt::format_time(t))
            });
            let files = if here {
                "hook files in place"
            } else {
                "local files not checked (runner is remote)"
            };
            out.push(check(label, Status::Ok, format!("{seen}{files}")));
        } else {
            out.extend(
                found
                    .into_iter()
                    .map(|d| check(label.clone(), Status::Warn, d)),
            );
        }
    }
    out
}

/// What the hooks of one registration are judged by, after the copy of their owner was looked at.
struct Judged {
    state: HookState,
    fix: String,
    other: Option<OtherOwner>,
    copy: Option<String>,
}

/// The registration whose hooks are reviewed, with what a command that writes them needs.
struct Reviewed<'a> {
    name: &'a str,
    dir: &'a str,
    ttl_s: u64,
    flags: &'a HookFlags,
}

/// The review of the hooks, where hooks that call their owner's own copy of `localrunner` are
/// reviewed against that copy; an older or unreadable copy is what is wrong with them.
fn judge(
    facts: &dyn HookFacts,
    r: &Reviewed<'_>,
    review: HookReview,
    exe: &Path,
    other: Option<OtherOwner>,
) -> Judged {
    let os = facts.os();
    let advice = |exe: &Path, other: Option<&OtherOwner>| {
        add_advice(os, exe, r.name, r.dir, r.ttl_s, &review.settings, other)
    };
    let dir = Path::new(r.dir);
    let owners = match (&other, hooks_binary(&review.state)) {
        (Some(o), Some(path)) => match &o.account {
            Account::Name(user) => facts
                .owners_copy(dir, path)
                .map(|found| (path.to_path_buf(), user.clone(), found)),
            Account::Uid(_) | Account::Unknown => None,
        },
        _ => None,
    };
    let Some((path, user, found)) = owners else {
        let fix = advice(exe, other.as_ref());
        return Judged {
            state: review.state,
            fix,
            other,
            copy: None,
        };
    };
    let as_user = |version: Option<String>| {
        upgrade_copies::Copy {
            path: path.clone(),
            keeper: upgrade_copies::Keeper::Runner(0),
            user: Some(user.clone()),
            version,
            unread: None,
            runners: Vec::new(),
            old_hooks: false,
        }
        .command(os, exe)
    };
    let current = env!("CARGO_PKG_VERSION");
    let called = format!(
        "the job hooks call {}, the copy of {user}, ",
        path.display()
    );
    let wrong = match &found {
        OwnersCopy::Version(v) if upgrade_copies::age(Some(v), current) == Age::Old => Some(
            format!("{called}which is version {v}, older than {current}; update it: {}", as_user(Some(v.clone()))),
        ),
        OwnersCopy::Unread(why) => Some(format!(
            "{called}whose version could not be read ({why}); check that {user} can run `{} --version`, or replace it: {}",
            path.display(),
            as_user(None)
        )),
        _ => None,
    };
    if wrong.is_some() {
        let fix = advice(exe, other.as_ref());
        return Judged {
            state: HookState::Current,
            fix,
            other,
            copy: wrong,
        };
    }
    let read = |p: &Path| facts.read(p);
    let state = review_hooks(os, dir, &path, r.name, r.flags, &read).state;
    let own = OtherOwner {
        copy: None,
        ..other.expect("a copy belongs to an owner")
    };
    Judged {
        state,
        fix: advice(&path, Some(&own)),
        other: Some(own),
        copy: None,
    }
}

/// `fix` with the words that an elevated prompt on Windows, where the owner of the files is not
/// looked up, must not be the one that runs it.
fn for_the_owner(fix: &str, facts: &dyn HookFacts) -> String {
    match fix.strip_prefix("run: ") {
        Some(command) if facts.os() == Os::Windows && facts.elevated() => {
            format!("run as the user who owns the runner directory: {command}")
        }
        _ => fix.to_string(),
    }
}

/// What is wrong with the hook files, the `.env` lines and the hook log of the runner in `dir`;
/// `state` is what the review of the hook files found and `fix` the command for it, run as
/// `other` when another user owns the files.
fn hook_findings(
    dir: &Path,
    state: HookState,
    fix: &str,
    other: Option<&OtherOwner>,
    facts: &dyn HookFacts,
) -> Vec<String> {
    let os = facts.os();
    let mut found = Vec::new();
    let files = crate::unmanaged_hooks::HookFiles::of(os, dir);
    let owned = for_the_owner(fix, facts);
    let unreadable = matches!(state, HookState::Unreadable(_));
    let mut missing: Vec<String> = Vec::new();
    let wrong = match state {
            HookState::Current => None,
            HookState::Missing(paths) => {
                missing.extend(paths.iter().map(|p| p.display().to_string()));
                None
            }
            HookState::Outdated(_) => Some(
                "the job hooks differ from what this version writes, so they keep the behavior of an earlier one;".to_string(),
            ),
            HookState::OtherBinary(exe) => {
                let goal = match other.is_some_and(|o| o.copy.is_some() || matches!(o.account, Account::Uid(_) | Account::Unknown)) {
                    true => "",
                    false => " to make them call this one",
                };
                Some(format!(
                    "the job hooks call another binary, {};{goal}",
                    exe.display()
                ))
            }
            HookState::NotGenerated(why) => {
                Some(format!("{why}; move it aside first, then"))
            }
            HookState::Unreadable(why) => Some(format!(
                "cannot read {why}; as the OS user that owns the files"
            )),
        };
    if let Some(wrong) = wrong {
        let fix = if unreadable { fix } else { &owned };
        found.push(format!("{wrong} {fix}"));
    }
    if !facts.env_sets_both_hooks(dir) {
        missing.push(format!("the hook lines of {}", dir.join(".env").display()));
    }
    if !missing.is_empty() {
        found.push(format!("missing {}; {owned}", missing.join(", ")));
    }
    let now = facts.now();
    match facts.log_lines(&files.log) {
        Err(e) => found.push(format!(
            "cannot read the hook log {}: {e}; check that the file can be read, or remove it",
            files.log.display()
        )),
        Ok(lines) => {
            let cause = lines.into_iter().find(|line| {
                !is_wait_line(line)
                    && crate::commands::timefmt::parse_time(line)
                        .is_some_and(|at| now.millis_since(at) < HOOK_LOG_WINDOW_MS)
            });
            if let Some(line) = cause {
                found.push(format!("the hook log {} says: {line}", files.log.display()));
            }
        }
    }
    found
}

/// The hook checks of the unmanaged runners stored in the `broker.db` of the broker of `layout`,
/// for a node whose hub does not answer. With administrator rights (`elevated`) on a node with a
/// broker service, the database of the service is checked too, also for an installation without a
/// role or with a broker of its own, and when there is nothing to check a line says why.
pub fn hub_silent_checks(
    layout: &Layout,
    services: &dyn NodeServices,
    facts: &dyn HookFacts,
    elevated: bool,
) -> Vec<Check> {
    let node = elevated && services.broker_installed();
    let own = hooks_root(layout, services);
    let service = node.then(|| services.broker_root());
    let mut out = Vec::new();
    if let Some(root) = &own {
        out.extend(database_checks(root, facts, facts.flags(), elevated));
    }
    if let Some(root) = &service {
        if own.as_ref() != Some(root) {
            let flags = HookFlags::default();
            out.extend(database_checks(root, facts, flags, elevated));
        }
        if out.is_empty() {
            let db = root.join("broker.db");
            let detail = match db.exists() {
                true => format!("none registered in {}", db.display()),
                false => format!("none to check: no broker.db in {}", root.display()),
            };
            out.push(check("unmanaged runners", Status::Ok, detail));
        }
    }
    out
}

/// The hook checks of the registrations of the `broker.db` in `root`; `flags` are the directory
/// flags of a runner whose hooks tell none.
fn database_checks(
    root: &Path,
    facts: &dyn HookFacts,
    flags: HookFlags,
    elevated: bool,
) -> Vec<Check> {
    let found = match from_db(root) {
        Ok(found) => found,
        Err(why) => {
            let next = match elevated {
                true => "check that file",
                false => {
                    "run `localrunner doctor` as an administrator (`localrunner doctor --elevate`)"
                }
            };
            return vec![check(
                "unmanaged runners",
                Status::Warn,
                format!("the job hooks of unmanaged runners were not checked ({why}); {next}"),
            )];
        }
    };
    let mut out = Vec::new();
    for r in found {
        let label = format!("unmanaged runner {}", r.name);
        let dir = Path::new(&r.dir);
        let read = |path: &Path| facts.read(path);
        let review = review_hooks(facts.os(), dir, &facts.exe(), &r.name, &flags, &read);
        let other = facts.other_owner(dir, hooks_binary(&review.state));
        let registration = Reviewed {
            name: &r.name,
            dir: &r.dir,
            ttl_s: r.ttl_s,
            flags: &flags,
        };
        let judged = judge(facts, &registration, review, &facts.exe(), other);
        let mut found: Vec<String> = judged.copy.into_iter().collect();
        found.extend(hook_findings(
            dir,
            judged.state,
            &judged.fix,
            judged.other.as_ref(),
            facts,
        ));
        if found.is_empty() {
            out.push(check(label, Status::Ok, "hook files in place"));
        } else {
            out.extend(
                found
                    .into_iter()
                    .map(|d| check(label.clone(), Status::Warn, d)),
            );
        }
    }
    out
}

fn hooks_binary(state: &HookState) -> Option<&Path> {
    match state {
        HookState::OtherBinary(exe) => Some(exe),
        _ => None,
    }
}

/// The checks of what the hub listed; `listed` is `None` when no hub answered and `Err` when
/// the hub did not list the runners. With administrator rights (`elevated`) the database of the
/// broker service is also checked when the hub lists no broker of this node, or when the listed
/// one is a broker of this installation beside the service.
pub async fn hub_runner_checks(
    layout: &Layout,
    services: &dyn NodeServices,
    facts: &dyn HookFacts,
    elevated: bool,
    listed: Option<Listing>,
) -> Vec<Check> {
    match listed {
        None => hub_silent_checks(layout, services, facts, elevated),
        Some(Err(why)) => {
            let mut found = hub_silent_checks(layout, services, facts, elevated);
            let lost = match found.is_empty() {
                true => "the job hooks of unmanaged runners were not checked: ",
                false => "",
            };
            found.push(check(
                "unmanaged runners",
                Status::Warn,
                format!("{lost}the hub did not list the runners ({why})"),
            ));
            found
        }
        Some(Ok((per, problems))) => {
            let here = per.iter().any(|(broker, _)| broker == lr_hub::LOCAL_BROKER);
            let mut out = runner_listing_checks(layout, per, &problems).await;
            if elevated && services.broker_installed() {
                if !here {
                    out.extend(hub_silent_checks(layout, services, facts, elevated));
                } else if !layout.broker_is_service_with(true) {
                    let root = services.broker_root();
                    let flags = HookFlags::default();
                    out.extend(database_checks(&root, facts, flags, elevated));
                }
            }
            out
        }
    }
}

/// The answer of the hub to the runners listing: the runners per broker and the problems of the
/// brokers it could not list.
pub type Listing = Result<(Vec<(String, Vec<lr_proto::RunnerInfo>)>, Vec<String>), String>;

/// What this machine knows about the unmanaged runners registered in its own broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalUnmanaged {
    /// There is no `broker.db` in the state directory of the broker.
    NoDb,
    /// The names stored in `broker.db`.
    Names(Vec<String>),
    /// `broker.db` exists and cannot be read; the cause.
    Unreadable(String),
}

/// Reads the names of the unmanaged runners stored in the `broker.db` of the state directory
/// `root`, telling a missing file from one that cannot be opened or read.
pub async fn unmanaged_names_in(root: &Path) -> LocalUnmanaged {
    let db = root.join("broker.db");
    if let Some(early) = broker_db_presence(std::fs::metadata(&db).map(|_| ()), &db) {
        return early;
    }
    match lr_store::SqliteBrokerStore::unmanaged_names_read_only(&db) {
        Ok(names) => LocalUnmanaged::Names(names),
        Err(e) => LocalUnmanaged::Unreadable(format!("{}: {e}", db.display())),
    }
}

/// What a look at `broker.db` already decides: `NoDb` for a missing file, `Unreadable` with the
/// cause for any other error; `None` when the file is there and is to be opened.
pub fn broker_db_presence(seen: std::io::Result<()>, db: &Path) -> Option<LocalUnmanaged> {
    match seen {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(LocalUnmanaged::NoDb),
        Err(e) => Some(LocalUnmanaged::Unreadable(format!("{}: {e}", db.display()))),
    }
}

fn problem_broker(problem: &str) -> Option<&str> {
    problem.strip_prefix("broker ")?.split(' ').next()
}

/// One warning per broker problem of the runners listing (a broker that cannot be reached). The
/// state of its unmanaged runners is unknown from here. For the broker of this machine
/// (`local`) the line also says what its `broker.db` holds, as `local` describes; every other
/// broker lives on another machine and its runners stay unknown.
pub fn unmanaged_unreachable_checks(problems: &[String], local: &LocalUnmanaged) -> Vec<Check> {
    problems
        .iter()
        .filter(|p| p.contains("unreachable"))
        .map(|p| {
            let which = if problem_broker(p) != Some(lr_hub::LOCAL_BROKER) {
                "which unmanaged runners are registered in it is unknown too: it runs on another machine".to_string()
            } else {
                match local {
                    LocalUnmanaged::NoDb => "which unmanaged runners are registered in it is unknown too: no broker.db in the state directory of this machine".to_string(),
                    LocalUnmanaged::Names(n) if n.is_empty() => "none registered in the broker.db of this machine".to_string(),
                    LocalUnmanaged::Names(n) => format!(
                        "registered in the broker.db of this machine: {}",
                        n.join(", ")
                    ),
                    LocalUnmanaged::Unreadable(why) => format!(
                        "which unmanaged runners are registered in it is unknown too: broker.db cannot be read ({why})"
                    ),
                }
            };
            check(
                "unmanaged runners",
                Status::Warn,
                format!(
                    "{p}; this machine cannot reach that broker, so the state of its unmanaged runners is unknown ({which}); check the broker, or run `localrunner doctor` on its machine"
                ),
            )
        })
        .collect()
}

/// [`unmanaged_unreachable_checks`] with the `broker.db` of the broker of `layout`: the
/// service's state directory when the broker runs as the OS service.
pub async fn unmanaged_unreachable_for(layout: &Layout, problems: &[String]) -> Vec<Check> {
    if !problems.iter().any(|p| p.contains("unreachable")) {
        return Vec::new();
    }
    unmanaged_unreachable_checks(problems, &unmanaged_names_in(&broker_root(layout)).await)
}

/// The state directory of the broker of `layout`: the service's when the broker runs as the OS
/// service.
pub fn broker_root(layout: &Layout) -> PathBuf {
    match layout.broker_is_service() {
        true => crate::paths::service_root(),
        false => layout.root.clone(),
    }
}

async fn runner_versions(layout: &Layout, elevated: bool, out: &mut Vec<Check>) {
    let flags = match hooks_root(layout, &HostServices) {
        Some(_) => HookFlags::of_layout(layout, layout.default_root().as_deref()),
        None => HookFlags::default(),
    };
    let listed = match crate::commands::jobs::hub(layout).await {
        Ok(client) => {
            let listed = crate::commands::read_cmd::fetch_runners(&client, None).await;
            client.close().await;
            Some(listed)
        }
        Err(_) => None,
    };
    let facts = HostHookFacts { flags };
    out.extend(hub_runner_checks(layout, &HostServices, &facts, elevated, listed).await);
}

/// The checks of the runners listing of the hub (`per` runners of the reachable brokers,
/// `problems` of the others), in the order `doctor` prints them.
pub async fn runner_listing_checks(
    layout: &Layout,
    per: Vec<(String, Vec<lr_proto::RunnerInfo>)>,
    problems: &[String],
) -> Vec<Check> {
    let mut out = unmanaged_unreachable_for(layout, problems).await;
    out.extend(runner_version_checks(&per, env!("CARGO_PKG_VERSION")));
    out.extend(refused_runner_checks(&per));
    out.extend(runner_program_checks(&per, &layout.runner_names()));
    out.extend(runner_disk_checks(&per, &own_runner_settings(layout)));
    let flags = HookFlags::of_layout(layout, layout.default_root().as_deref());
    out.extend(unmanaged_checks_in(&per, &HostHookFacts { flags }));
    out.extend(freeze_checks(&per));
    out
}

/// Runs every check of this node.
pub async fn checks(layout: &Layout) -> Vec<Check> {
    checks_with(layout, crate::host::is_elevated()).await
}

/// Runs every check of this node for a process whose rights are `elevated`.
pub async fn checks_with(layout: &Layout, elevated: bool) -> Vec<Check> {
    let mut out = Vec::new();
    basics(layout, elevated, &mut out);
    out.extend(service_binary_check(layout));
    policy(layout, &mut out).await;
    out.extend(runner_checks(layout, &HostServices).await);
    out.extend(same_user_checks(layout, &HostServices));
    autostart(layout, &mut out);
    brokers(layout, &mut out).await;
    runner_versions(layout, elevated, &mut out).await;
    out.extend(left_frozen_checks(
        &HelperFiles::of(layout),
        &OsProcessTable,
    ));
    out.extend(crate::link_report::checks(layout).await);
    hub_values(layout, &mut out);
    for line in crate::config_drift::lines(layout).await {
        out.push(check(
            "runner settings file".to_string(),
            Status::Warn,
            line,
        ));
    }
    out
}

fn hub_values(layout: &Layout, out: &mut Vec<Check>) {
    let dir = match crate::layer_store::profiles_dir(layout) {
        Ok(dir) => dir,
        Err(e) => return out.push(check("hub values", Status::Warn, e)),
    };
    let here = std::env::current_dir().ok().map(|cwd| {
        let (project, root) = crate::facts::project_of(&cwd);
        let file = root.join(".localrunner").join("profiles.toml");
        let parsed = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| lr_core::parse_profile_file(&text).ok());
        (project, parsed)
    });
    let known = here.as_ref().and_then(|(project, parsed)| {
        parsed.as_ref().map(|file| {
            let names: Vec<String> = file
                .profiles
                .iter()
                .map(|p| p.name.clone())
                .chain(file.broken.iter().map(|b| b.name.clone()))
                .collect();
            (project.clone(), names)
        })
    });
    let current = known.as_ref().map(|(p, n)| (p.as_str(), n.as_slice()));
    for line in crate::layer_store::findings(&dir, current) {
        out.push(check("hub values", Status::Warn, line));
    }
}

/// The report of `doctor`: a marked line per check, then the counts.
pub fn report_lines(all: &[Check], out: &Out) -> Vec<String> {
    let mut report = Report::new();
    for c in all {
        let level = match c.status {
            Status::Ok => Level::Ok,
            Status::Warn => Level::Warn,
            Status::Fail => Level::Fail,
        };
        report.line(level, format!("{}: {}", c.name, c.detail));
    }
    report.lines(out)
}

/// `doctor [--json]`: exit code 1 when a check failed. Run by root on the state directory of
/// another user, it checks the installation as that user sees it.
pub async fn run(layout: &Layout, json: bool) -> Result<i32, String> {
    let layout = layout.of_owner(crate::paths::installation_owner(&layout.root));
    let all = checks(&layout).await;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?
        );
    } else {
        for line in report_lines(&all, &Out::detect()) {
            println!("{line}");
        }
    }
    Ok(i32::from(all.iter().any(|c| c.status == Status::Fail)))
}

use super::change::{needs_rights, write, Change};
use super::elevate::{command_words, rerun_elevated, Elevator};
use super::target::Target;
use crate::commands::down_cmd::{self, Target as Role};
use crate::commands::logging_cmd::{self, Reload};
use crate::commands::reload_cmd::{self, Outcome};
use crate::commands::up_cmd;
use crate::os_service::{runner_service, state, Os};
use crate::paths::Layout;
use async_trait::async_trait;
use lr_abstractions::Clock;
use std::io::Write;
use std::path::Path;

/// The kind of a [`Target`], without the runner name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// `policy.toml`.
    Broker,
    /// `hub-policy.toml`.
    Hub,
    /// A `runner.toml`.
    Runner,
    /// `logging.toml`.
    Logging,
}

impl TargetKind {
    /// The kind of `target`.
    pub fn of(target: &Target) -> TargetKind {
        match target {
            Target::Broker => TargetKind::Broker,
            Target::Hub => TargetKind::Hub,
            Target::Runner(_) | Target::RunnerTemplate => TargetKind::Runner,
            Target::Logging => TargetKind::Logging,
        }
    }
}

/// Keys a running role does not take on reload: the kind of file, the dotted key (a table
/// covers every key under it) and why the change waits for the next start.
pub const RESTART_ONLY: &[(TargetKind, &str, &str)] = &[(
    TargetKind::Runner,
    "allow_elevated",
    "a runner checks it only when it starts",
)];

/// How [`run_change`] runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyOpts {
    /// Print the change and write nothing.
    pub dry_run: bool,
    /// Restart the role whose changed key applies only at its next start.
    pub restart: bool,
    /// This process is the elevated re-run: the diff is not shown again and it never elevates.
    pub elevated_child: bool,
    /// The arguments of the elevated re-run after the program, without the child marker.
    pub args: Vec<String>,
    /// The dotted keys the command edits; a restart-only key among them counts even when the
    /// file already had the value.
    pub keys: Vec<String>,
    /// In the elevated child: the SHA-256 of the file text the parent computed its diff from;
    /// the child writes nothing when the file no longer has it.
    pub expected_before: Option<String>,
}

/// The roles a change reaches and the file system it is written to.
#[async_trait(?Send)]
pub trait RoleControl {
    /// True when writing `path` needs administrator or root rights.
    fn needs_rights(&self, path: &Path) -> bool;
    /// The clock that names the backup.
    fn clock(&self) -> &dyn Clock;
    /// Makes `role` reread the file of `target`.
    async fn reload(
        &self,
        layout: &Layout,
        target: &Target,
        role: &Role,
    ) -> Result<Outcome, String>;
    /// The command a user runs to restart `role`.
    fn restart_command(&self, layout: &Layout, role: &Role) -> String;
    /// Restarts `role`; a warning goes to `err`.
    async fn restart(&self, layout: &Layout, role: &Role, err: &mut dyn Write) -> RestartOutcome;
    /// True when the broker of `layout` runs as the OS service, which reads the files of the
    /// service directory, not those of a user layout.
    fn broker_is_service(&self, layout: &Layout) -> bool;
}

/// The roles of this machine: the reload channels of the roles, the OS service manager for a
/// role that runs as a service, `down` and a start of that one role for a user process.
pub struct LiveRoles;

/// How a role is restarted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartPlan {
    /// The role is an OS service: this command of the service manager restarts it.
    Service(String),
    /// The role is a user process: `down` of these names, then a start with these arguments
    /// (without the directories).
    Process {
        /// The role stopped, typed: a runner named `runner`, `hub` or `broker` is that runner.
        stop: Role,
        /// The arguments that start this one role again.
        start: Vec<String>,
    },
}

/// The restart of `role`: `service` is the service manager's restart command when the role
/// runs as an OS service; otherwise the role is stopped and started by its own name, a runner
/// with `config`, the file it was started with. A runner with `config` was started by hand even
/// when its service is installed: the service starts it without `--config`, so a restart of the
/// service would lose the file.
pub fn restart_plan(role: &Role, service: Option<String>, config: Option<&Path>) -> RestartPlan {
    if let Some(line) = service.filter(|_| config.is_none()) {
        return RestartPlan::Service(line);
    }
    let start: Vec<String> = match role {
        Role::Broker => vec!["broker".into(), "run".into()],
        Role::Hub => vec!["hub".into(), "run".into()],
        Role::Runner(name) => vec!["runner".into(), "run".into(), "--name".into(), name.clone()],
    };
    let config = config
        .into_iter()
        .flat_map(|p| ["--config".to_string(), p.display().to_string()]);
    RestartPlan::Process {
        stop: role.clone(),
        start: start
            .into_iter()
            .chain(config)
            .chain(std::iter::once("--background".to_string()))
            .collect(),
    }
}

/// `--state-dir` and `--config-dir` of `layout` when they differ from the defaults.
pub fn explicit_dirs(layout: &Layout) -> Vec<String> {
    let default = crate::paths::default_root();
    let mut out = Vec::new();
    if default.as_ref() != Some(&layout.root) || layout.config != layout.root {
        out.extend(["--state-dir".to_string(), layout.root.display().to_string()]);
    }
    if layout.config != layout.root {
        out.extend([
            "--config-dir".to_string(),
            layout.config.display().to_string(),
        ]);
    }
    out
}

/// The command a user types for `plan`, every word quoted for the shell of `os` when needed.
pub fn restart_line(os: Os, layout: &Layout, plan: &RestartPlan) -> String {
    match plan {
        RestartPlan::Service(line) => line.clone(),
        RestartPlan::Process { stop, start } => {
            let dirs = explicit_dirs(layout);
            let program = std::iter::once("localrunner".to_string());
            let down: Vec<String> = program
                .clone()
                .chain(dirs.iter().cloned())
                .chain(std::iter::once("down".to_string()))
                .chain(std::iter::once(role_name(stop)))
                .chain(std::iter::once("--wait".to_string()))
                .collect();
            let up: Vec<String> = program
                .chain(dirs.iter().cloned())
                .chain(start.iter().cloned())
                .collect();
            format!("{}; {}", command_words(os, &down), command_words(os, &up))
        }
    }
}

fn service_of(layout: &Layout, role: &Role) -> Option<String> {
    let os = Os::current();
    match role {
        Role::Broker if layout.broker_is_service() => Some(state::restart_command(os)),
        Role::Runner(name) if runner_service::installed(os, name) => Some(
            state::named_restart_command(os, &runner_service::service_name(os, name)),
        ),
        _ => None,
    }
}

fn live_plan(layout: &Layout, role: &Role) -> RestartPlan {
    let config = match role {
        Role::Runner(name) => crate::runner_file::started_with(layout, name)
            .ok()
            .flatten(),
        _ => None,
    };
    restart_plan(role, service_of(layout, role), config.as_deref())
}

fn run_shell_line(line: &str) -> Result<i32, String> {
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        (
            "powershell.exe",
            vec!["-NoProfile", "-NonInteractive", "-Command", line],
        )
    } else {
        ("sh", vec!["-c", line])
    };
    let path = crate::os_service::programs::program_path(program)?;
    let _pause = crate::commands::slow::pause();
    let status = std::process::Command::new(path)
        .args(args)
        .status()
        .map_err(|e| format!("cannot run {line}: {e}"))?;
    status
        .code()
        .ok_or_else(|| format!("{line} was stopped by a signal"))
}

fn from_logging(answer: Reload) -> Outcome {
    match answer {
        Reload::NotRunning => Outcome::NotRunning,
        Reload::Reloaded => Outcome::Reloaded {
            restart_required: Vec::new(),
        },
        Reload::Refused(why) => Outcome::Refused(why),
    }
}

#[async_trait(?Send)]
impl RoleControl for LiveRoles {
    fn needs_rights(&self, path: &Path) -> bool {
        needs_rights(path)
    }

    fn clock(&self) -> &dyn Clock {
        &lr_exec::SystemClock
    }

    async fn reload(
        &self,
        layout: &Layout,
        target: &Target,
        role: &Role,
    ) -> Result<Outcome, String> {
        match target {
            Target::Logging => logging_cmd::reload_one(layout, role)
                .await
                .map(from_logging),
            _ => reload_cmd::reload_one(layout, role).await,
        }
    }

    fn restart_command(&self, layout: &Layout, role: &Role) -> String {
        restart_line(Os::current(), layout, &live_plan(layout, role))
    }

    fn broker_is_service(&self, layout: &Layout) -> bool {
        layout.broker_is_service()
    }

    async fn restart(&self, layout: &Layout, role: &Role, err: &mut dyn Write) -> RestartOutcome {
        match live_plan(layout, role) {
            RestartPlan::Service(line) => {
                restart_service(&LiveProcesses, layout, role, &line, up_cmd::STARTED_WITHIN).await
            }
            RestartPlan::Process { stop, start } => {
                restart_process(
                    &LiveProcesses,
                    layout,
                    &stop,
                    &start,
                    up_cmd::STARTED_WITHIN,
                    err,
                )
                .await
            }
        }
    }
}

/// What a restart came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    /// The role was started again and answers on its channel.
    Restarted,
    /// The role was started again but did not answer within the wait.
    NotAnswering,
    /// The service manager restarted the service but the role did not answer within the wait.
    ServiceNotAnswering,
    /// The start was refused before anything was stopped, with `up`'s reason.
    Refused(String),
    /// Stopping or starting failed.
    Failed(String),
}

/// Stopping, starting and probing one role that runs as a user process.
#[async_trait(?Send)]
pub trait RoleProcesses {
    /// The check `up` makes before it starts `role`, on the file a restarted runner reads:
    /// `Ok(Some(risk))` warns, `Err` refuses.
    fn start_verdict(&self, layout: &Layout, role: &Role) -> Result<Option<String>, String>;
    /// Stops exactly `role` and waits until it has exited; the exit code of that stop.
    async fn stop(&self, layout: &Layout, role: &Role) -> Result<i32, String>;
    /// Starts the role with `argv` (without the directories) in the background.
    fn start(&self, layout: &Layout, argv: &[String]) -> Result<(), String>;
    /// Whether `role` answers on its channel.
    async fn answers(&self, layout: &Layout, role: &Role) -> bool;
    /// Runs the service manager's restart command `line`; its exit code.
    async fn run_service_restart(&self, line: &str) -> Result<i32, String>;
}

/// The processes of this machine: `up`'s same-user check and readiness probe, `down` of one
/// typed role, and a background start of this binary.
pub struct LiveProcesses;

#[async_trait(?Send)]
impl RoleProcesses for LiveProcesses {
    fn start_verdict(&self, layout: &Layout, role: &Role) -> Result<Option<String>, String> {
        match role {
            Role::Runner(name) => {
                let text = crate::runner_file::text_in_use(layout, name)?;
                let allowed = crate::runner_config::allows_same_user_as_broker(&text);
                crate::doctor::same_user_verdict(layout, allowed)
            }
            _ => Ok(None),
        }
    }

    async fn stop(&self, layout: &Layout, role: &Role) -> Result<i32, String> {
        down_cmd::stop_one(layout, role.clone(), down_cmd::DEFAULT_EXIT_WAIT).await
    }

    fn start(&self, layout: &Layout, argv: &[String]) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
        let argv: Vec<String> = argv.iter().cloned().chain(up_cmd::dirs(layout)).collect();
        up_cmd::starter(exe)(&argv)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn answers(&self, layout: &Layout, role: &Role) -> bool {
        up_cmd::role_answers(layout, role).await
    }

    async fn run_service_restart(&self, line: &str) -> Result<i32, String> {
        let line = line.to_string();
        tokio::task::spawn_blocking(move || run_shell_line(&line))
            .await
            .map_err(|e| e.to_string())?
    }
}

/// Restarts a role that runs as an OS service with the service manager's command `line`, then
/// waits as `up` does, at most `within`, until the role answers on its channel.
pub async fn restart_service(
    procs: &dyn RoleProcesses,
    layout: &Layout,
    role: &Role,
    line: &str,
    within: std::time::Duration,
) -> RestartOutcome {
    match procs.run_service_restart(line).await {
        Ok(0) => {}
        Ok(c) => return RestartOutcome::Failed(format!("exit code {c}")),
        Err(e) => return RestartOutcome::Failed(e),
    }
    let answered = up_cmd::poll_until(|| procs.answers(layout, role), |a: &bool| *a, within).await;
    match answered {
        true => RestartOutcome::Restarted,
        false => RestartOutcome::ServiceNotAnswering,
    }
}

/// Restarts one user-process role: `up`'s start check first (a refusal stops nothing), then a
/// stop of exactly that role, a start with `start`, and `up`'s wait of at most `within` for
/// the role to answer. A warning of the check goes to `err`.
pub async fn restart_process(
    procs: &dyn RoleProcesses,
    layout: &Layout,
    role: &Role,
    start: &[String],
    within: std::time::Duration,
    err: &mut dyn Write,
) -> RestartOutcome {
    match procs.start_verdict(layout, role) {
        Ok(None) => {}
        Ok(Some(risk)) => {
            let _ = writeln!(err, "warning: {risk}");
        }
        Err(refusal) => return RestartOutcome::Refused(refusal),
    }
    match procs.stop(layout, role).await {
        Ok(0) => {}
        Ok(c) => return RestartOutcome::Failed(format!("the stop ended with exit code {c}")),
        Err(e) => return RestartOutcome::Failed(e),
    }
    if let Err(e) = procs.start(layout, start) {
        return RestartOutcome::Failed(format!("cannot start it: {e}"));
    }
    let answered = up_cmd::poll_until(|| procs.answers(layout, role), |a: &bool| *a, within).await;
    match answered {
        true => RestartOutcome::Restarted,
        false => RestartOutcome::NotAnswering,
    }
}

fn role_of(target: &Target) -> Option<Role> {
    match target {
        Target::Broker => Some(Role::Broker),
        Target::Hub => Some(Role::Hub),
        Target::Runner(name) => Some(Role::Runner(name.clone())),
        Target::RunnerTemplate | Target::Logging => None,
    }
}

/// Which roles read the edited file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Readers {
    /// The roles that read `path` and are reloaded.
    pub reload: Vec<Role>,
    /// The roles the file belongs to: their restart-only keys and restart answers lead to a
    /// restart (none for `logging.toml`, which configures every role but belongs to none).
    pub own: Vec<Role>,
    /// Roles of the installation that do not read this file, with the reason.
    pub skipped: Vec<(Role, String)>,
}

/// The roles that read `path`, the file of `target`: the broker or the hub; for a runner and for
/// the template every runner of the installation that reads the same file (the template is
/// shared by every runner without an own copy); for `logging` every role of the installation except a broker
/// that runs as the OS service (`broker_service`) and reads the service's own file, unless
/// `layout` is the service's.
pub fn readers(layout: &Layout, target: &Target, path: &Path, broker_service: bool) -> Readers {
    match target {
        Target::Broker | Target::Hub => {
            let role = role_of(target).into_iter().collect::<Vec<_>>();
            Readers {
                reload: role.clone(),
                own: role,
                skipped: Vec::new(),
            }
        }
        Target::Runner(_) | Target::RunnerTemplate => {
            let mut runners: Vec<Role> = role_of(target).into_iter().collect();
            for other in layout.runner_names() {
                let reads = crate::runner_file::in_use(layout, &other)
                    .is_ok_and(|p| p.is_some_and(|p| crate::runner_file::same_file(&p, path)));
                if reads && !runners.contains(&Role::Runner(other.clone())) {
                    runners.push(Role::Runner(other));
                }
            }
            Readers {
                reload: runners.clone(),
                own: runners,
                skipped: Vec::new(),
            }
        }
        Target::Logging => {
            let mut readers = Readers::default();
            for role in down_cmd::down_targets(layout, &[]) {
                if role == Role::Broker && broker_service && !layout.is_service() {
                    readers.skipped.push((
                        role,
                        format!(
                            "it runs as the OS service and reads {}, not this file",
                            crate::paths::service_root().join("logging.toml").display()
                        ),
                    ));
                } else {
                    readers.reload.push(role);
                }
            }
            readers
        }
    }
}

fn role_name(role: &Role) -> String {
    match role {
        Role::Broker => "broker".into(),
        Role::Hub => "hub".into(),
        Role::Runner(name) => name.clone(),
    }
}

fn table(text: &str) -> Option<toml::Table> {
    text.parse::<toml::Table>().ok()
}

fn lookup<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let mut parts = key.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

fn touches(edited: &str, prefix: &str) -> bool {
    edited == prefix
        || edited.starts_with(&format!("{prefix}."))
        || prefix.starts_with(&format!("{edited}."))
}

/// The keys of [`RESTART_ONLY`] that the change touches: their value differs between the
/// text before and after, or one of `keys` lies in them. Each comes with its reason and the
/// value in the file after the change (`None`: absent).
pub fn restart_only_changes(
    target: &Target,
    change: &Change,
    keys: &[String],
) -> Vec<(&'static str, &'static str, Option<String>)> {
    let kind = TargetKind::of(target);
    let (before, after) = (table(&change.before), table(&change.after));
    RESTART_ONLY
        .iter()
        .filter(|(k, _, _)| *k == kind)
        .filter_map(|(_, key, reason)| {
            let old = before.as_ref().and_then(|t| lookup(t, key));
            let new = after.as_ref().and_then(|t| lookup(t, key));
            let differs = before.is_none() || after.is_none() || old != new;
            let edited = keys.iter().any(|k| touches(k, key));
            (differs || edited).then(|| (*key, *reason, new.map(ToString::to_string)))
        })
        .collect()
}

/// [`run_change_with`] on the roles of this machine, printing to stdout and stderr.
pub async fn run_change(
    layout: &Layout,
    target: &Target,
    change: Change,
    opts: ApplyOpts,
    elevator: &dyn Elevator,
) -> Result<i32, String> {
    let (mut out, mut err) = (
        crate::commands::slow::stdout(),
        crate::commands::slow::stderr(),
    );
    run_change_with(
        layout, target, change, opts, elevator, &LiveRoles, &mut out, &mut err,
    )
    .await
}

fn show(out: &mut dyn Write, change: &Change) {
    let _ = write!(out, "{}", change.diff());
    for w in &change.warnings {
        let _ = writeln!(out, "warning: {w}");
    }
    for key in &change.widens {
        let _ = writeln!(
            out,
            "widens privileges: {key} = true; the role allows more than before"
        );
    }
}

/// The exit code of an elevated child that wrote the file but whose reload or restart of the
/// broker failed; any other non-zero code of the child means nothing was written.
pub const EXIT_WRITTEN_STEP_FAILED: i32 = 75;

/// The exit code of an elevated child that wrote nothing because the file changed after the
/// parent showed its diff.
pub const EXIT_FILE_CHANGED: i32 = 76;

/// The hidden top-level flag that gives the elevated child the SHA-256 of the file text the
/// parent showed the diff for: `--expect-before=<hex>`.
pub const EXPECT_BEFORE: &str = "--expect-before";

/// Which roles a process reloads and restarts after the write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Every role: the process wrote the file with its own rights.
    All,
    /// Only the broker, whose admin channel has fixed names: the elevated child.
    Elevated,
    /// Every role but the broker, with the user's own layout: the parent after its elevated
    /// child succeeded.
    User,
}

impl Phase {
    /// Whether this phase reloads and restarts `role`.
    pub fn covers(self, role: &Role) -> bool {
        match self {
            Phase::All => true,
            Phase::Elevated => *role == Role::Broker,
            Phase::User => *role != Role::Broker,
        }
    }
}

fn runner_note(layout: &Layout, target: &Target, change: &Change) -> Option<String> {
    let name = match target {
        Target::Runner(name) => name,
        Target::RunnerTemplate => {
            return Some(
                "edits the template: every runner without an own copy reads it".to_string(),
            )
        }
        _ => return None,
    };
    let kept = match change.before == change.after {
        true => "; the template already has this value, the copy keeps it for this runner",
        false => "",
    };
    Some(match &change.copied_from {
        None => format!(
            "runner {name}: {}",
            crate::runner_file::describe(layout, name, &change.path)
        ),
        Some(template) => format!(
            "runner {name}: creates its own copy from the template {}; later edits of the template do not reach it{kept}",
            template.display()
        ),
    })
}

/// Applies a planned change. Outside the elevated child it prints the file and the diff, the
/// warnings and a `widens privileges` line per widening key, or `no change in <path>`;
/// `dry_run` stops there. A file that needs rights is written by the elevated re-run of the
/// command, which also reloads and restarts the broker; when it exits 0 this process reloads
/// and restarts the other roles ([`Phase::User`]), otherwise its exit code is returned and
/// nothing else happens. Without rights the file is written here and every role is handled.
/// After the write nothing aborts: every role's answer, the restart-only notes and the restart
/// commands are printed, and the exit code is 1 when a reload or a restart failed.
#[allow(clippy::too_many_arguments)]
pub async fn run_change_with(
    layout: &Layout,
    target: &Target,
    change: Change,
    opts: ApplyOpts,
    elevator: &dyn Elevator,
    roles: &dyn RoleControl,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    let noop = change.is_noop();
    let path = change.path.display().to_string();
    if !opts.elevated_child {
        let _ = writeln!(out, "file: {path}");
        if let Some(note) = runner_note(layout, target, &change) {
            let _ = writeln!(out, "{note}");
        }
        match noop {
            true => {
                let _ = writeln!(out, "no change in {path}");
            }
            false => show(out, &change),
        }
    }
    if opts.dry_run {
        let _ = writeln!(out, "dry run: nothing written");
        return Ok(0);
    }
    let changed = opts
        .expected_before
        .as_ref()
        .filter(|_| opts.elevated_child)
        .is_some_and(|hash| *hash != crate::runner_reload::hash_text(&change.before));
    if changed {
        let _ = writeln!(
            err,
            "{path} changed after its diff was shown: nothing written; run the command again to see the new diff"
        );
        return Ok(EXIT_FILE_CHANGED);
    }
    if !opts.elevated_child && roles.needs_rights(&change.path) {
        let _ = writeln!(
            out,
            "writing {path} needs administrator rights: running the command elevated"
        );
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
        let args: Vec<String> = std::iter::once(format!(
            "{EXPECT_BEFORE}={}",
            crate::runner_reload::hash_text(&change.before)
        ))
        .chain(opts.args.iter().cloned())
        .collect();
        let code = rerun_elevated(elevator, Os::current(), &exe, &args, err);
        if code != 0 && code != EXIT_WRITTEN_STEP_FAILED {
            return Ok(code);
        }
        let user = after_write(Phase::User, layout, target, &change, &opts, roles, out, err).await;
        return Ok(if code == 0 { user } else { 1 });
    }
    if !noop {
        let backup = write(&change, roles.clock())?;
        let _ = match backup == change.path {
            true => writeln!(out, "written: {path}"),
            false => writeln!(out, "written: {path} (backup: {})", backup.display()),
        };
    }
    if opts.elevated_child {
        let code = after_write(
            Phase::Elevated,
            layout,
            target,
            &change,
            &opts,
            roles,
            out,
            err,
        )
        .await;
        return Ok(if code == 0 {
            0
        } else {
            EXIT_WRITTEN_STEP_FAILED
        });
    }
    Ok(after_write(Phase::All, layout, target, &change, &opts, roles, out, err).await)
}

/// The reload and restart phase after the file is written: reloads the roles of `target` that
/// `phase` covers, prints each answer, the restart-only notes and the restart commands, and
/// restarts with `opts.restart`. Nothing aborts it; the result is 1 when anything failed.
#[allow(clippy::too_many_arguments)]
pub async fn after_write(
    phase: Phase,
    layout: &Layout,
    target: &Target,
    change: &Change,
    opts: &ApplyOpts,
    roles: &dyn RoleControl,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut code = 0;
    let mut to_restart: Vec<Role> = Vec::new();
    let found = readers(
        layout,
        target,
        &change.path,
        roles.broker_is_service(layout),
    );
    for (role, why) in found.skipped.iter().filter(|(r, _)| phase.covers(r)) {
        let _ = writeln!(out, "{}: not reloaded: {why}", role_name(role));
    }
    for role in found.reload.into_iter().filter(|r| phase.covers(r)) {
        let who = role_name(&role);
        match roles.reload(layout, target, &role).await {
            Ok(Outcome::NotRunning) => {
                let _ = writeln!(out, "{who}: not running");
            }
            Ok(Outcome::Reloaded { restart_required }) => {
                let _ = writeln!(out, "{who}: reloaded");
                for setting in &restart_required {
                    let _ = writeln!(out, "{who}: needs a restart: {setting}");
                }
                if !restart_required.is_empty() && found.own.contains(&role) {
                    to_restart.push(role);
                }
            }
            Ok(Outcome::Refused(why)) => {
                code = 1;
                let _ = writeln!(err, "{who}: {why}");
            }
            Err(e) => {
                code = 1;
                let _ = writeln!(err, "{who}: cannot reload: {e}");
            }
        }
    }
    let pending = restart_only_changes(target, change, &opts.keys);
    for role in found.own.into_iter().filter(|r| phase.covers(r)) {
        let name = role_name(&role);
        for (key, reason, value) in &pending {
            let value = match value {
                Some(v) => format!("{key} = {v}"),
                None => format!("{key} unset"),
            };
            let _ = writeln!(
                out,
                "{value}: it applies at the next start of {name}: {reason}"
            );
        }
        if !pending.is_empty() && !to_restart.contains(&role) {
            to_restart.push(role);
        }
    }
    for role in to_restart {
        let name = role_name(&role);
        let command = roles.restart_command(layout, &role);
        if !opts.restart {
            let _ = writeln!(
                out,
                "restart {name} to apply it (its connections drop): {command}"
            );
            continue;
        }
        let _ = writeln!(
            out,
            "restarting {name}: its connections drop and reconnect ({command})"
        );
        let outcome = roles.restart(layout, &role, err).await;
        let line = match outcome {
            RestartOutcome::Restarted => {
                let _ = writeln!(out, "{name}: restarted");
                continue;
            }
            RestartOutcome::NotAnswering => format!(
                "{name}: started but not answering within {} s; see logs/ in {}",
                up_cmd::STARTED_WITHIN.as_secs(),
                layout.root.display()
            ),
            RestartOutcome::ServiceNotAnswering => format!(
                "{name}: service restarted but not answering within {} s; check it: {command}",
                up_cmd::STARTED_WITHIN.as_secs()
            ),
            RestartOutcome::Refused(why) => format!("runner {name}: not started: {why}"),
            RestartOutcome::Failed(e) => {
                format!("{name}: cannot restart ({e}); run it by hand: {command}")
            }
        };
        code = 1;
        let _ = writeln!(err, "{line}");
    }
    code
}

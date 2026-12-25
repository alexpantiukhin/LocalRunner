//! `up [role]` (spec 11.1): starts the broker, the hub and the runners of this installation as
//! separate background processes. A role that answers on its local IPC already runs and is
//! not started again; the broker counts as running when its IPC or its admin channel answers,
//! which also finds a broker that runs as an OS service.

use super::service_cmd::chosen_roles;
use super::RoleArg;
use crate::init::NodeRole;
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use lr_abstractions::Dialer;
use lr_proto::IpcChannel;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// How long `up` waits for a started role to answer on its channel.
pub const STARTED_WITHIN: Duration = Duration::from_secs(15);

const POLL: Duration = Duration::from_millis(300);

/// The roles of this installation that answer on their local IPC.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningRoles {
    /// The hub of this OS user.
    pub hub: bool,
    /// The broker.
    pub broker: bool,
    /// Runners by name.
    pub runners: BTreeSet<String>,
}

async fn answers(address: &str, channel: IpcChannel) -> bool {
    match IpcClient::connect(address, channel).await {
        Ok(c) => {
            c.close().await;
            true
        }
        Err(_) => false,
    }
}

/// Whether a broker of `layout` answers: its IPC (a real connect, so a socket file left behind
/// does not count) or its admin channel.
pub async fn broker_answers(layout: &Layout) -> bool {
    if let Ok(servers) = crate::os_service::broker_servers() {
        let dialer = lr_net::IpcDialer::new(servers);
        if let Ok(t) = dialer.dial(&layout.broker_ipc(), None).await {
            t.close().await;
            return true;
        }
    }
    match IpcClient::connect_broker_admin(&layout.admin_ipc()).await {
        Ok(c) => {
            c.close().await;
            true
        }
        Err(_) => false,
    }
}

/// Whether `role` of `layout` answers on its local channel, as `up` checks it.
pub async fn role_answers(layout: &Layout, role: &super::down_cmd::Target) -> bool {
    use super::down_cmd::Target;
    if let Target::Broker = role {
        return broker_answers(layout).await;
    }
    let Ok(principal) = lr_net::current_os_principal() else {
        return false;
    };
    match role {
        Target::Hub => answers(&layout.hub_ipc(&principal), IpcChannel::Cli).await,
        Target::Runner(name) => {
            answers(
                &layout.runner_ipc(&principal, name),
                IpcChannel::RunnerControl,
            )
            .await
        }
        Target::Broker => false,
    }
}

/// Asks `probe` until `done` accepts its answer or `within` has passed, as `up` waits for the
/// roles it started; the last answer.
pub async fn poll_until<T, F, Fut>(mut probe: F, done: impl Fn(&T) -> bool, within: Duration) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let since = tokio::time::Instant::now();
    loop {
        let answer = probe().await;
        if done(&answer) || since.elapsed() >= within {
            return answer;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The same-user check `up` makes before it starts runner `name`: `Ok(Some(risk))` starts it
/// with a warning, `Err` refuses the start with the reason.
pub fn runner_start_verdict(layout: &Layout, name: &str) -> Result<Option<String>, String> {
    let allowed = crate::doctor::runner_allows_same_user(layout, name);
    crate::doctor::same_user_verdict(layout, allowed)
}

/// The warning for a start of runner `name` without the `--config` file it was last started
/// with, when it then reads another file; it names the command that keeps the file.
pub fn left_config_warning(layout: &Layout, name: &str) -> Option<String> {
    use crate::config_edit::{command_words, explicit_dirs, restart_plan, RestartPlan};
    let left = crate::runner_file::started_with(layout, name).ok()??;
    let now = crate::build::runner_config_path(layout, name, None);
    if now
        .as_ref()
        .is_some_and(|p| crate::runner_file::same_file(p, &left))
    {
        return None;
    }
    let reads = now.map_or("no runner.toml".to_string(), |p| p.display().to_string());
    let role = super::down_cmd::Target::Runner(name.to_string());
    let RestartPlan::Process { start, .. } = restart_plan(&role, None, Some(&left)) else {
        return None;
    };
    let words: Vec<String> = std::iter::once("localrunner".to_string())
        .chain(explicit_dirs(layout))
        .chain(start)
        .collect();
    Some(format!(
        "runner {name}: warning: it was last started with --config {}, and `up` starts it without: it reads {reads}; to keep that file, stop it and run: {}",
        left.display(),
        command_words(crate::os_service::Os::current(), &words)
    ))
}

/// Which roles of `layout` run now.
pub async fn running_roles(layout: &Layout) -> RunningRoles {
    let mut out = RunningRoles {
        broker: broker_answers(layout).await,
        ..RunningRoles::default()
    };
    let Ok(principal) = lr_net::current_os_principal() else {
        return out;
    };
    out.hub = answers(&layout.hub_ipc(&principal), IpcChannel::Cli).await;
    for name in layout.runner_names() {
        if answers(
            &layout.runner_ipc(&principal, &name),
            IpcChannel::RunnerControl,
        )
        .await
        {
            out.runners.insert(name);
        }
    }
    out
}

/// `--state-dir` (and `--config-dir` when it differs) of `layout`, as the started roles get them.
pub fn dirs(layout: &Layout) -> Vec<String> {
    let mut out = vec![
        "--state-dir".to_string(),
        layout.root.to_string_lossy().into_owned(),
    ];
    if layout.config != layout.root {
        out.extend([
            "--config-dir".to_string(),
            layout.config.to_string_lossy().into_owned(),
        ]);
    }
    out
}

/// The command lines (without the binary) that start the roles of `roles` that do not run:
/// the broker first, then the hub, then one process per runner of the installation (the default
/// runner when there is none yet).
pub fn up_plan(layout: &Layout, roles: &[NodeRole], running: &RunningRoles) -> Vec<Vec<String>> {
    let line = |words: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        v.push("--background".into());
        v.extend(dirs(layout));
        v
    };
    let mut out = Vec::new();
    if roles.contains(&NodeRole::Broker) && !running.broker {
        out.push(line(&["broker", "run"]));
    }
    if roles.contains(&NodeRole::Hub) && !running.hub {
        out.push(line(&["hub", "run"]));
    }
    if roles.contains(&NodeRole::Runner) {
        let names = layout.runner_names();
        if names.is_empty() && running.runners.is_empty() {
            out.push(line(&["runner", "run"]));
        }
        for n in names.iter().filter(|n| !running.runners.contains(*n)) {
            out.push(line(&["runner", "run", "--name", n]));
        }
    }
    out
}

#[cfg(windows)]
fn keep_std_handles_from_children() {
    use windows_sys::Win32::Foundation::{
        SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let handle = unsafe { GetStdHandle(id) };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

pub(crate) fn spawn(exe: &Path, args: &[String]) -> std::io::Result<u32> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env(
            crate::upgrade_lock::OWNER_ENV,
            std::process::id().to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    Ok(cmd.spawn()?.id())
}

async fn broker_ready(layout: &Layout, within: Duration) -> bool {
    let start = tokio::time::Instant::now();
    loop {
        if broker_answers(layout).await {
            return true;
        }
        if start.elapsed() >= within {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn planned_runner(layout: &Layout, argv: &[String]) -> String {
    match argv.iter().position(|a| a == "--name") {
        Some(i) => argv.get(i + 1).cloned().unwrap_or_default(),
        None => crate::roles::runner_base_name(layout, None, None),
    }
}

fn missing(plan: &[Vec<String>], now: &RunningRoles) -> Vec<String> {
    let mut out = Vec::new();
    for argv in plan {
        let ok = match argv.first().map(String::as_str) {
            Some("broker") => now.broker,
            Some("hub") => now.hub,
            _ => match argv.iter().position(|a| a == "--name") {
                Some(i) => argv.get(i + 1).is_some_and(|n| now.runners.contains(n)),
                None => !now.runners.is_empty(),
            },
        };
        if !ok {
            out.push(argv[..2].join(" "));
        }
    }
    out
}

/// The roles `up` may start: a broker installed as an OS service is left to the service
/// manager, so a stopped service never turns into a broker of the user's directory.
pub fn startable(roles: Vec<NodeRole>, broker_is_service: bool) -> Vec<NodeRole> {
    roles
        .into_iter()
        .filter(|r| !(broker_is_service && *r == NodeRole::Broker))
        .collect()
}

/// What `up` says about a broker that is an OS service: a running one is fine, a stopped one
/// is an error naming the service manager, since `up` never starts the service itself.
pub fn service_broker(running: bool) -> Result<&'static str, &'static str> {
    if running {
        Ok("broker: running as an OS service")
    } else {
        Err("broker: installed as an OS service and not running; `up` does not start it: start it with the OS service manager (`systemctl start al-localrunner-broker` on Linux, `Start-Service AlLocalRunnerBroker` on Windows, `launchctl kickstart system/com.al-localrunner.broker` on macOS)")
    }
}

/// How `up` starts a role: the command line without the binary; the pid on success.
pub type Spawn<'a> = &'a (dyn Fn(&[String]) -> std::io::Result<u32> + Sync);

async fn runner_services(layout: &Layout, answering: &RunningRoles) -> Vec<(String, Option<bool>)> {
    use crate::os_service::{runner_service, state::ask_manager, Os};
    let os = Os::current();
    let names: Vec<String> = layout
        .runner_names()
        .into_iter()
        .filter(|n| !answering.runners.contains(n))
        .collect();
    ask_manager(Vec::new(), move || {
        names
            .into_iter()
            .filter(|n| runner_service::installed(os, n))
            .map(|n| {
                let running = runner_service::running(os, &n);
                (n, running)
            })
            .collect()
    })
    .await
}

/// The line `up` prints for runner `name` that it leaves to its OS service, which runs or not
/// (`None`: unknown): a second copy as a user process would run the same runner twice.
pub fn service_runner_line(os: crate::os_service::Os, name: &str, running: Option<bool>) -> String {
    use crate::os_service::{runner_service, state::named_restart_command};
    let service = runner_service::service_name(os, name);
    match running {
        Some(true) => format!("runner {name}: runs as the OS service {service}"),
        _ => format!(
            "runner {name}: installed as the OS service {service}, which does not run; up does \
             not start a second copy, start the service as administrator: {}",
            named_restart_command(os, &service)
        ),
    }
}

/// What `up` starts: the roles and, when it names runners, only those of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The roles to start.
    pub roles: Vec<NodeRole>,
    /// Only these runners when the command named some; every runner of the role otherwise.
    pub runners: Option<BTreeSet<String>>,
}

/// The selection of `up names`, with the same names as `down`: `hub`, `broker`, `runner` (every
/// runner), a runner of this installation (also as `local:<name>`), and `all`. Without names the
/// roles `init` created. An unknown name is an error that lists the names of this installation.
pub fn selection(layout: &Layout, names: &[String]) -> Result<Selection, String> {
    if names.is_empty() {
        return Ok(Selection {
            roles: chosen_roles(layout, None)?,
            runners: None,
        });
    }
    let known = layout.runner_names();
    let mut roles: Vec<NodeRole> = Vec::new();
    let mut runners: BTreeSet<String> = BTreeSet::new();
    let mut every_runner = false;
    let mut unknown = Vec::new();
    let mut add = |role: NodeRole| {
        if !roles.contains(&role) {
            roles.push(role);
        }
    };
    for name in names {
        let bare = match name.strip_prefix("local:") {
            Some(rest) if !rest.is_empty() => rest,
            _ => name.as_str(),
        };
        match bare {
            "hub" => add(NodeRole::Hub),
            "broker" => add(NodeRole::Broker),
            "runner" => {
                add(NodeRole::Runner);
                every_runner = true;
            }
            "all" => {
                for role in NodeRole::ALL {
                    add(role);
                }
                every_runner = true;
            }
            n if known.iter().any(|k| k == n) => {
                add(NodeRole::Runner);
                runners.insert(n.to_string());
            }
            _ => unknown.push(name.as_str()),
        }
    }
    if !unknown.is_empty() {
        let mut available = vec![
            "hub".to_string(),
            "broker".to_string(),
            "runner".to_string(),
        ];
        available.extend(known);
        return Err(format!(
            "no role or runner with this name: {} (`localrunner runner add <name>` adds a runner); names of this installation: {}",
            unknown.join(", "),
            available.join(", ")
        ));
    }
    Ok(Selection {
        roles,
        runners: (!every_runner && !runners.is_empty()).then_some(runners),
    })
}

/// `up [names]`: [`up_selected`] that starts the roles as background processes of this binary
/// and waits for them at most 15 s.
pub async fn up(layout: &Layout, names: Vec<String>) -> Result<i32, String> {
    let start = |argv: &[String]| -> std::io::Result<u32> {
        let exe = std::env::current_exe()
            .map_err(|e| std::io::Error::new(e.kind(), format!("cannot find this binary: {e}")))?;
        #[cfg(windows)]
        keep_std_handles_from_children();
        spawn(&exe, argv)
    };
    up_selected(
        layout,
        || selection(layout, &names),
        STARTED_WITHIN,
        &start,
        true,
    )
    .await
}

/// A starter of roles that runs `exe` detached, for [`up_with`].
pub fn starter(exe: PathBuf) -> impl Fn(&[String]) -> std::io::Result<u32> + Sync {
    move |argv: &[String]| {
        #[cfg(windows)]
        keep_std_handles_from_children();
        spawn(&exe, argv)
    }
}

/// `up [role]` that starts each role through `start` and waits for it at most `within`. When
/// its plan has both the broker and the hub, the hub starts only once the broker answers, so
/// the hub lists it as `local`. A broker that could not be started, or that is silent for
/// `within`, is an error and the hub is left down; after a silent broker the started roles are
/// not waited for again, and a broker that was not started is not waited for at all. A runner
/// refused by [`crate::doctor::same_user_verdict`] is not started and makes the exit code 1.
pub async fn up_with(
    layout: &Layout,
    role: Option<RoleArg>,
    within: Duration,
    start: Spawn<'_>,
) -> Result<i32, String> {
    up_with_services(layout, role, within, start, true, || running_roles(layout))
        .await
        .map(told)
}

/// The exit code of `up`, after the proot warning when it started a role.
fn told(up: UpOutcome) -> i32 {
    if up.started {
        if let Some(warning) = proot_warning(|name| std::env::var(name).ok()) {
            eprintln!("{warning}");
        }
    }
    up.code
}

/// What one start of roles did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpOutcome {
    /// The exit code.
    pub code: i32,
    /// Whether a role was started as a process.
    pub started: bool,
}

/// [`up_with`]; a runner whose OS service is installed but does not run makes the exit code 1
/// only when `stopped_service_fails` (`upgrade` names it itself and does not fail for it).
/// `probe` tells which roles answer. The proot warning is left to the caller, which may start
/// the roles one by one and warns once.
pub async fn up_with_services<P, Fut>(
    layout: &Layout,
    role: Option<RoleArg>,
    within: Duration,
    start: Spawn<'_>,
    stopped_service_fails: bool,
    probe: P,
) -> Result<UpOutcome, String>
where
    P: Fn() -> Fut,
    Fut: std::future::Future<Output = RunningRoles>,
{
    let select = || {
        Ok(Selection {
            roles: chosen_roles(layout, role)?,
            runners: None,
        })
    };
    up_probed(layout, select, within, start, stopped_service_fails, probe).await
}

/// [`up_with_services`] for a [`Selection`] that `select` makes once the upgrade lock has been
/// checked.
pub async fn up_selected(
    layout: &Layout,
    select: impl FnOnce() -> Result<Selection, String>,
    within: Duration,
    start: Spawn<'_>,
    stopped_service_fails: bool,
) -> Result<i32, String> {
    up_probed(layout, select, within, start, stopped_service_fails, || {
        running_roles(layout)
    })
    .await
    .map(told)
}

async fn up_probed<P, Fut>(
    layout: &Layout,
    select: impl FnOnce() -> Result<Selection, String>,
    within: Duration,
    start: Spawn<'_>,
    stopped_service_fails: bool,
    probe: P,
) -> Result<UpOutcome, String>
where
    P: Fn() -> Fut,
    Fut: std::future::Future<Output = RunningRoles>,
{
    if let Some(lock) = crate::upgrade_lock::blocking_here(layout) {
        eprintln!(
            "{}: nothing is started; wait for it to finish (`localrunner status`) instead of running `up` again",
            crate::upgrade_lock::describe(&lock)
        );
        return Ok(UpOutcome {
            code: 1,
            started: false,
        });
    }
    if let Ok(me) = std::env::current_exe() {
        crate::os_service::remove_leftover(&me);
    }
    let select = select()?;
    let only = select.runners;
    let wanted = |name: &str| only.as_ref().is_none_or(|set| set.contains(name));
    let chosen = select.roles;
    let service = chosen.contains(&NodeRole::Broker) && layout.broker_is_service();
    let roles = startable(chosen, service);
    let before = probe().await;
    let mut planned = before.clone();
    let mut code = 0;
    if roles.contains(&NodeRole::Runner) {
        for (name, running) in runner_services(layout, &before).await {
            if !wanted(&name) {
                continue;
            }
            let line = service_runner_line(crate::os_service::Os::current(), &name, running);
            if running == Some(true) {
                println!("{line}");
            } else if stopped_service_fails {
                eprintln!("{line}");
                code = 1;
            }
            planned.runners.insert(name);
        }
    }
    if service {
        match service_broker(before.broker) {
            Ok(line) => println!("{line}"),
            Err(line) => {
                eprintln!("{line}");
                code = 1;
            }
        }
    }
    if roles.contains(&NodeRole::Broker) && before.broker {
        println!("broker: already running");
    }
    if roles.contains(&NodeRole::Hub) && before.hub {
        println!("hub: already running");
        for line in crate::link_report::hub_lines(layout).await {
            eprintln!("{line}");
        }
    }
    for r in before.runners.iter().filter(|r| wanted(r)) {
        println!("runner {r}: already running");
        if let Some(line) = crate::link_report::runner_line(layout, r).await {
            eprintln!("{line}");
        }
    }
    let mut plan = up_plan(layout, &roles, &planned);
    if plan.is_empty() {
        return Ok(UpOutcome {
            code,
            started: false,
        });
    }
    let mut warned = false;
    plan.retain(|argv| {
        if argv[0] != "runner" {
            return true;
        }
        let name = planned_runner(layout, argv);
        if !wanted(&name) {
            return false;
        }
        let verdict = runner_start_verdict(layout, &name);
        if verdict.is_ok() {
            if let Some(warning) = left_config_warning(layout, &name) {
                eprintln!("{warning}");
            }
        }
        match verdict {
            Ok(None) => true,
            Ok(Some(risk)) => {
                if !warned {
                    eprintln!("warning: {risk}");
                    warned = true;
                }
                true
            }
            Err(refusal) => {
                eprintln!("runner {name}: not started: {refusal}");
                code = 1;
                false
            }
        }
    });
    let planned_broker = plan.iter().any(|argv| argv[0] == "broker");
    let mut started = Vec::new();
    let mut waited = false;
    for argv in &plan {
        if argv[0] == "hub" && planned_broker {
            let broker_started = started.iter().any(|a: &Vec<String>| a[0] == "broker");
            let ready = broker_started && {
                let _step = super::slow::step("waiting for the broker to answer");
                broker_ready(layout, within).await
            };
            if !ready {
                waited |= broker_started;
                let why = match broker_started {
                    true => format!("the broker does not answer within {} s", within.as_secs()),
                    false => "the broker was not started".to_string(),
                };
                eprintln!(
                    "hub: not started: {why}, and a hub started before it would not list it \
                     as `local`; see logs/ in {} and run `localrunner up hub` once the broker \
                     answers",
                    layout.root.display()
                );
                code = 1;
                continue;
            }
        }
        match start(argv) {
            Ok(pid) => {
                println!("{}", crate::os_service::launch::started_line(argv, pid));
                started.push(argv.clone());
            }
            Err(e) => {
                eprintln!("{}: {e}", argv[..2].join(" "));
                code = 1;
            }
        }
    }
    let waiting = super::slow::step("waiting for the started roles to answer");
    let late = poll_until(
        || async { missing(&started, &probe().await) },
        |late: &Vec<String>| waited || late.is_empty(),
        within,
    )
    .await;
    drop(waiting);
    for l in late {
        eprintln!(
            "{l}: does not answer yet; see logs/ in {} or run `localrunner {l}` in the foreground",
            layout.root.display()
        );
        code = 1;
    }
    Ok(UpOutcome {
        code,
        started: !started.is_empty(),
    })
}

/// The warning for a start under `proot` (`proot-distro` on a phone sets `PD_CONTAINER` and
/// `container`): proot is run with `--kill-on-exit`, so the roles started from this shell end
/// with the session, although `up` printed that they started. `env` reads a variable.
pub fn proot_warning(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let under_proot = env("PD_CONTAINER").is_some_and(|v| !v.is_empty())
        || env("container").is_some_and(|v| v.contains("proot"));
    under_proot.then(|| {
        "warning: this shell runs under proot, which ends every process it started when the session ends: the roles above stop with it. To keep them, start `localrunner up` from a session that stays open, for example: setsid proot-distro login <distro> -- bash -lc 'localrunner up; exec sleep infinity' &"
            .to_string()
    })
}

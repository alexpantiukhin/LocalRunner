//! `unmanaged add` and `unmanaged remove`: register a GitHub Actions runner the broker does not
//! start, and write or take back the hook files and `.env` lines that tie it to the broker.

use crate::actions_runner::helper_control::{
    other_user_advice, with_on_command, HelperHost, OsHelper,
};
use crate::broker_local::{self, BrokerLink};
use crate::commands::args::{HelperAction, UnmanagedAction, UnmanagedKindArg};
use crate::commands::slot_cmd::REPLY_WAIT;
use crate::os_service::Os;
use crate::paths::Layout;
use crate::unmanaged_hooks::{
    check_hooks, quote, remove_env, remove_hooks, write_env, write_hooks_with, EnvChange,
    HookFiles, HookFlags, HooksRemoval, JOB_COMPLETED_VAR, JOB_STARTED_VAR,
};
use lr_proto::{
    BrokerToHub, FreezeMode, FreezeState, HubToBroker, ReadReply, ReadRequest, RunnerInfo,
    UnmanagedAdd, UnmanagedDone, UnmanagedKind, UnmanagedLabel, UnmanagedRemove,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_TTL: Duration = Duration::from_secs(6 * 3600);

const LIMITS: &str = "one Actions runner runs one job at a time; several Actions runners on this machine run one after another";

/// What an `unmanaged` command prints and its exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    /// The exit code.
    pub code: i32,
    /// Lines for standard output.
    pub stdout: Vec<String>,
    /// Lines for standard error.
    pub stderr: Vec<String>,
}

impl Reported {
    fn fail(message: impl std::fmt::Display) -> Reported {
        Reported {
            code: 1,
            stdout: Vec::new(),
            stderr: vec![format!("error: {message}")],
        }
    }

    fn print(self) -> i32 {
        for line in &self.stdout {
            println!("{line}");
        }
        for line in &self.stderr {
            eprintln!("{line}");
        }
        self.code
    }
}

async fn ask(layout: &Layout, msg: HubToBroker) -> Result<UnmanagedDone, String> {
    let mut link = broker_local::open(layout).await?;
    let done = answer(&mut link, msg).await;
    link.close().await;
    done
}

async fn answer(link: &mut BrokerLink, msg: HubToBroker) -> Result<UnmanagedDone, String> {
    link.send(&msg).await?;
    let wait = async {
        loop {
            match link.recv().await? {
                BrokerToHub::UnmanagedDone(done) => return Ok(done),
                BrokerToHub::Error(e) => return Err(e.message),
                _ => continue,
            }
        }
    };
    tokio::time::timeout(REPLY_WAIT, wait)
        .await
        .unwrap_or_else(|_| Err("the broker did not answer in time".into()))
}

fn absolute(dir: &Path) -> std::io::Result<PathBuf> {
    if dir.is_absolute() {
        Ok(dir.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(dir))
    }
}

/// `unmanaged ...` for this installation: the binary the hooks call is the running one.
pub async fn run(
    layout: &Layout,
    action: UnmanagedAction,
    state_flag: Option<PathBuf>,
    config_flag: Option<PathBuf>,
) -> i32 {
    match std::env::current_exe() {
        Ok(exe) => run_for(
            layout,
            &OsHelper,
            &exe,
            Os::current(),
            action,
            state_flag,
            config_flag,
            std::env::var_os(crate::paths::STATE_DIR_ENV).as_deref(),
            crate::paths::default_root().as_deref(),
        )
        .await
        .print(),
        Err(e) => Reported::fail(format!("the path of this binary is unknown: {e}")).print(),
    }
}

/// [`run`] with the binary, the OS, the environment state directory and the default root named:
/// it sets no helper up. The one place where the parsed arguments of `unmanaged add` (`--max-wait` among them) become
/// the flags of the hook scripts.
#[allow(clippy::too_many_arguments)]
pub async fn run_with(
    layout: &Layout,
    exe: &Path,
    os: Os,
    action: UnmanagedAction,
    state_flag: Option<PathBuf>,
    config_flag: Option<PathBuf>,
    env_state: Option<&std::ffi::OsStr>,
    default_root: Option<&Path>,
) -> Reported {
    run_for(
        layout,
        &NoHost,
        exe,
        os,
        action,
        state_flag,
        config_flag,
        env_state,
        default_root,
    )
    .await
}

struct NoHost;

impl HelperHost for NoHost {
    fn manages(&self) -> bool {
        false
    }
    fn in_container(&self) -> bool {
        false
    }
    fn other_user(&self, _dir: &Path) -> Option<String> {
        None
    }
    fn turn_on(&self, _layout: &Layout, _exe: &Path) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn turn_off(&self, _layout: &Layout) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

/// [`run_with`] with the machine `host` whose helper it sets up or removes.
#[allow(clippy::too_many_arguments)]
pub async fn run_for(
    layout: &Layout,
    host: &dyn HelperHost,
    exe: &Path,
    os: Os,
    action: UnmanagedAction,
    state_flag: Option<PathBuf>,
    config_flag: Option<PathBuf>,
    env_state: Option<&std::ffi::OsStr>,
    default_root: Option<&Path>,
) -> Reported {
    match action {
        UnmanagedAction::Add {
            name,
            kind,
            dir,
            ttl,
            max_wait,
            label,
            freeze,
            no_freeze,
        } => {
            let freeze = match (host.in_container(), freeze, no_freeze) {
                (true, ..) => Some(FreezeMode::Container),
                (_, true, _) => Some(FreezeMode::On),
                (_, _, true) => Some(FreezeMode::Off),
                _ => None,
            };
            let flags = HookFlags {
                max_wait,
                ..HookFlags::resolved(layout, state_flag, config_flag, env_state, default_root)
            };
            let mut out = add_registration(
                layout,
                exe,
                os,
                &name,
                kind,
                dir.as_deref(),
                ttl,
                &flags,
                label.as_deref(),
                freeze,
            )
            .await;
            if out.code != 0 {
                return out;
            }
            match freeze {
                Some(FreezeMode::Container) => out.stdout.push(format!(
                    "{name} runs in a container, where no helper can freeze it: it may take a job from GitHub while another runner holds the slot, and the job then waits in its hook"
                )),
                Some(FreezeMode::Off) => out.stdout.push(format!(
                    "{name} is never frozen (--no-freeze): it may take a job from GitHub while another runner holds the slot, and the job then waits in its hook"
                )),
                _ => {}
            }
            settle_helper(layout, host, exe, os, Some(&name), &mut out).await;
            out
        }
        UnmanagedAction::Label { name, label } => label_with(layout, &name, label).await,
        UnmanagedAction::Helper { action } => {
            let own = state_flag.is_some() || env_state.is_some();
            let state = own.then(|| layout.root.clone());
            let config = (layout.config != layout.root && config_flag.is_some())
                .then(|| layout.config.clone());
            helper(layout, host, exe, action, state, config).await
        }
        UnmanagedAction::Registrations => registrations(layout),
        UnmanagedAction::Remove { name } => {
            let mut out = remove_with(layout, os, &name).await;
            settle_helper(layout, host, exe, os, None, &mut out).await;
            out
        }
    }
}

async fn helper(
    layout: &Layout,
    host: &dyn HelperHost,
    exe: &Path,
    action: HelperAction,
    state: Option<PathBuf>,
    config: Option<PathBuf>,
) -> Reported {
    let done = match action {
        HelperAction::On { .. } if host.in_container() => Err(
            "a helper in a container cannot freeze runners; run it on the machine itself, as the OS user of the runners".into(),
        ),
        HelperAction::On { user: Some(user) } => host
            .turn_on_for(&user, exe, state.as_deref(), config.as_deref())
            .map(|lines| match lines.is_empty() {
                true => vec!["the helper runs already".to_string()],
                false => lines,
            }),
        HelperAction::Off { user: Some(user) } => host.turn_off_for(&user, exe),
        HelperAction::On { user: None } => host.turn_on(layout, exe).map(|lines| match lines.is_empty() {
            true => vec!["the helper runs already".to_string()],
            false => lines,
        }),
        HelperAction::Off { user: None } => host.turn_off(layout).map(|lines| match lines.is_empty() {
            true => vec!["no helper is set up for this OS user".to_string()],
            false => lines,
        }),
        HelperAction::Run { background } => {
            return match crate::actions_runner::helper::run(layout, background).await {
                Ok(code) => Reported {
                    code,
                    ..Reported::default()
                },
                Err(e) => Reported::fail(e),
            }
        }
    };
    match done {
        Ok(stdout) => Reported {
            stdout,
            ..Reported::default()
        },
        Err(e) => Reported::fail(e),
    }
}

async fn registered(layout: &Layout) -> Result<Vec<RunnerInfo>, String> {
    let mut link = broker_local::open(layout).await?;
    let reply = link.read(ReadRequest::Runners).await;
    link.close().await;
    match reply? {
        ReadReply::Runners { runners, .. } => Ok(runners),
        other => Err(format!("the broker answered with {other:?}")),
    }
}

/// Sets the helper up when this OS user has a registered runner to freeze, else removes it. A
/// failure is a warning: the registration itself stands. `added` is the runner just registered.
async fn settle_helper(
    layout: &Layout,
    host: &dyn HelperHost,
    exe: &Path,
    os: Os,
    added: Option<&str>,
    out: &mut Reported,
) {
    if !host.manages() || host.in_container() {
        return;
    }
    let warning = |e: String| {
        format!(
            "warning: idle runners are not frozen while another one holds the slot: {}",
            with_on_command(&e, exe)
        )
    };
    let runners = match registered(layout).await {
        Ok(runners) => runners,
        Err(e) if added.is_some() => return out.stderr.push(warning(e)),
        Err(_) => return,
    };
    let mut other = None;
    let mut mine = false;
    for r in &runners {
        let Some(u) = r.unmanaged.as_ref() else {
            continue;
        };
        let never = matches!(u.freeze, Some(FreezeState::Off | FreezeState::Container));
        let Some(dir) = u.dir.as_deref().filter(|_| !never) else {
            continue;
        };
        match host.other_user(Path::new(dir)) {
            None => mine = true,
            Some(user) if added == Some(r.name.as_str()) => other = Some((&r.name, user)),
            Some(_) => {}
        }
    }
    let done = match (mine, added.is_some()) {
        (true, true) => host.turn_on(layout, exe),
        (true, false) => return,
        (false, _) => host.turn_off(layout),
    };
    match done {
        Ok(lines) => out.stdout.extend(lines),
        Err(e) if mine => out.stderr.push(warning(e)),
        Err(e) => out
            .stderr
            .push(format!("warning: the freeze helper was not removed: {e}")),
    }
    if let Some((name, user)) = other {
        out.stderr.push(format!(
            "warning: {}",
            other_user_advice(os, exe, name, &user)
        ));
    }
}

fn registrations(layout: &Layout) -> Reported {
    let found = crate::commands::upgrade_hooks::from_db(&layout.root)
        .and_then(|found| serde_json::to_string(&found).map_err(|e| e.to_string()));
    match found {
        Ok(line) => Reported {
            stdout: vec![line],
            ..Reported::default()
        },
        Err(e) => Reported::fail(e),
    }
}

/// `unmanaged add` with the binary `exe` and the OS `os` named: refuses a missing directory,
/// registers the runner and then writes the hook files and the `.env` lines. The runner is
/// never restarted.
pub async fn add_with(
    layout: &Layout,
    exe: &Path,
    os: Os,
    name: &str,
    kind: UnmanagedKindArg,
    dir: Option<&Path>,
    ttl: Duration,
) -> Reported {
    add_with_flags(layout, exe, os, name, kind, dir, ttl, &HookFlags::default()).await
}

/// [`add_with`] whose hook scripts carry `flags` (the `--state-dir` and `--config-dir` of the
/// registration); a relative path is made absolute, since the Actions runner has another working
/// directory.
#[allow(clippy::too_many_arguments)]
pub async fn add_with_flags(
    layout: &Layout,
    exe: &Path,
    os: Os,
    name: &str,
    kind: UnmanagedKindArg,
    dir: Option<&Path>,
    ttl: Duration,
    flags: &HookFlags,
) -> Reported {
    add_labelled(layout, exe, os, name, kind, dir, ttl, flags, None).await
}

/// [`add_with_flags`] that also registers `label` as the client label the slots of the runner
/// are planned with.
#[allow(clippy::too_many_arguments)]
pub async fn add_labelled(
    layout: &Layout,
    exe: &Path,
    os: Os,
    name: &str,
    kind: UnmanagedKindArg,
    dir: Option<&Path>,
    ttl: Duration,
    flags: &HookFlags,
    label: Option<&str>,
) -> Reported {
    add_registration(layout, exe, os, name, kind, dir, ttl, flags, label, None).await
}

#[allow(clippy::too_many_arguments)]
async fn add_registration(
    layout: &Layout,
    exe: &Path,
    os: Os,
    name: &str,
    kind: UnmanagedKindArg,
    dir: Option<&Path>,
    ttl: Duration,
    flags: &HookFlags,
    label: Option<&str>,
    freeze: Option<FreezeMode>,
) -> Reported {
    let UnmanagedKindArg::Actions = kind;
    let flags = match (
        flags.state_dir.as_deref().map(absolute).transpose(),
        flags.config_dir.as_deref().map(absolute).transpose(),
    ) {
        (Ok(state_dir), Ok(config_dir)) => HookFlags {
            state_dir,
            config_dir,
            max_wait: flags.max_wait,
        },
        (Err(e), _) | (_, Err(e)) => return Reported::fail(e),
    };
    let Some(dir) = dir else {
        return Reported {
            code: 2,
            stdout: Vec::new(),
            stderr: vec!["error: --dir is required for --kind actions".into()],
        };
    };
    if !dir.is_dir() {
        return Reported::fail(format!(
            "{} is not a directory: --dir names the directory of the Actions runner",
            dir.display()
        ));
    }
    let dir = match absolute(dir) {
        Ok(dir) => dir,
        Err(e) => return Reported::fail(e),
    };
    if let Err(e) = check_hooks(os, &dir, name) {
        return Reported::fail(e);
    }
    let request = HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: name.into(),
        kind: UnmanagedKind::Actions,
        dir: Some(dir.display().to_string()),
        ttl_s: ttl.as_secs(),
        label: label.map(str::to_string),
        freeze,
    });
    let done = match ask(layout, request).await {
        Ok(done) => done,
        Err(e) => return Reported::fail(e),
    };
    let mut out = Reported::default();
    for warning in &done.warnings {
        out.stderr.push(format!("warning: {warning}"));
    }
    let files = match write_hooks_with(os, &dir, exe, name, &flags).and_then(|files| {
        write_env(&dir, &files)?;
        Ok(files)
    }) {
        Ok(files) => files,
        Err(e) => {
            out.code = 1;
            let files = HookFiles::of(os, &dir);
            let ttl_flag = if ttl == DEFAULT_TTL {
                String::new()
            } else {
                format!(" --ttl {}s", ttl.as_secs())
            };
            let wait_flag = flags
                .max_wait
                .map(|w| format!(" --max-wait {}s", w.as_secs()))
                .unwrap_or_default();
            let label_flag = label
                .map(|l| format!(" --label {}", quote(os, l)))
                .unwrap_or_default();
            let freeze_flag = match freeze {
                Some(FreezeMode::Off) => " --no-freeze",
                Some(FreezeMode::On) => " --freeze",
                _ => "",
            };
            let retry = format!(
                "localrunner{} unmanaged add {name} --dir {}{ttl_flag}{wait_flag}{label_flag}{freeze_flag}",
                flags.quoted(os),
                quote(os, &dir.display().to_string())
            );
            out.stderr.push(format!(
                "error: {name} is registered, but its hook files could not be written under {}: {e}. To finish: fix the cause and run again: {retry} (the registration stays and a repeated add is safe); or undo the registration: localrunner unmanaged remove {name}. By hand: put {} and {} there and set {JOB_STARTED_VAR} and {JOB_COMPLETED_VAR} in {} to their paths",
                dir.display(),
                files.started.display(),
                files.completed.display(),
                dir.join(".env").display()
            ));
            return out;
        }
    };
    let hooks = files.started.parent().unwrap_or(&dir).display().to_string();
    out.stdout.push(format!(
        "registered {name}; hooks written to {hooks}; restart the Actions runner so it reads .env"
    ));
    out.stdout.push(LIMITS.into());
    out
}

/// `unmanaged label`: sets `label` as the client label the slots of runner `name` are planned with,
/// or clears it when `label` is `None`.
pub async fn label_with(layout: &Layout, name: &str, label: Option<String>) -> Reported {
    let request = HubToBroker::UnmanagedLabel(UnmanagedLabel {
        name: name.into(),
        label: label.clone(),
    });
    if let Err(e) = ask(layout, request).await {
        return Reported::fail(e);
    }
    let mut out = Reported::default();
    out.stdout.push(match label {
        Some(l) => format!("the slots of {name} are planned with the client label {l}"),
        None => format!(
            "the label of {name} is cleared; its slots carry the label of the hook's OS user"
        ),
    });
    out
}

/// `unmanaged remove` on `os`: unregisters the runner and deletes only what `add` wrote under
/// the directory the broker stored for it.
pub async fn remove_with(layout: &Layout, os: Os, name: &str) -> Reported {
    let request = HubToBroker::UnmanagedRemove(UnmanagedRemove { name: name.into() });
    let done = match ask(layout, request).await {
        Ok(done) => done,
        Err(e) => return Reported::fail(e),
    };
    let mut out = Reported::default();
    let Some(dir) = done.dir.map(PathBuf::from) else {
        out.stdout.push(format!("removed {name}"));
        return out;
    };
    let files = HookFiles::of(os, &dir);
    let (env, left, outcome) = match remove_env(&dir, &files) {
        Ok((env, left)) => (Some(env), left, remove_hooks(os, &dir, name)),
        Err(e) => (None, Vec::new(), Err((HooksRemoval::default(), e))),
    };
    let env_file = dir.join(".env");
    let removed_text = |hooks: &HooksRemoval| {
        if hooks.removed.is_empty() {
            "no hook file removed".to_string()
        } else {
            let paths: Vec<String> = hooks
                .removed
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            format!("hook files removed: {}", paths.join(", "))
        }
    };
    match outcome {
        Ok(hooks) => {
            for line in &left {
                out.stderr.push(format!(
                    "warning: {line} was left in {}: it does not point at the hook files of {name}",
                    env_file.display()
                ));
            }
            for (path, why) in &hooks.left {
                out.stderr
                    .push(format!("warning: {} was left: {why}", path.display()));
            }
            let note = match env {
                Some(EnvChange::Changed) => "; .env lines removed, restart the Actions runner",
                _ => "",
            };
            out.stdout
                .push(format!("removed {name}; {}{note}", removed_text(&hooks)));
        }
        Err((hooks, e)) => {
            out.code = 1;
            let kept = if left.is_empty() {
                String::new()
            } else {
                format!(
                    "; these lines were left in {} because they do not point at the hook files of {name}: {}",
                    env_file.display(),
                    left.join(" | ")
                )
            };
            let left_files: String = hooks
                .left
                .iter()
                .map(|(path, why)| format!("; {} was left: {why}", path.display()))
                .collect();
            out.stderr.push(format!(
                "error: {name} is removed, but its files under {} could not be cleaned: {e}; {}{left_files}{kept}. To finish by hand: delete {} and {} when their second line (first for .ps1) is '# localrunner unmanaged hook {name}', and delete the lines {JOB_STARTED_VAR}={} and {JOB_COMPLETED_VAR}={} from {}",
                dir.display(),
                removed_text(&hooks),
                files.started.display(),
                files.completed.display(),
                files.started.display(),
                files.completed.display(),
                env_file.display()
            ));
        }
    }
    out
}

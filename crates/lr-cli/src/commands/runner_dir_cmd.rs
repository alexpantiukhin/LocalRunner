//! `runner add` and `runner delete`: the local runners of this installation, which `up`,
//! `down` and `autostart` know by their directories under `runner/`.

use super::confirm::{proceed, Console, Stdio, Strength};
use super::down_cmd::{runners_still_answering, IpcRoles, Roles};
use crate::build::{runner_config_path_in, BROKER_FILE};
use crate::config_edit::{command_words, explicit_dirs};
use crate::init::NodeRole;
use crate::ipc_client::IpcClient;
use crate::os_service::autostart::{points_at, read_definition, Entry};
use crate::os_service::{runner_service, Os};
use crate::paths::Layout;
use crate::runner_config::check_runner_name;
use crate::runner_lock;
use async_trait::async_trait;
use lr_proto::{ControlReply, DownMode, IpcChannel, RunnerControl};
use lr_store::JobRecords;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ROLE_WORDS: [&str; 4] = ["hub", "broker", "runner", "all"];
const REMOVE_TRIES: u32 = 10;
const REMOVE_PAUSE: Duration = Duration::from_millis(200);

/// What the login entry of a runner is to this installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    /// There is no such entry.
    Absent,
    /// The entry starts a runner of this installation.
    Ours,
    /// The entry starts another installation, or what it starts cannot be read.
    Unknown,
}

/// What `runner add` and `runner delete` learn from the machine and do to it.
#[async_trait]
pub trait Machine: Send + Sync {
    /// Whether runner `name` is installed as an OS service.
    fn service_installed(&self, name: &str) -> bool;
    /// The login entry of `entry` of this user.
    fn login_entry(&self, layout: &Layout, entry: &Entry) -> Login;
    /// The job records of the database of runner `name`.
    fn jobs(&self, layout: &Layout, name: &str) -> Result<JobRecords, String>;
    /// Removes a directory of a runner with everything in it, links not followed.
    fn remove_dir(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::remove_dir_all(dir)
    }
    /// Removes the login entry of `entry`.
    fn autostart_off(&self, layout: &Layout, entry: &Entry) -> Result<(), String>;
    /// `None` when runner `name` does not run, otherwise the job it runs, if any.
    async fn running(&self, name: &str) -> Result<Option<Option<String>>, String>;
    /// Stops runner `name` and returns once it no longer answers.
    async fn stop(&self, name: &str) -> Result<(), String>;
}

struct ThisMachine<'a> {
    layout: &'a Layout,
    principal: String,
}

impl<'a> ThisMachine<'a> {
    fn new(layout: &'a Layout) -> Result<ThisMachine<'a>, String> {
        let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
        Ok(ThisMachine { layout, principal })
    }

    fn held(&self, name: &str) -> Result<bool, String> {
        lr_store::runner_db_held(&self.layout.runner_dir(name).join("runner.db")).map_err(|e| {
            format!("cannot tell whether runner {name} runs: {e}; nothing was deleted")
        })
    }
}

#[async_trait]
impl Machine for ThisMachine<'_> {
    fn service_installed(&self, name: &str) -> bool {
        runner_service::installed(Os::current(), name)
    }

    fn login_entry(&self, layout: &Layout, entry: &Entry) -> Login {
        let present = lr_net::current_os_user()
            .is_ok_and(|user| runner_service::login_entry_of(Os::current(), &user, entry));
        if !present {
            return Login::Absent;
        }
        let ours = super::service_cmd::autostart_inputs(layout, entry.clone())
            .is_ok_and(|a| read_definition(&a).is_some_and(|d| points_at(&d, &a)));
        match ours {
            true => Login::Ours,
            false => Login::Unknown,
        }
    }

    fn jobs(&self, layout: &Layout, name: &str) -> Result<JobRecords, String> {
        lr_store::runner_db_jobs(&layout.runner_dir(name).join("runner.db"))
            .map_err(|e| e.to_string())
    }

    fn autostart_off(&self, layout: &Layout, entry: &Entry) -> Result<(), String> {
        let plan = super::service_cmd::autostart_plan(layout, entry.clone(), false)?;
        super::service_cmd::apply(&plan, false)
    }

    async fn running(&self, name: &str) -> Result<Option<Option<String>>, String> {
        let address = self.layout.runner_ipc(&self.principal, name);
        let client = match IpcClient::connect(&address, IpcChannel::RunnerControl).await {
            Ok(c) => c,
            Err(e) => {
                super::down_cmd::not_reached(&e)?;
                return match self.held(name)? {
                    false => Ok(None),
                    true => Err(format!(
                        "runner {name} runs but cannot be reached over its control channel (another OS user, or it is still starting); nothing was deleted"
                    )),
                };
            }
        };
        let reply = client.call::<_, ControlReply>(&RunnerControl::Status).await;
        client.close().await;
        match reply? {
            ControlReply::Link { running_job, .. } => Ok(Some(running_job)),
            _ => Err(format!(
                "runner {name} runs but does not say what it does; stop it with `localrunner down {name}` first"
            )),
        }
    }

    async fn stop(&self, name: &str) -> Result<(), String> {
        let roles = IpcRoles {
            layout: self.layout,
            principal: self.principal.clone(),
            no_elevate: false,
            elevated_child: false,
            services: false,
            command: "runner delete",
        };
        roles.stop_runner(name, DownMode::Drain, None).await?;
        let within = lr_runner::STOP_BOUND + Duration::from_secs(5);
        let since = tokio::time::Instant::now();
        let left = runners_still_answering(&roles, &[name.to_string()], within).await;
        if left.is_empty() {
            let busy = || -> Result<bool, String> {
                Ok(self.held(name)? || runner_lock::for_delete(self.layout, name).is_err())
            };
            while busy()? && since.elapsed() < within {
                tokio::time::sleep(REMOVE_PAUSE).await;
            }
            if !busy()? {
                return Ok(());
            }
        }
        Err(format!(
            "runner {name} still answers after {} s: it is finishing a job or delivering its results; nothing was deleted, run `localrunner runner delete {name}` again once it has stopped",
            within.as_secs()
        ))
    }
}

fn command(layout: &Layout, words: &[&str]) -> String {
    let words: Vec<String> = std::iter::once("localrunner".to_string())
        .chain(explicit_dirs(layout))
        .chain(words.iter().map(|w| w.to_string()))
        .collect();
    command_words(Os::current(), &words)
}

fn say(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
}

fn check_new_name(layout: &Layout, name: &str) -> Result<(), String> {
    check_runner_name(name)?;
    if ROLE_WORDS.contains(&name) {
        return Err(format!(
            "`{name}` names a role for `up` and `down`, it cannot name a runner"
        ));
    }
    if std::fs::symlink_metadata(layout.runner_dir(name)).is_ok() {
        return Err(format!("runner {name} exists already"));
    }
    Ok(())
}

/// Removes what a failed `runner add` created and says what of it is left.
fn discard(machine: &dyn Machine, made: &[PathBuf], error: String) -> String {
    let left: Vec<String> = made
        .iter()
        .filter_map(|dir| {
            let e = machine.remove_dir(dir).err()?;
            Some(format!("{} ({e})", dir.display()))
        })
        .collect();
    match left.is_empty() {
        true => format!("{error}; nothing was added"),
        false => format!(
            "{error}; removing what was created failed, left behind: {}; delete it with `localrunner runner delete <name>` or by hand",
            left.join(", ")
        ),
    }
}

fn create(
    layout: &Layout,
    name: &str,
    in_container: bool,
    made: &mut Vec<PathBuf>,
) -> Result<String, String> {
    let dir = layout.runner_dir(name);
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(fail)?;
    }
    std::fs::create_dir(&dir).map_err(fail)?;
    made.push(dir.clone());
    let own = dir.join("runner.toml");
    let settings = match runner_config_path_in(layout, name, None, in_container) {
        Some(read) if !in_container => {
            if let Err(e) = std::fs::copy(&read, &own) {
                return Err(format!(
                    "copying {} to {}: {e}",
                    read.display(),
                    own.display()
                ));
            }
            format!(
                "its own copy of {}: change it with `{}`",
                read.display(),
                command(layout, &["config", "set", &format!("runner:{name}")])
            )
        }
        Some(read) => format!("the mounted {}", read.display()),
        None => "no runner.toml, so the defaults".to_string(),
    };
    Ok(format!("runner {name}: added; its settings are {settings}"))
}

/// `runner add <name>` as the command line runs it (see [`add_with`]).
pub fn add(layout: &Layout, name: &str) -> Result<i32, String> {
    let machine = ThisMachine::new(layout)?;
    add_with(
        layout,
        name,
        crate::host::in_container(),
        &machine,
        &mut super::slow::stdout(),
    )
}

/// Creates the directory of the local runner `name` with its own copy of the settings it would
/// read (in a container the mounted file is read instead). On an installation without a runner
/// the default runner is created too, since `up` starts it only while there is no other. When
/// autostart is on here, the command that adds the new runner to it is printed; nothing is
/// registered.
pub fn add_with(
    layout: &Layout,
    name: &str,
    in_container: bool,
    machine: &dyn Machine,
    out: &mut dyn Write,
) -> Result<i32, String> {
    check_new_name(layout, name)?;
    let existing = layout.runner_names();
    let mut created = Vec::new();
    if existing.is_empty() {
        let default = crate::roles::runner_base_name(layout, None, None);
        if default != name {
            check_new_name(layout, &default)?;
            created.push(default);
        }
    }
    let on = |entry: Entry| machine.login_entry(layout, &entry) == Login::Ours;
    let unnamed = on(Entry::Runner(None));
    let autostart = unnamed
        || on(Entry::Hub)
        || existing
            .iter()
            .any(|n| on(Entry::Runner(Some(n.clone()))) || machine.service_installed(n));
    let mut lines = Vec::new();
    let mut made = Vec::new();
    for new in created.iter().map(String::as_str).chain([name]) {
        match create(layout, new, in_container, &mut made) {
            Ok(line) => lines.push(line),
            Err(e) => return Err(discard(machine, &made, e)),
        }
        if new != name {
            lines.push(format!(
                "runner {new}: the default runner of this installation, added so that `up` keeps starting it next to {name}"
            ));
        }
    }
    for line in &lines {
        say(out, line);
    }
    let covered = if unnamed { created.len() } else { 0 };
    created.push(name.to_string());
    say(
        out,
        &format!("start it: {}", command(layout, &["up", name])),
    );
    if autostart {
        for added in &created[covered..] {
            say(
                out,
                &format!(
                    "autostart is on here; to start {added} at login too: {}",
                    command(layout, &["autostart", "on", "runner", added])
                ),
            );
        }
    }
    let roles = crate::init::roles(layout);
    let joined = existing
        .iter()
        .any(|n| layout.runner_dir(n).join(BROKER_FILE).is_file());
    if joined && !roles.contains(&NodeRole::Broker) {
        say(
            out,
            &format!(
                "note: {name} connects to the broker of this machine; for a broker elsewhere join it with `localrunner runner join <address> --name {name}`"
            ),
        );
    }
    if !roles.is_empty() && !roles.contains(&NodeRole::Runner) {
        say(
            out,
            "note: this installation was not initialised with the runner role: `up` without names does not start runners",
        );
    }
    Ok(0)
}

/// The directory of the local runner `name`, and nothing else: the name must be a valid runner
/// name that the installation lists, and the directory itself must not be a link.
fn own_directory(layout: &Layout, name: &str) -> Result<std::path::PathBuf, String> {
    check_runner_name(name)?;
    let known = layout.runner_names();
    if !known.iter().any(|k| k == name) {
        let have = match known.is_empty() {
            true => "none".to_string(),
            false => known.join(", "),
        };
        return Err(format!(
            "no runner {name} on this installation; its runners: {have}"
        ));
    }
    let dir = layout.runner_dir(name);
    let linked = |path: &Path| {
        format!(
            "{} is a link, not a directory of this installation; nothing was deleted, remove it by hand",
            path.display()
        )
    };
    let real =
        |path: &Path| std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()));
    for part in [layout.root.join("runner"), dir.clone()] {
        let meta =
            std::fs::symlink_metadata(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(linked(&part));
        }
    }
    let found = real(&dir)?;
    if found != real(&layout.root)?.join("runner").join(name) {
        return Err(linked(&dir));
    }
    Ok(found)
}

async fn idle(machine: &dyn Machine, name: &str) -> Result<bool, String> {
    match machine.running(name).await? {
        Some(Some(job)) => Err(format!(
            "runner {name} runs job {job}; nothing was deleted, wait for it or cancel it first (`localrunner cancel {job}`)"
        )),
        Some(None) => Ok(true),
        None => Ok(false),
    }
}

async fn remove_tree(machine: &dyn Machine, dir: &Path) -> Result<(), String> {
    let mut tries = 1;
    loop {
        match machine.remove_dir(dir) {
            Ok(()) => return Ok(()),
            Err(e) if tries >= REMOVE_TRIES => {
                return Err(format!(
                    "{}: {e}; the directory is partly there, run the command again",
                    dir.display()
                ))
            }
            Err(_) => tokio::time::sleep(REMOVE_PAUSE).await,
        }
        tries += 1;
    }
}

/// `runner delete <name> [--yes]` as the command line runs it (see [`delete_with`]).
pub async fn delete(layout: &Layout, name: &str, yes: bool) -> Result<i32, String> {
    let machine = ThisMachine::new(layout)?;
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    delete_with(layout, name, yes, &machine, &mut console).await
}

/// Deletes the local runner `name`: after the confirmation it is stopped, its login entry is
/// removed and its directory is deleted, links in it not followed. A runner with a job, one
/// installed as an OS service and one that does not stop are refused with nothing deleted. The
/// unnamed login entry is removed too when it would start `name` and so create it again. The
/// broker keeps the key until `runner remove`, which the output says.
pub async fn delete_with(
    layout: &Layout,
    name: &str,
    yes: bool,
    machine: &dyn Machine,
    console: &mut Console<'_>,
) -> Result<i32, String> {
    own_directory(layout, name)?;
    let dir = layout.runner_dir(name);
    if machine.service_installed(name) {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        return Err(format!(
            "runner {name} runs as an OS service; remove the service first: {}",
            super::service_cmd::runner_service_command(
                Os::current(),
                &exe,
                super::args::Switch::Off,
                name,
                layout
            )
        ));
    }
    idle(machine, name).await?;
    let action = format!("runner delete removes runner {name} and its directory");
    let question = format!(
        "delete runner {name}: stop it, remove its autostart and delete {} with its broker key, logs and any results not delivered yet?",
        dir.display()
    );
    if !proceed(&action, &question, Strength::Destructive, yes, console)? {
        return Ok(1);
    }
    let before = machine.jobs(layout, name)?;
    if idle(machine, name).await? {
        machine.stop(name).await?;
    }
    let _lock = runner_lock::for_delete(layout, name)?;
    if machine.running(name).await?.is_some() {
        return Err(format!(
            "runner {name} was started again while it was being deleted; nothing was deleted"
        ));
    }
    let taken: Vec<String> = machine
        .jobs(layout, name)?
        .into_iter()
        .filter(|(job, records)| before.get(job) != Some(records))
        .map(|(job, _)| job)
        .collect();
    if !taken.is_empty() {
        return Err(format!(
            "runner {name} took job {} while it was being deleted; its directory is kept. It is stopped now: `localrunner up {name}` starts it again",
            taken.join(", ")
        ));
    }
    let mut entries = vec![Entry::Runner(Some(name.to_string()))];
    if crate::roles::runner_base_name(layout, None, None) == name {
        entries.push(Entry::Runner(None));
    }
    for entry in &entries {
        match machine.login_entry(layout, entry) {
            Login::Absent => {}
            Login::Ours => {
                machine.autostart_off(layout, entry)?;
                say(
                    console.out,
                    &super::service_cmd::autostart_line(false, &entry.name()),
                );
            }
            Login::Unknown => say(
                console.out,
                &format!(
                    "autostart {}: left as it is: it does not start this installation, or its definition cannot be read",
                    entry.name()
                ),
            ),
        }
    }
    remove_tree(machine, &own_directory(layout, name)?).await?;
    say(
        console.out,
        &format!("runner {name}: deleted {}", dir.display()),
    );
    let secrets = layout.config.join("secrets").join(name);
    if secrets.is_dir() {
        say(
            console.out,
            &format!("the secret values in {} are kept", secrets.display()),
        );
    }
    say(
        console.out,
        &format!(
            "its broker key is not revoked: on the broker run `localrunner runner remove {name}`"
        ),
    );
    if layout.runner_names().is_empty() {
        say(
            console.out,
            &format!(
                "no runner is left here: `up` starts the default runner {} again",
                crate::roles::runner_base_name(layout, None, None)
            ),
        );
    }
    Ok(0)
}

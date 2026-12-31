//! The job hooks of the unmanaged runners registered in the broker of this machine, as `upgrade`
//! treats them after the binary was replaced: the scripts an earlier version generated are
//! written again with their settings, and for any other a command is printed.

use super::read_cmd::{fetch_runners, is_unmanaged};
use crate::doctor::{broker_db_presence, LocalUnmanaged};
use crate::os_service::Os;
use crate::paths::Layout;
use crate::render::Level;
use crate::unmanaged_hooks::{
    add_advice, other_owner, review_hooks, rewrite_hooks, HookFlags, HookState,
};
use lr_core::Timestamp;
use lr_proto::{FreezeState, RunnerInfo};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

const HUB_WITHIN: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(200);

/// An unmanaged runner registered in the broker of this machine.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Registration {
    /// Its name.
    pub name: String,
    /// The directory of the Actions runner.
    pub dir: String,
    /// How long a held slot lives, in seconds.
    pub ttl_s: u64,
    /// Whether it may be frozen while it must not take new work.
    #[serde(default = "may_freeze")]
    pub freeze: bool,
}

fn may_freeze() -> bool {
    true
}

/// The registrations of the broker of this machine.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Registrations {
    /// All of them.
    Known(Vec<Registration>),
    /// They cannot be read, for this reason.
    Unknown(String),
}

/// The registrations among the runners the hub lists per broker; `None` when the broker of this
/// machine is not among them.
pub fn from_pool(per: &[(String, Vec<RunnerInfo>)]) -> Option<Vec<Registration>> {
    let (_, infos) = per.iter().find(|(b, _)| b == lr_hub::LOCAL_BROKER)?;
    let found = infos.iter().filter(|r| is_unmanaged(r)).filter_map(|r| {
        let u = r.unmanaged.as_ref()?;
        Some(Registration {
            name: r.name.clone(),
            dir: u.dir.clone()?,
            ttl_s: u.ttl_s,
            freeze: !matches!(u.freeze, Some(FreezeState::Off | FreezeState::Container)),
        })
    });
    Some(found.collect())
}

/// The registrations in the `broker.db` of the state directory `root`, opened for reading only;
/// none when there is no such file, the cause when it cannot be read.
pub fn from_db(root: &Path) -> Result<Vec<Registration>, String> {
    let Some(db) = broker_db(root)? else {
        return Ok(Vec::new());
    };
    let rows = lr_store::SqliteBrokerStore::unmanaged_read_only(&db)
        .map_err(|e| format!("{}: {e}", db.display()))?;
    let found = rows.into_iter().filter_map(|r| {
        Some(Registration {
            name: r.name,
            dir: r.dir?,
            ttl_s: r.ttl_s,
            freeze: r.freeze == "on",
        })
    });
    Ok(found.collect())
}

fn broker_db(root: &Path) -> Result<Option<PathBuf>, String> {
    let db = root.join("broker.db");
    match broker_db_presence(std::fs::metadata(&db).map(|_| ()), &db) {
        None => Ok(Some(db)),
        Some(LocalUnmanaged::Unreadable(why)) => Err(why),
        Some(_) => Ok(None),
    }
}

/// Whether the `broker.db` that [`hooks_root`] finds for `layout` holds a slot of the runner
/// `name` that has not lapsed at `now`.
pub fn slot_is_stored(
    layout: &Layout,
    services: &dyn NodeServices,
    name: &str,
    now: Timestamp,
) -> Result<bool, String> {
    let Some(root) = hooks_root(layout, services) else {
        return Ok(false);
    };
    let Some(db) = broker_db(&root)? else {
        return Ok(false);
    };
    let rows = lr_store::SqliteBrokerStore::reserves_read_only(&db)
        .map_err(|e| format!("{}: {e}", db.display()))?;
    Ok(rows
        .iter()
        .any(|r| r.slot && r.name == name && r.expires_at > now))
}

/// The first answer of `hub` or `db`, the hub first; while neither knows, both are asked again
/// until `within` has passed. Without a hub (`within` is `None`) `db` alone is asked, once.
pub async fn first_known<F: Future<Output = Option<Vec<Registration>>>>(
    hub: impl Fn() -> F,
    db: impl Fn() -> Result<Vec<Registration>, String>,
    within: Option<Duration>,
) -> Registrations {
    let until = within.map(|w| tokio::time::Instant::now() + w);
    loop {
        if let Some(until) = until {
            if let Ok(Some(found)) = tokio::time::timeout_at(until, hub()).await {
                return Registrations::Known(found);
            }
        }
        match db() {
            Ok(found) => return Registrations::Known(found),
            Err(why) if until.is_none_or(|u| tokio::time::Instant::now() >= u) => {
                return Registrations::Unknown(why)
            }
            Err(_) => tokio::time::sleep(POLL).await,
        }
    }
}

/// What the service managers of a machine say about the broker service and the runners.
pub trait NodeServices: Sync {
    /// Whether the broker service is installed.
    fn broker_installed(&self) -> bool;
    /// The definition of the broker service, which names the installation it belongs to.
    fn broker_definition(&self) -> Option<String>;
    /// The state directory of the broker service.
    fn broker_root(&self) -> PathBuf;
    /// Whether an OS service that starts runner `name` runs.
    fn runner_runs(&self, name: &str) -> bool;
}

/// The services of this machine.
pub struct HostServices;

impl NodeServices for HostServices {
    fn broker_installed(&self) -> bool {
        crate::os_service::service_installed(Os::current())
    }
    fn broker_definition(&self) -> Option<String> {
        crate::os_service::broker_service_definition(Os::current())
    }
    fn broker_root(&self) -> PathBuf {
        crate::paths::service_root()
    }
    fn runner_runs(&self, name: &str) -> bool {
        crate::unit_env::service_runs(name)
    }
}

/// The state directory whose `broker.db` holds the registrations `layout` answers for: the
/// service's when its broker is the OS service, else its own. `None` for an installation
/// without a role, which has nothing to check: `init` created none, there is no runner, no hub
/// or broker has run in it, and no broker service names it as its installation.
pub fn hooks_root(layout: &Layout, services: &dyn NodeServices) -> Option<PathBuf> {
    let service = layout.broker_is_service_with(services.broker_installed());
    let owns_service = || {
        let definition = services.broker_definition();
        layout.is_service()
            || definition
                .as_deref()
                .and_then(|d| crate::os_service::plans::definition_owner(Os::current(), d))
                .is_some()
                && !layout.broker_service_is_foreign(true, definition.as_deref())
    };
    let has_role = !crate::init::roles(layout).is_empty()
        || !layout.runner_names().is_empty()
        || ["hub.db", "broker.db"]
            .iter()
            .any(|db| layout.root.join(db).exists())
        || service && owns_service();
    has_role.then(|| match service {
        true => services.broker_root(),
        false => layout.root.clone(),
    })
}

/// The registrations in the `broker.db` that [`hooks_root`] finds for `layout`; none when there
/// is nothing to check.
pub fn from_layout_db(
    layout: &Layout,
    services: &dyn NodeServices,
) -> Result<Vec<Registration>, String> {
    hooks_root(layout, services).map_or(Ok(Vec::new()), |root| from_db(&root))
}

/// The registrations of the broker of `layout`: from the pool the hub lists when `hub` runs,
/// else from `broker.db`.
pub async fn registrations(layout: &Layout, hub: bool) -> Registrations {
    let pool = || async {
        let client = super::jobs::hub(layout).await.ok()?;
        let fetched = fetch_runners(&client, None).await;
        client.close().await;
        from_pool(&fetched.ok()?.0)
    };
    first_known(
        pool,
        || from_layout_db(layout, &HostServices),
        hub.then_some(HUB_WITHIN),
    )
    .await
}

/// Writes the outdated hook scripts of `found` again for the binary `installed` and tells what
/// was done and what is left to the user; a runner whose hooks are current is not named.
/// `given` are the directory flags of a runner whose scripts tell none; `hub` is whether a hub
/// ran on this machine.
pub fn refresh(
    os: Os,
    installed: &Path,
    found: &Registrations,
    given: &HookFlags,
    hub: bool,
) -> Vec<(Level, String)> {
    let known = match found {
        Registrations::Known(known) => known,
        Registrations::Unknown(why) => {
            let doctor = match hub {
                true => "run `localrunner doctor` while the hub runs",
                false => {
                    "run `localrunner doctor` as an administrator (`localrunner doctor --elevate`)"
                }
            };
            return vec![(
                Level::Warn,
                format!(
                    "the job hooks of unmanaged runners were not checked ({why}): if a GitHub Actions runner of this machine is registered with `unmanaged add`, {doctor}; it names each outdated hook and the command that writes it again; until then the node may be updated only partly"
                ),
            )];
        }
    };
    let read = |path: &Path| std::fs::read(path);
    let write = |files: &[(PathBuf, String)]| rewrite_hooks(os, files);
    known
        .iter()
        .filter_map(|r| refresh_one(os, installed, r, given, &read, &write))
        .collect()
}

/// Writes hook scripts: each path with its text.
pub type WriteHooks<'a> = dyn Fn(&[(PathBuf, String)]) -> std::io::Result<()> + 'a;

/// [`refresh`] for the one registration `r` whose hooks call `exe`, with the scripts read through
/// `read` and written through `write`.
pub fn refresh_one(
    os: Os,
    exe: &Path,
    r: &Registration,
    given: &HookFlags,
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
    write: &WriteHooks<'_>,
) -> Option<(Level, String)> {
    let review = review_hooks(os, Path::new(&r.dir), exe, &r.name, given, read);
    let hooks_exe = match &review.state {
        HookState::OtherBinary(exe) => Some(exe.clone()),
        _ => None,
    };
    let why = match review.state {
        HookState::Current => return None,
        HookState::Outdated(files) => match write(&files) {
            Ok(()) => {
                return Some((
                    Level::Info,
                    format!(
                        "unmanaged runner {}: job hooks written again for this version with their settings; its Actions runner needs no restart",
                        r.name
                    ),
                ))
            }
            Err(e) => format!("{e}; as the OS user that owns the files"),
        },
        HookState::OtherBinary(exe) => format!(
            "they call another binary, {}; to make them call this one",
            exe.display()
        ),
        HookState::Missing(files) => {
            let files: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
            format!("missing {};", files.join(", "))
        }
        HookState::NotGenerated(why) => format!("{why}; move it aside first, then"),
        HookState::Unreadable(why) => {
            format!("cannot read {why}; as the OS user that owns the files")
        }
    };
    let other = other_owner(Path::new(&r.dir), exe, hooks_exe.as_deref());
    Some((
        Level::Warn,
        format!(
            "unmanaged runner {}: job hooks not updated: {why} {}",
            r.name,
            add_advice(
                os,
                exe,
                &r.name,
                &r.dir,
                r.ttl_s,
                &review.settings,
                other.as_ref()
            )
        ),
    ))
}

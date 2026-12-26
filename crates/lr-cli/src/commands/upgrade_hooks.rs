//! The job hooks of the unmanaged runners registered in the broker of this machine, as `upgrade`
//! treats them after the binary was replaced: the scripts an earlier version generated are
//! written again with their settings, and for any other a command is printed.

use super::read_cmd::{fetch_runners, is_unmanaged};
use crate::doctor::{broker_db_presence, LocalUnmanaged};
use crate::os_service::Os;
use crate::paths::Layout;
use crate::render::Level;
use crate::unmanaged_hooks::{add_command, review_hooks, rewrite_hooks, HookFlags, HookState};
use lr_proto::RunnerInfo;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

const HUB_WITHIN: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(200);

/// An unmanaged runner registered in the broker of this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// Its name.
    pub name: String,
    /// The directory of the Actions runner.
    pub dir: String,
    /// How long a held slot lives, in seconds.
    pub ttl_s: u64,
}

/// The registrations of the broker of this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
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
        })
    });
    Some(found.collect())
}

/// The registrations in the `broker.db` of the state directory `root`, opened for reading only;
/// none when there is no such file, the cause when it cannot be read.
pub fn from_db(root: &Path) -> Result<Vec<Registration>, String> {
    let db = root.join("broker.db");
    match broker_db_presence(std::fs::metadata(&db).map(|_| ()), &db) {
        None => {}
        Some(LocalUnmanaged::Unreadable(why)) => return Err(why),
        Some(_) => return Ok(Vec::new()),
    }
    let rows = lr_store::SqliteBrokerStore::unmanaged_read_only(&db)
        .map_err(|e| format!("{}: {e}", db.display()))?;
    let found = rows.into_iter().filter_map(|r| {
        Some(Registration {
            name: r.name,
            dir: r.dir?,
            ttl_s: r.ttl_s,
        })
    });
    Ok(found.collect())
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

/// The state directory whose `broker.db` holds the registrations `layout` answers for: the
/// service's when its broker is the OS service (`service`: the service is installed), else its
/// own. `None` when there is nothing to check: the service belongs to another installation, as
/// its `definition` tells, and this one has neither a role nor a hub that uses it.
pub fn hooks_root(layout: &Layout, service: bool, definition: Option<&str>) -> Option<PathBuf> {
    if !layout.broker_is_service_with(service) {
        return Some(layout.root.clone());
    }
    let has_role = || {
        !crate::init::roles(layout).is_empty()
            || !layout.runner_names().is_empty()
            || layout.root.join("hub.db").exists()
    };
    let foreign = layout.broker_service_is_foreign(true, definition);
    (!foreign || has_role()).then(crate::paths::service_root)
}

/// The registrations in the `broker.db` that [`hooks_root`] finds for `layout` on this machine;
/// none when there is nothing to check.
pub fn from_layout_db(layout: &Layout) -> Result<Vec<Registration>, String> {
    let os = Os::current();
    let service = layout.broker_is_service();
    let definition = service
        .then(|| crate::os_service::broker_service_definition(os))
        .flatten();
    hooks_root(layout, service, definition.as_deref()).map_or(Ok(Vec::new()), |root| from_db(&root))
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
    first_known(pool, || from_layout_db(layout), hub.then_some(HUB_WITHIN)).await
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
                    "the job hooks of unmanaged runners were not checked ({why}): if a GitHub Actions runner of this machine is registered with `unmanaged add`, {doctor}; it names each outdated hook and the command that writes it again"
                ),
            )];
        }
    };
    known
        .iter()
        .filter_map(|r| {
            let read = |path: &Path| std::fs::read(path);
            let review = review_hooks(os, Path::new(&r.dir), installed, &r.name, given, &read);
            let why = match review.state {
                HookState::Current => return None,
                HookState::Outdated(files) => match rewrite_hooks(os, &files) {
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
                    let files: Vec<String> =
                        files.iter().map(|p| p.display().to_string()).collect();
                    format!("missing {};", files.join(", "))
                }
                HookState::NotGenerated(why) => format!("{why}; move it aside first, then"),
                HookState::Unreadable(why) => {
                    format!("cannot read {why}; as the OS user that owns the files")
                }
            };
            Some((
                Level::Warn,
                format!(
                    "unmanaged runner {}: job hooks not updated: {why} run: {}",
                    r.name,
                    add_command(os, &r.name, &r.dir, r.ttl_s, &review.settings)
                ),
            ))
        })
        .collect()
}

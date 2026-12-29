//! The other runners of the pool, as `upgrade` shows them: before the change as machines it does
//! not touch, after it as the runners that are still on another version. Each machine runs its
//! own `upgrade`; nothing here changes a remote node.

use super::read_cmd::{fetch_runners, is_unmanaged};
use super::upgrade_cmd::{Version, RECONNECT_WITHIN};
use crate::paths::Layout;
use lr_proto::{RunnerInfo, WireSecret};
use std::collections::BTreeMap;

/// How a runner of the pool can be updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A process on a machine with its own `localrunner upgrade`.
    Native,
    /// A runner in a container: its image is rebuilt or replaced by hand.
    Container,
    /// The runner row does not say; the broker keeps no container flag the CLI can read.
    Unknown,
}

/// A runner of another installation, as the brokers list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolRunner {
    /// Its name.
    pub name: String,
    /// The machine it reports.
    pub machine: Option<String>,
    /// Its `localrunner` version, when it reports one.
    pub version: Option<String>,
    /// Whether it is connected.
    pub online: bool,
    /// How it is updated.
    pub kind: Kind,
    /// Its declared secrets that have no value now, as (name, source); a `keychain` source is
    /// never listed because this build does not read it.
    pub unset_secrets: Vec<(String, String)>,
}

const LOCAL: &str = "local:";

/// Whether `row` is runner `name` of this installation: the broker lists it as `name`, or as
/// `local:name` when it connected over local IPC, and its machine is this host's (`local:...`)
/// or not reported.
pub fn is_own(row: &PoolRunner, name: &str) -> bool {
    let here = row.machine.as_deref().is_none_or(|m| m.starts_with(LOCAL));
    here && is_own_name(&row.name, name)
}

/// Whether the broker's name `listed` of a runner is runner `name` of this installation: `name`
/// itself, or `local:name` when it connected over local IPC.
pub fn is_own_name(listed: &str, name: &str) -> bool {
    listed == name || listed.strip_prefix(LOCAL) == Some(name)
}

/// The secrets of `secrets` that have no value now, as (name, source); a `keychain` source is
/// left out because this build does not read it.
pub fn unset(secrets: &BTreeMap<String, WireSecret>) -> Vec<(String, String)> {
    secrets
        .iter()
        .filter(|(_, s)| !s.set && s.source != "keychain")
        .map(|(n, s)| (n.clone(), s.source.clone()))
        .collect()
}

/// The runners of the brokers the hub knows, without those of this installation named in `own`
/// (see [`is_own`]) and without the unmanaged runners, which run no `localrunner` to upgrade.
pub fn rows(infos: impl IntoIterator<Item = RunnerInfo>, own: &[String]) -> Vec<PoolRunner> {
    infos
        .into_iter()
        .filter(|r| !is_unmanaged(r))
        .map(|r| PoolRunner {
            unset_secrets: unset(&r.caps.secrets),
            name: r.name,
            machine: r.caps.machine.map(|m| m.0),
            version: r.caps.version,
            online: r.online,
            kind: Kind::Unknown,
        })
        .filter(|r| !own.iter().any(|n| is_own(r, n)))
        .collect()
}

/// Every runner the brokers known to the hub of this OS user list, this installation's
/// included; empty without a hub or a broker.
pub async fn all_runners(layout: &Layout) -> Vec<PoolRunner> {
    let Ok(client) = super::jobs::hub(layout).await else {
        return Vec::new();
    };
    let fetched = fetch_runners(&client, None).await;
    client.close().await;
    match fetched {
        Ok((per, _)) => rows(per.into_iter().flat_map(|(_, runners)| runners), &[]),
        Err(_) => Vec::new(),
    }
}

/// The pool as the hub of this OS user sees it, without the runners of this installation;
/// empty without a hub or a broker.
pub async fn pool(layout: &Layout) -> Vec<PoolRunner> {
    let own = layout.runner_names();
    let mut all = all_runners(layout).await;
    all.retain(|r| !own.iter().any(|n| is_own(r, n)));
    all
}

/// Whether restarted runner `name` is back: listed in `now` online on version `new`, or online
/// on another version it reports.
pub fn reconnected(now: &[PoolRunner], name: &str, new: &str) -> Reconnected {
    let online: Vec<&PoolRunner> = now.iter().filter(|r| is_own(r, name) && r.online).collect();
    if online.iter().any(|r| r.version.as_deref() == Some(new)) {
        return Reconnected::Yes;
    }
    match online.iter().find_map(|r| r.version.clone()) {
        Some(v) => Reconnected::OtherVersion(v),
        None => Reconnected::No,
    }
}

fn describe(r: &PoolRunner) -> String {
    let version = r.version.as_deref().unwrap_or("unknown");
    let online = if r.online { "" } else { ", offline" };
    match r.machine.as_deref() {
        Some(machine) => format!("  {} on {machine}: version {version}{online}", r.name),
        None => format!(
            "  {}: version {version}{online} (joined from another machine), run `localrunner upgrade` there",
            r.name
        ),
    }
}

/// The line about the online runners of `pool` that report no names of secrets and variables
/// (a version before 0.18.0, or none): orders that need them are not matched against those
/// runners. Empty when every online runner reports them.
pub fn unreported_names_lines(pool: &[PoolRunner]) -> Vec<String> {
    let silent = unreported_names(pool);
    if silent.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "runners that do not report the names of secrets and variables, so an order that needs them is not checked against them (upgrade them): {}",
        silent.join(", ")
    )]
}

fn unreported_names(pool: &[PoolRunner]) -> Vec<String> {
    pool.iter()
        .filter(|r| r.online && !r.version.as_deref().is_some_and(lr_proto::reports_names))
        .map(|r| r.name.clone())
        .collect()
}

fn unreported_plan_lines(pool: &[PoolRunner]) -> Vec<String> {
    let silent = unreported_names(pool);
    if silent.is_empty() {
        return Vec::new();
    }
    let mut out = vec![
        "runners that do not report the names of secrets and variables (upgrade them):".into(),
    ];
    out.extend(super::upgrade_jobs::listed(&silent));
    out.push("  orders that need them are not checked against these runners".into());
    out
}

/// The plan's lines about the other runners that are not on `new`, the version being installed:
/// who they are and that this command leaves them alone. Empty when there are none.
pub fn plan_lines(pool: &[PoolRunner], new: &str) -> Vec<String> {
    let behind = behind(pool, new);
    if behind.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!(
        "other runners of the pool (not touched; each machine runs its own `localrunner upgrade` to {new}):"
    )];
    out.extend(behind.iter().map(describe));
    out.extend(unreported_plan_lines(&behind));
    out
}

/// The joined runners in `infos` of the broker of this machine that its `policy` does not allow in
/// `[[remote_runner]]`; those of this installation (`own`, by name) are left out.
pub fn joined_runners(infos: &[RunnerInfo], policy: &str, own: &[String]) -> Vec<String> {
    let allowed = lr_broker::policy::load(policy)
        .map(|file| file.remote_runners)
        .unwrap_or_default();
    infos
        .iter()
        .filter(|r| r.kind == Some(lr_proto::RunnerKind::Joined))
        .filter(|r| !allowed.contains(&r.name) && !own.contains(&r.name))
        .map(|r| r.name.clone())
        .collect()
}

/// The plan's lines about the `joined` runners of the broker of this machine: from `new` it refuses
/// those of other machines. A broker of an older version keeps no address of a runner, so all of
/// them are named. Empty when there are none.
pub fn refusal_lines(joined: &[String], new: &str) -> Vec<String> {
    if joined.len() < usize::MAX {
        return Vec::new();
    }
    let mut out = vec![format!(
        "warning: a broker of version {new} serves only the runners of its own machine (WSL, its virtual machines and containers included). These joined it over the network, and those on other machines will be refused:"
    )];
    out.extend(super::upgrade_jobs::listed(joined));
    out.push(
        "  their keys stay, but the result of an order that runs there now is lost: let it end first"
            .into(),
    );
    out.push("  on each such machine install a broker and add it to the hub (localrunner hub join), or after this upgrade allow the runner here: localrunner policy allow-remote-runner <runner>".into());
    out
}

/// The runners of `pool` that are not on version `new`.
fn behind(pool: &[PoolRunner], new: &str) -> Vec<PoolRunner> {
    pool.iter()
        .filter(|r| r.version.as_deref() != Some(new))
        .cloned()
        .collect()
}

/// Why the version this binary is refuses to start runner `name` of `layout`, with the way out;
/// `None` when it is not refused (spec 3.12).
pub fn runner_refusal(layout: &Layout, name: &str) -> Option<String> {
    crate::doctor::same_user_verdict(layout, crate::doctor::runner_allows_same_user(layout, name))
        .err()
}

/// Why the configuration of runner `name` does not load with this binary (a key it requires
/// and the file lacks, for example); `None` when it loads or the runner has no file.
pub fn config_refusal(layout: &Layout, name: &str) -> Option<String> {
    let path = crate::build::runner_config_path(layout, name, None)?;
    let text = std::fs::read_to_string(&path).ok()?;
    crate::runner_config::RunnerConfig::parse(
        &text,
        Some(name),
        name,
        layout.runner_dir(name),
        crate::host::resources(),
    )
    .err()
    .map(|e| format!("{}: {e}", path.display()))
}

/// What the control channel of a restarted runner of this installation said, asked on a node
/// without a hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAnswer {
    /// The runner answered.
    Link {
        /// Whether it has a welcomed session with its broker.
        connected: bool,
        /// Its `localrunner` version; `None` from a build that does not report it.
        version: Option<String>,
        /// Its declared secrets that have no value now, as (name, source).
        unset_secrets: Vec<(String, String)>,
    },
    /// Nothing answered on the channel now; a runner that is still starting looks like this.
    Silent,
    /// The channel cannot answer this user, for this reason.
    Unaskable(String),
}

/// What a failed connection to a runner's control channel says: `error` is why it failed.
pub fn channel_failure(error: &str) -> LinkAnswer {
    match super::admin_cmd::access_denied(error) || error.contains("untrusted_server") {
        true => LinkAnswer::Unaskable(format!("its control channel cannot be accessed ({error})")),
        false => LinkAnswer::Silent,
    }
}

/// What `answer` tells of a restarted runner that is to be on version `new`, and whether that
/// is final: an answer that is not may change while the runner starts.
pub fn asked(answer: LinkAnswer, new: &str) -> (Reconnected, bool) {
    match answer {
        LinkAnswer::Link {
            connected: true,
            version: Some(v),
            ..
        } if v == new => (Reconnected::Yes, true),
        LinkAnswer::Link {
            connected: true,
            version: Some(v),
            ..
        } => (Reconnected::OtherVersion(v), true),
        LinkAnswer::Link {
            connected: true,
            version: None,
            ..
        } => (
            Reconnected::Unasked("its control channel does not report a version".into()),
            true,
        ),
        LinkAnswer::Link {
            connected: false, ..
        } => (Reconnected::No, false),
        LinkAnswer::Unaskable(why) => (Reconnected::Unasked(why), true),
        LinkAnswer::Silent => (
            Reconnected::Unasked(format!(
                "its control channel did not answer within {} s",
                RECONNECT_WITHIN.as_secs()
            )),
            false,
        ),
    }
}

/// Whether a runner that `upgrade` restarted came back to its broker on the new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconnected {
    /// It is online on the new version.
    Yes,
    /// It did not come back within the wait.
    No,
    /// It did not come back, and the new version refuses to start it, for this reason.
    Refused(String),
    /// It is online, but on this other version.
    OtherVersion(String),
    /// The check could not read the pool (the broker answered late or not at all), so it is
    /// not known whether the runner is back.
    Unread(String),
    /// There is no hub and the runner itself could not tell, for this reason.
    Unasked(String),
}

/// The lines about the secrets that a runner `upgrade` restarted has no value for now, read from
/// what the runner itself reported to its broker after the restart (so a unit's environment
/// file counts the same as the shell): names and sources only, never values. A runner that did
/// not come back is not judged here.
pub fn unset_secret_lines(
    listed: &[PoolRunner],
    restarted: &[(String, Reconnected)],
) -> Vec<String> {
    let mut out = Vec::new();
    for (name, back) in restarted {
        if !matches!(back, Reconnected::Yes | Reconnected::OtherVersion(_)) {
            continue;
        }
        let Some(row) = listed.iter().find(|r| is_own(r, name) && r.online) else {
            continue;
        };
        out.extend(secret_lines(name, &row.unset_secrets));
    }
    out
}

/// The secret lines of a node without a hub: every row of `listed` is what a restarted runner
/// said on its own control channel, so it counts whatever its link to the broker and its
/// version.
pub fn told_secret_lines(listed: &[PoolRunner]) -> Vec<String> {
    listed
        .iter()
        .flat_map(|r| secret_lines(&r.name, &r.unset_secrets))
        .collect()
}

fn secret_lines<'a>(
    name: &'a str,
    unset: &'a [(String, String)],
) -> impl Iterator<Item = String> + 'a {
    unset.iter().map(move |(secret, source)| {
        format!(
            "runner {name}: secret {secret} (source {source}) has no value after the restart; jobs that need it will not start here (see `localrunner doctor`, store a value with `localrunner secret set {name} {secret}`)"
        )
    })
}

/// Whether `a` and `b` are rows of the same runner: the same name on the same machine.
pub fn same_runner(a: &PoolRunner, b: &PoolRunner) -> bool {
    a.name == b.name && a.machine == b.machine
}

fn place(r: &PoolRunner) -> String {
    match r.machine.as_deref() {
        Some(machine) => format!("{} on {machine}", r.name),
        None => format!("{} (joined from another machine)", r.name),
    }
}

/// The report's lines after the replacement: the runners of this installation that `upgrade`
/// restarted and that did not reconnect within the wait, then the runners of `pool` (read
/// after the restart) that are not on the new version and what to do about each, then the
/// runners of `unread`, which were online before and have not come back, so their version is
/// not known. A runner of `restarted` is left out of `pool`.
pub fn report_lines(
    pool: &[PoolRunner],
    unread: &[PoolRunner],
    restarted: &[(String, Reconnected)],
    new: &Version,
    protocol_changed: bool,
) -> Vec<String> {
    let mut lost: Vec<String> = restarted
        .iter()
        .filter_map(|(name, back)| match back {
            Reconnected::Yes => None,
            Reconnected::No => Some(format!(
                "{name}: did not reconnect within {} s after the restart; check it: localrunner doctor",
                RECONNECT_WITHIN.as_secs()
            )),
            Reconnected::Refused(why) => Some(format!(
                "{name}: did not reconnect within {} s after the restart: {why}",
                RECONNECT_WITHIN.as_secs()
            )),
            Reconnected::Unread(why) => Some(format!(
                "{name}: not known whether it reconnected: the check could not read the pool within {} s ({why}); look at it: localrunner runners",
                RECONNECT_WITHIN.as_secs()
            )),
            Reconnected::Unasked(why) => Some(format!(
                "{name}: not known whether it reconnected: there is no hub, and {why}; check it: localrunner doctor"
            )),
            Reconnected::OtherVersion(v) => Some(format!(
                "{name}: reconnected on version {v}, not {}; check which binary it runs: localrunner doctor",
                new.text
            )),
        })
        .collect();
    let mut out = Vec::new();
    let mut others = behind(pool, &new.text);
    others.retain(|r| !restarted.iter().any(|(n, _)| is_own(r, n)));
    for r in &others {
        let place = place(r);
        if r.kind == Kind::Container {
            out.push(format!(
                "{place}: not updated: runs in a container, manual step (replace its image or run `localrunner upgrade --compose FILE` there)"
            ));
        } else if !r.online {
            out.push(format!(
                "{place}: not updated: offline; run `localrunner upgrade` there when it is back"
            ));
        } else {
            let was = r.version.as_deref().unwrap_or("an unknown version");
            out.push(format!(
                "{place}: still on {was}; run `localrunner upgrade` there"
            ));
        }
    }
    out.extend(unread.iter().map(|r| {
        format!(
            "{}: its version could not be read again (not back online within {} s); look at it: localrunner runners",
            place(r),
            RECONNECT_WITHIN.as_secs()
        )
    }));
    if protocol_changed && !out.is_empty() {
        out.push(
            "the major protocol version changed: these runners cannot work with this node until they are upgraded"
                .into(),
        );
    }
    let unreported = if lr_proto::reports_names(&new.text) {
        unreported_names_lines(&others)
    } else {
        Vec::new()
    };
    out.extend(unreported);
    lost.append(&mut out);
    lost
}

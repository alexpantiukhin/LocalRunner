use super::admission::AdmissionSection;
use super::error::{header_line_at, line_of, PolicyError};
use super::listen::{networks, ListenSection};
use super::resources::ResourcesSection;
use super::rules::{build, default_rules, RawRule, RuleEntry};
use super::sections::{
    CacheSection, CancelSection, ClientsSection, CommandMode, CommandsSection, GraceSection,
    HistorySection, JoinSection, LimitsSection, LocalUserEntry, OrphansSection, PoolSection,
    QueueSection, RawLocalUser, RawRemoteRunner, ResultsSection, RoutingSection, SaturationSection,
    SecretsSection, ServicesSection, VisibilitySection,
};
use lr_core::{NamedNetworks, PoolLimits};
use lr_proto::SettingsUpdate;
use serde::Deserialize;
use std::ops::Range;
use toml::Spanned;

/// One `[[shared]]` block: the client labels and runner names that can reach one shared disk.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedBlock {
    /// `members`: names of clients (their labels) and runners, the relation is transitive
    /// inside the block.
    pub members: Vec<String>,
}

impl PolicyFile {
    /// The `[[shared]]` blocks as sets of names, for the broker's [`lr_core::Site`].
    pub fn shared_sets(&self) -> Vec<std::collections::BTreeSet<String>> {
        self.shared
            .iter()
            .map(|b| b.members.iter().cloned().collect())
            .collect()
    }
}

/// What the broker host has, for the parts of `[pool]` the owner leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostResources {
    /// Total memory of the host in MB.
    pub mem_mb: u64,
    /// Number of CPU cores of the host.
    pub cpu: u32,
}

/// A loaded and validated `policy.toml` of the broker (spec 3.5): one field per table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyFile {
    /// `[queue]`.
    pub queue: QueueSection,
    /// `[[rule]]` in file order; the default `ci-first` rule when the file has none, nothing
    /// for `rule = []`.
    pub rules: Vec<RuleEntry>,
    /// `[clients]`.
    pub clients: ClientsSection,
    /// `[join]`.
    pub join: JoinSection,
    /// `[orphans]`.
    pub orphans: OrphansSection,
    /// `[grace]`.
    pub grace: GraceSection,
    /// `[results]`.
    pub results: ResultsSection,
    /// `[listen]`; `policy reload` rebinds the network listener to it.
    pub listen: ListenSection,
    /// `[networks]`: name to ranges; `policy reload` applies it to new connections and orders;
    /// default none.
    pub networks: NamedNetworks,
    /// `[[shared]]` blocks; `policy reload` applies them to new orders; default none.
    pub shared: Vec<SharedBlock>,
    /// `[[local_user]]` in file order; default none (the installer writes the first entry).
    pub local_users: Vec<LocalUserEntry>,
    /// The names of `[[remote_runner]]`: runners of other machines the owner allows, though a
    /// broker serves the runners of its own machine; default none.
    pub remote_runners: Vec<String>,
    /// `[cancel]`.
    pub cancel: CancelSection,
    /// `[secrets]`.
    pub secrets: SecretsSection,
    /// `[pool]`.
    pub pool: PoolSection,
    /// `[limits]`.
    pub limits: LimitsSection,
    /// `[routing]`.
    pub routing: RoutingSection,
    /// `[history]`.
    pub history: HistorySection,
    /// `[saturation]`.
    pub saturation: SaturationSection,
    /// `[cache]`.
    pub cache: CacheSection,
    /// `[services]`.
    pub services: ServicesSection,
    /// `[visibility]`.
    pub visibility: VisibilitySection,
    /// `[commands]`.
    pub commands: CommandsSection,
    /// `[admission]`.
    pub admission: AdmissionSection,
    /// `[resources]`; `None` when the table is absent.
    pub resources: Option<ResourcesSection>,
    /// `accepted_risks`: the risks the owner knows and accepts; each silences its one warning
    /// and is listed by `policy check` as accepted. Names: [`ACCEPTABLE_RISKS`].
    pub accepted_risks: Vec<String>,
}

/// The names `accepted_risks` may hold: `same-os-user` (the broker and a runner under one OS
/// user while a job may run any command, spec 3.12).
pub const ACCEPTABLE_RISKS: [&str; 1] = ["same-os-user"];

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawFile {
    queue: QueueSection,
    rule: Option<Vec<Spanned<RawRule>>>,
    clients: ClientsSection,
    join: JoinSection,
    orphans: OrphansSection,
    grace: GraceSection,
    results: ResultsSection,
    listen: ListenSection,
    #[serde(deserialize_with = "networks")]
    networks: NamedNetworks,
    shared: Vec<Spanned<SharedBlock>>,
    local_user: Vec<Spanned<RawLocalUser>>,
    remote_runner: Vec<Spanned<RawRemoteRunner>>,
    cancel: CancelSection,
    secrets: SecretsSection,
    pool: PoolSection,
    limits: LimitsSection,
    routing: RoutingSection,
    history: HistorySection,
    saturation: SaturationSection,
    cache: CacheSection,
    services: ServicesSection,
    visibility: VisibilitySection,
    commands: CommandsSection,
    admission: AdmissionSection,
    resources: Option<ResourcesSection>,
    accepted_risks: Vec<String>,
}

fn entry_line(text: &str, span: Range<usize>, table: &str) -> Option<usize> {
    let start = span.start.min(text.len());
    match header_line_at(text, start) {
        Some((line, name)) if name == table => Some(line),
        _ => Some(line_of(text, start)),
    }
}

/// Parses and checks `policy.toml`. An empty text gives the defaults. Unknown tables and keys,
/// wrong types and invalid values are refused with the table, key and line.
pub fn load(text: &str) -> Result<PolicyFile, PolicyError> {
    let raw: RawFile = toml::from_str(text).map_err(|e| PolicyError::from_toml(&e, text))?;
    let rules = match raw.rule {
        None => default_rules(),
        Some(rules) => build(
            rules
                .into_iter()
                .map(|s| {
                    let line = entry_line(text, s.span(), "rule");
                    (s.into_inner(), line)
                })
                .collect(),
        )?,
    };
    if let Some(unknown) = raw
        .accepted_risks
        .iter()
        .find(|r| !ACCEPTABLE_RISKS.contains(&r.as_str()))
    {
        return Err(PolicyError {
            table: None,
            key: Some("accepted_risks".into()),
            line: None,
            message: format!(
                "`{unknown}` is not a risk that can be accepted; known: {}",
                ACCEPTABLE_RISKS.join(", ")
            ),
        });
    }
    let mut local_users: Vec<LocalUserEntry> = Vec::with_capacity(raw.local_user.len());
    for spanned in raw.local_user {
        let line = entry_line(text, spanned.span(), "local_user");
        let user = LocalUserEntry::from(spanned.into_inner());
        if local_users.iter().any(|u| u.name == user.name) {
            return Err(PolicyError::at(
                "local_user",
                Some("name"),
                line,
                format!("local user `{}` is listed twice", user.name),
            ));
        }
        local_users.push(user);
    }
    let mut remote_runners: Vec<String> = Vec::with_capacity(raw.remote_runner.len());
    for spanned in raw.remote_runner {
        let line = entry_line(text, spanned.span(), "remote_runner");
        let name = spanned.into_inner().into_name();
        if remote_runners.contains(&name) {
            return Err(PolicyError::at(
                "remote_runner",
                Some("name"),
                line,
                format!("runner `{name}` is listed twice"),
            ));
        }
        remote_runners.push(name);
    }
    let mut shared: Vec<SharedBlock> = Vec::with_capacity(raw.shared.len());
    for spanned in raw.shared {
        let line = entry_line(text, spanned.span(), "shared");
        let block = spanned.into_inner();
        if block.members.iter().any(|m| m.trim().is_empty()) {
            return Err(PolicyError::at(
                "shared",
                Some("members"),
                line,
                "a member name is empty".into(),
            ));
        }
        let distinct: std::collections::BTreeSet<&String> = block.members.iter().collect();
        if distinct.len() < 2 {
            return Err(PolicyError::at(
                "shared",
                Some("members"),
                line,
                "a block names at least two different members".into(),
            ));
        }
        shared.push(block);
    }
    Ok(PolicyFile {
        queue: raw.queue,
        rules,
        clients: raw.clients,
        join: raw.join,
        orphans: raw.orphans,
        grace: raw.grace,
        results: raw.results,
        listen: raw.listen,
        networks: raw.networks,
        shared,
        local_users,
        remote_runners,
        cancel: raw.cancel,
        secrets: raw.secrets,
        pool: raw.pool,
        limits: raw.limits,
        routing: raw.routing,
        history: raw.history,
        saturation: raw.saturation,
        cache: raw.cache,
        services: raw.services,
        visibility: raw.visibility,
        commands: raw.commands,
        admission: raw.admission,
        resources: raw.resources,
        accepted_risks: raw.accepted_risks,
    })
}

impl Default for PolicyFile {
    fn default() -> Self {
        load("").expect("the empty policy is valid")
    }
}

impl PoolSection {
    /// The name shown to people: `name`, `default` where it is left out or blank.
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("default")
    }

    /// The pool budget: the owner's numbers, the host's totals where they are left out.
    pub fn limits(&self, host: &HostResources) -> PoolLimits {
        PoolLimits {
            mem_mb: self.mem_mb.map_or(host.mem_mb, |v| v.get()),
            cpu: self.cpu.map_or(host.cpu, |v| v.get()),
            exclusive_tags: self.exclusive_tags.clone(),
        }
    }
}

impl PolicyFile {
    /// Whether the owner accepted the risk `name` in `accepted_risks`.
    pub fn accepts(&self, name: &str) -> bool {
        self.accepted_risks.iter().any(|r| r == name)
    }

    /// Secret names `label` may request: the first `[[secrets.allow]]` entry of the label;
    /// none without an entry.
    pub fn secrets_allowed(&self, label: &str) -> &[String] {
        self.secrets
            .allow
            .iter()
            .find(|e| e.label == label)
            .map_or(&[], |e| e.names.as_slice())
    }

    /// Whether `label` may request service `name`: any service without `[[services.allow]]`,
    /// else only names of the first entry of the label.
    pub fn service_allowed(&self, label: &str, name: &str) -> bool {
        if self.services.allow.is_empty() {
            return true;
        }
        self.services
            .allow
            .iter()
            .find(|e| e.label == label)
            .is_some_and(|e| e.names.iter().any(|n| n == name))
    }

    /// Command mode of a client: the first matching `[[commands.client]]`, else the default.
    pub fn command_mode(&self, key: &str, label: &str) -> CommandMode {
        self.commands
            .client
            .iter()
            .find(|c| c.matches(key, label))
            .map_or(self.commands.default, |c| c.mode)
    }

    /// The `[grace]` settings the broker sends to its runners.
    pub fn settings_update(&self) -> SettingsUpdate {
        SettingsUpdate {
            broker_lost_kill_s: Some(self.grace.lost_min.get().saturating_mul(60)),
        }
    }
}

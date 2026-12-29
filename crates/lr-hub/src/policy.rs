//! `hub-policy.toml` (spec 3.5): which known broker gets an order and how long an order waits
//! in the outbox.

use crate::removed;
use crate::stage::{parse_stages, RawStage, Stage};
use lr_core::{Condition, QueueEntry, RawWhen, RunnerStage};
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Largest `query_timeout_s` and `query_retry_s`: one hour.
pub const MAX_QUERY_S: u64 = 3600;
/// Largest `query_attempts`.
pub const MAX_QUERY_ATTEMPTS: u32 = 100;
/// Largest `ttl_hours`: one year.
pub const MAX_TTL_HOURS: u64 = 8760;

/// A `[[brokers.rule]]`: what orders matching `when` choose differently from `[brokers]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRule {
    /// Name of the rule; unique.
    pub name: Option<String>,
    /// The orders the rule applies to; names no attribute a broker supplies.
    pub when: Condition,
    /// Replaces `[brokers] order`.
    pub order: Option<Vec<String>>,
    /// Replaces the whole list `[[brokers.stage]]`.
    pub stages: Option<Vec<Stage>>,
}

/// How brokers are chosen for one order: `[brokers]` with the matching rule applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preference<'a> {
    /// Name of the matching rule, else its 1-based number; `None` when no rule matched.
    pub rule: Option<String>,
    /// Broker names in order of preference.
    pub order: &'a [String],
    /// The comparisons, the first one deciding first; brokers equal on all go by `order`.
    pub stages: Cow<'a, [Stage]>,
    /// Whether the policy sets the stages; the defaults say nothing about the runners inside a
    /// broker.
    pub configured: bool,
}

impl Preference<'_> {
    /// The stages a broker orders its suitable runners by; empty when the policy sets none, so
    /// the broker orders them by its own policy.
    pub fn runner_stages(&self) -> Vec<RunnerStage> {
        match self.configured {
            true => self.stages.iter().filter_map(Stage::for_runners).collect(),
            false => Vec::new(),
        }
    }
}

/// `[brokers] zone_query`: zones one after another or all at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneQuery {
    /// Query the next zone only when the nearer one had no suitable broker (the default).
    Sequential,
    /// Query every allowed zone at once; the choice still follows the stages.
    All,
}

/// `[outbox] on_expire`: what happens to an order that waited `ttl_hours` without `Accepted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnExpire {
    /// The order is rejected with `rejected_outbox_expired` (the default).
    Fail,
    /// The order keeps waiting.
    Keep,
}

/// `[brokers]` of `hub-policy.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokersPolicy {
    /// Broker names in order of preference; brokers not named follow by name.
    pub order: Vec<String>,
    /// `[[brokers.stage]]` in file order; `None` when the file does not set them, which means
    /// [`Stage::defaults`].
    pub stages: Option<Vec<Stage>>,
    /// `[[brokers.rule]]` in file order; the first match wins.
    pub rules: Vec<HubRule>,
    /// Seconds to wait for a capabilities reply (default 3).
    pub query_timeout_s: u64,
    /// Attempts of the whole choice, the first included (default 3).
    pub query_attempts: u32,
    /// Zones one after another or all at once.
    pub zone_query: ZoneQuery,
    /// Seconds between attempts (default 5).
    pub query_retry_s: u64,
}

impl BrokersPolicy {
    /// The preference for `entry`: the first matching rule, with the fields it does not set
    /// taken from `[brokers]`.
    pub fn preference(&self, entry: &QueueEntry) -> Preference<'_> {
        let found = self
            .rules
            .iter()
            .enumerate()
            .find(|(_, r)| r.when.matches(&entry.order, &entry.client));
        let rule = found.map(|(_, r)| r);
        Preference {
            rule: found.map(|(i, r)| rule_name(r.name.as_deref(), i)),
            order: rule.and_then(|r| r.order.as_deref()).unwrap_or(&self.order),
            stages: rule
                .and_then(|r| r.stages.as_deref())
                .or(self.stages.as_deref())
                .map_or_else(|| Cow::Owned(Stage::defaults()), Cow::Borrowed),
            configured: self.stages.is_some() || rule.is_some_and(|r| r.stages.is_some()),
        }
    }
}

pub(crate) fn rule_name(name: Option<&str>, index: usize) -> String {
    name.map_or_else(|| (index + 1).to_string(), str::to_string)
}

/// `[outbox]` of `hub-policy.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxPolicy {
    /// Hours an order waits for a broker's `Accepted` (default 24).
    pub ttl_hours: u64,
    /// What happens after `ttl_hours`.
    pub on_expire: OnExpire,
}

/// The whole `hub-policy.toml`; an empty file gives [`HubPolicy::default`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubPolicy {
    /// `[brokers]`.
    pub brokers: BrokersPolicy,
    /// `[outbox]`.
    pub outbox: OutboxPolicy,
    /// `profiles_dir`: the folder of the hub layer files; `None` leaves the default one.
    pub profiles_dir: Option<std::path::PathBuf>,
}

impl Default for HubPolicy {
    fn default() -> HubPolicy {
        HubPolicy {
            profiles_dir: None,
            brokers: BrokersPolicy {
                order: Vec::new(),
                stages: None,
                rules: Vec::new(),
                query_timeout_s: 3,
                query_attempts: 3,
                zone_query: ZoneQuery::Sequential,
                query_retry_s: 5,
            },
            outbox: OutboxPolicy {
                ttl_hours: 24,
                on_expire: OnExpire::Fail,
            },
        }
    }
}

/// Why `hub-policy.toml` was refused; the text names the table, the key and the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubPolicyError(pub String);

impl fmt::Display for HubPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hub-policy.toml: {}", self.0)
    }
}

impl std::error::Error for HubPolicyError {}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawFile {
    profiles_dir: Option<std::path::PathBuf>,
    #[serde(default)]
    brokers: RawBrokers,
    #[serde(default)]
    outbox: RawOutbox,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawBrokers {
    order: Option<Vec<String>>,
    stage: Option<Vec<RawStage>>,
    strategy: Option<toml::Value>,
    balance_metric: Option<toml::Value>,
    balance_window: Option<toml::Value>,
    broker_zone_order: Option<toml::Value>,
    rule: Option<Vec<RawHubRule>>,
    query_timeout_s: Option<u64>,
    query_attempts: Option<u32>,
    zone_query: Option<String>,
    query_retry_s: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHubRule {
    name: Option<String>,
    #[serde(default)]
    when: RawWhen,
    order: Option<Vec<String>>,
    stage: Option<Vec<RawStage>>,
    strategy: Option<toml::Value>,
    balance_metric: Option<toml::Value>,
    balance_window: Option<toml::Value>,
    broker_zone_order: Option<toml::Value>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawOutbox {
    ttl_hours: Option<u64>,
    on_expire: Option<String>,
}

fn bad(key: &str, why: impl fmt::Display) -> HubPolicyError {
    HubPolicyError(format!("{key}: {why}"))
}

fn ranged<T: PartialOrd + Copy + fmt::Display>(
    key: &str,
    value: Option<T>,
    default: T,
    min: T,
    max: T,
) -> Result<T, HubPolicyError> {
    let v = value.unwrap_or(default);
    if v < min || v > max {
        return Err(bad(key, format!("{v} is outside {min}..={max}")));
    }
    Ok(v)
}

fn broker_order(key: &str, order: Vec<String>) -> Result<Vec<String>, HubPolicyError> {
    let mut seen = BTreeSet::new();
    for name in &order {
        if name.trim().is_empty() || !seen.insert(name.as_str()) {
            return Err(bad(
                key,
                format!("broker name `{name}` is empty or repeated"),
            ));
        }
    }
    Ok(order)
}

impl RawBrokers {
    fn old_keys(&self) -> removed::OldKeys {
        removed::OldKeys {
            strategy: self.strategy.clone(),
            balance_metric: self.balance_metric.clone(),
            balance_window: self.balance_window.clone(),
            broker_zone_order: self.broker_zone_order.clone(),
        }
    }
}

type OldPlaces = (removed::OldKeys, Vec<(Option<String>, removed::OldKeys)>);

fn old_places(brokers: &RawBrokers) -> OldPlaces {
    let rules = brokers.rule.iter().flatten();
    (
        brokers.old_keys(),
        rules.map(|r| (r.name.clone(), r.old_keys())).collect(),
    )
}

fn read(text: &str) -> Result<RawFile, HubPolicyError> {
    toml::from_str(text).map_err(|e| HubPolicyError(e.to_string()))
}

fn top_stages(raw: Option<Vec<RawStage>>) -> Result<Option<Vec<Stage>>, HubPolicyError> {
    raw.map(parse_stages)
        .transpose()
        .map_err(|e| bad("[brokers]", e))
}

/// The stages that do the same as the keys that `[[brokers.stage]]` replaced, for each place of
/// the file that has any; `None` when it has none. Only the shape of the rest is checked.
pub fn removed_key_stages(text: &str) -> Result<Option<removed::Replacement>, HubPolicyError> {
    let raw = read(text)?;
    let (old, rules) = old_places(&raw.brokers);
    let stages = top_stages(raw.brokers.stage)?;
    Ok(removed::replacement(&old, &rules, stages.as_deref()))
}

impl RawHubRule {
    fn old_keys(&self) -> removed::OldKeys {
        removed::OldKeys {
            strategy: self.strategy.clone(),
            balance_metric: self.balance_metric.clone(),
            balance_window: self.balance_window.clone(),
            broker_zone_order: self.broker_zone_order.clone(),
        }
    }
}

fn hub_rules(raw: Vec<RawHubRule>) -> Result<Vec<HubRule>, HubPolicyError> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut rules = Vec::with_capacity(raw.len());
    for (index, raw) in raw.into_iter().enumerate() {
        let shown = rule_name(raw.name.as_deref(), index);
        let key = |field: &str| format!("[[brokers.rule]] {shown}: {field}");
        if let Some(name) = &raw.name {
            if name.trim().is_empty() {
                return Err(bad(
                    &key("name"),
                    "must not be empty; omit it to use the number",
                ));
            }
            if let Some(first) = seen.insert(name.clone(), index) {
                return Err(bad(
                    "[[brokers.rule]] name",
                    format!("`{name}` is used by rules {} and {}", first + 1, index + 1),
                ));
            }
        }
        let when = raw
            .when
            .into_condition()
            .map_err(|e| bad(&key("when"), e))?;
        let trusted = when.trusted_names();
        if !trusted.is_empty() {
            return Err(bad(
                &key("when"),
                format!(
                    "{} is supplied by a broker and cannot be used in a hub rule",
                    trusted.join(", ")
                ),
            ));
        }
        if raw.order.is_none() && raw.stage.is_none() {
            return Err(bad(
                &format!("[[brokers.rule]] {shown}"),
                "sets neither order nor stage",
            ));
        }
        rules.push(HubRule {
            when,
            order: raw
                .order
                .map(|o| broker_order(&key("order"), o))
                .transpose()?,
            stages: raw
                .stage
                .map(parse_stages)
                .transpose()
                .map_err(|e| bad(&format!("[[brokers.rule]] {shown}"), e))?,
            name: raw.name,
        });
    }
    Ok(rules)
}

/// Parses `hub-policy.toml`. An unknown table or key, a wrong type or a value out of range is
/// refused with the table, the key and the line, a key that `[[brokers.stage]]` replaced with
/// the equivalent stages; missing keys take their defaults.
pub fn parse_hub_policy(text: &str) -> Result<HubPolicy, HubPolicyError> {
    let raw = read(text)?;
    let (old, old_rules) = old_places(&raw.brokers);
    let d = HubPolicy::default();
    let order = broker_order("[brokers] order", raw.brokers.order.unwrap_or_default())?;
    let stages = top_stages(raw.brokers.stage)?;
    if let Some(found) = removed::replacement(&old, &old_rules, stages.as_deref()) {
        return Err(HubPolicyError(removed::refusal(&old, &old_rules, &found)));
    }
    let zone_query = match raw.brokers.zone_query.as_deref() {
        None | Some("sequential") => ZoneQuery::Sequential,
        Some("all") => ZoneQuery::All,
        Some(other) => {
            return Err(bad(
                "[brokers] zone_query",
                format!("unknown value `{other}`, expected sequential or all"),
            ))
        }
    };
    let on_expire = match raw.outbox.on_expire.as_deref() {
        None | Some("fail") => OnExpire::Fail,
        Some("keep") => OnExpire::Keep,
        Some(other) => {
            return Err(bad(
                "[outbox] on_expire",
                format!("unknown value `{other}`, expected fail or keep"),
            ))
        }
    };
    if let Some(dir) = raw.profiles_dir.as_ref().filter(|d| !d.is_absolute()) {
        return Err(bad(
            "profiles_dir",
            format!("`{}` is not an absolute path", dir.display()),
        ));
    }
    Ok(HubPolicy {
        profiles_dir: raw.profiles_dir,
        brokers: BrokersPolicy {
            order,
            stages,
            rules: hub_rules(raw.brokers.rule.unwrap_or_default())?,
            query_timeout_s: ranged(
                "[brokers] query_timeout_s",
                raw.brokers.query_timeout_s,
                d.brokers.query_timeout_s,
                1,
                MAX_QUERY_S,
            )?,
            query_attempts: ranged(
                "[brokers] query_attempts",
                raw.brokers.query_attempts,
                d.brokers.query_attempts,
                1,
                MAX_QUERY_ATTEMPTS,
            )?,
            zone_query,
            query_retry_s: ranged(
                "[brokers] query_retry_s",
                raw.brokers.query_retry_s,
                d.brokers.query_retry_s,
                0,
                MAX_QUERY_S,
            )?,
        },
        outbox: OutboxPolicy {
            ttl_hours: ranged(
                "[outbox] ttl_hours",
                raw.outbox.ttl_hours,
                d.outbox.ttl_hours,
                1,
                MAX_TTL_HOURS,
            )?,
            on_expire,
        },
    })
}

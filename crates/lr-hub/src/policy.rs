//! `hub-policy.toml` (spec 3.5): which known broker gets an order and how long an order waits
//! in the outbox.

use lr_core::{Condition, QueueEntry, RawWhen, Zone};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Largest `query_timeout_s` and `query_retry_s`: one hour.
pub const MAX_QUERY_S: u64 = 3600;
/// Largest `query_attempts`.
pub const MAX_QUERY_ATTEMPTS: u32 = 100;
/// Smallest `balance_window`: one minute.
pub const MIN_BALANCE_WINDOW_S: u64 = 60;
/// Largest `balance_window`: 365 days.
pub const MAX_BALANCE_WINDOW_S: u64 = 365 * 86_400;
/// Largest `ttl_hours`: one year.
pub const MAX_TTL_HOURS: u64 = 8760;

/// `[brokers] strategy`: how to choose among suitable brokers of one zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerStrategy {
    /// The first suitable broker of `order`; the rest are spares (the default).
    First,
    /// The suitable broker with the most online suitable runners; ties go by `order`.
    LeastLoaded,
    /// The suitable broker with the fewest jobs in work; ties go to the lowest
    /// [`BalanceMetric`] over `balance_window`, then by `order`.
    Balanced,
}

/// `[brokers] balance_metric`: the figure of a broker's recent load that `balanced` compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalanceMetric {
    /// Time its runs held a runner.
    Busy,
    /// Number of runs.
    Runs,
    /// The larger of memory and CPU fill (the default).
    Fill,
}

/// `broker_zone_order`: whether and how zones rank brokers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoneOrder {
    /// Zones are queried in this order: a permutation of local, lan and remote.
    Ranked(Vec<Zone>),
    /// Zones have no priority: all brokers are one group.
    Any,
}

/// A `[[brokers.rule]]`: what orders matching `when` choose differently from `[brokers]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRule {
    /// Name of the rule; unique.
    pub name: Option<String>,
    /// The orders the rule applies to; names no attribute a broker supplies.
    pub when: Condition,
    /// Replaces `[brokers] order`.
    pub order: Option<Vec<String>>,
    /// Replaces `[brokers] broker_zone_order`.
    pub broker_zone_order: Option<ZoneOrder>,
    /// Replaces `[brokers] strategy`.
    pub strategy: Option<BrokerStrategy>,
}

/// How brokers are chosen for one order: `[brokers]` with the matching rule applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preference<'a> {
    /// Name of the matching rule, else its 1-based number; `None` when no rule matched.
    pub rule: Option<String>,
    /// Broker names in order of preference.
    pub order: &'a [String],
    /// Zone priority.
    pub zone_order: &'a ZoneOrder,
    /// Choice among suitable brokers of one zone group.
    pub strategy: BrokerStrategy,
}

/// `[brokers] zone_query`: zones one after another or all at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneQuery {
    /// Query the next zone only when the nearer one had no suitable broker (the default).
    Sequential,
    /// Query every allowed zone at once; the choice still follows `broker_zone_order`.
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
    /// Choice among suitable brokers of one zone.
    pub strategy: BrokerStrategy,
    /// The figure `balanced` compares.
    pub balance_metric: BalanceMetric,
    /// Seconds back from now that `balance_metric` covers (default 86400).
    pub balance_window_s: u64,
    /// Order in which zones are queried.
    pub broker_zone_order: ZoneOrder,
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
            zone_order: rule
                .and_then(|r| r.broker_zone_order.as_ref())
                .unwrap_or(&self.broker_zone_order),
            strategy: rule.and_then(|r| r.strategy).unwrap_or(self.strategy),
        }
    }
}

fn rule_name(name: Option<&str>, index: usize) -> String {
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
}

impl Default for HubPolicy {
    fn default() -> HubPolicy {
        HubPolicy {
            brokers: BrokersPolicy {
                order: Vec::new(),
                strategy: BrokerStrategy::First,
                balance_metric: BalanceMetric::Fill,
                balance_window_s: 86_400,
                broker_zone_order: ZoneOrder::Ranked(vec![Zone::Local, Zone::Lan, Zone::Remote]),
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
    #[serde(default)]
    brokers: RawBrokers,
    #[serde(default)]
    outbox: RawOutbox,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawBrokers {
    order: Option<Vec<String>>,
    strategy: Option<String>,
    balance_metric: Option<String>,
    balance_window: Option<String>,
    broker_zone_order: Option<RawZoneOrder>,
    rule: Option<Vec<RawHubRule>>,
    query_timeout_s: Option<u64>,
    query_attempts: Option<u32>,
    zone_query: Option<String>,
    query_retry_s: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawZoneOrder {
    Word(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHubRule {
    name: Option<String>,
    #[serde(default)]
    when: RawWhen,
    order: Option<Vec<String>>,
    broker_zone_order: Option<RawZoneOrder>,
    strategy: Option<String>,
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

fn zone_order(key: &str, raw: RawZoneOrder) -> Result<ZoneOrder, HubPolicyError> {
    let list = match raw {
        RawZoneOrder::Word(word) if word == "any" => return Ok(ZoneOrder::Any),
        RawZoneOrder::Word(word) => {
            return Err(bad(
                key,
                format!("unknown value `{word}`, expected any or a list of zones"),
            ))
        }
        RawZoneOrder::List(list) => list,
    };
    let zones: Vec<Zone> = list
        .iter()
        .map(|z| z.parse::<Zone>().map_err(|e| bad(key, e)))
        .collect::<Result<_, _>>()?;
    let distinct: BTreeSet<Zone> = zones.iter().copied().collect();
    if zones.len() != 3 || distinct.len() != 3 {
        return Err(bad(
            key,
            "must list local, lan and remote, each exactly once",
        ));
    }
    Ok(ZoneOrder::Ranked(zones))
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

fn strategy(key: &str, raw: &str) -> Result<BrokerStrategy, HubPolicyError> {
    match raw {
        "first" => Ok(BrokerStrategy::First),
        "least_loaded" => Ok(BrokerStrategy::LeastLoaded),
        "balanced" => Ok(BrokerStrategy::Balanced),
        other => Err(bad(
            key,
            format!("unknown strategy `{other}`, expected first, least_loaded or balanced"),
        )),
    }
}

fn balance_metric(key: &str, raw: &str) -> Result<BalanceMetric, HubPolicyError> {
    match raw {
        "busy" => Ok(BalanceMetric::Busy),
        "runs" => Ok(BalanceMetric::Runs),
        "fill" => Ok(BalanceMetric::Fill),
        other => Err(bad(
            key,
            format!("unknown metric `{other}`, expected busy, runs or fill"),
        )),
    }
}

fn balance_window(key: &str, raw: &str) -> Result<u64, HubPolicyError> {
    let seconds = [("m", 60), ("h", 3600), ("d", 86_400)]
        .into_iter()
        .find_map(|(unit, size)| Some((raw.strip_suffix(unit)?, size)))
        .filter(|(digits, _)| digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(digits, size)| digits.parse::<u64>().ok()?.checked_mul(size));
    match seconds {
        Some(s) if (MIN_BALANCE_WINDOW_S..=MAX_BALANCE_WINDOW_S).contains(&s) => Ok(s),
        Some(_) => Err(bad(key, format!("`{raw}` is outside 1m..=365d"))),
        None => Err(bad(
            key,
            format!("`{raw}` is not a period such as 30m, 6h or 7d, from 1m to 365d"),
        )),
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
        if raw.order.is_none() && raw.broker_zone_order.is_none() && raw.strategy.is_none() {
            return Err(bad(
                &format!("[[brokers.rule]] {shown}"),
                "sets none of order, broker_zone_order and strategy",
            ));
        }
        rules.push(HubRule {
            when,
            order: raw
                .order
                .map(|o| broker_order(&key("order"), o))
                .transpose()?,
            broker_zone_order: raw
                .broker_zone_order
                .map(|z| zone_order(&key("broker_zone_order"), z))
                .transpose()?,
            strategy: raw
                .strategy
                .map(|s| strategy(&key("strategy"), &s))
                .transpose()?,
            name: raw.name,
        });
    }
    Ok(rules)
}

/// Parses `hub-policy.toml`. An unknown table or key, a wrong type or a value out of range is
/// refused with the table, the key and the line; missing keys take their defaults.
pub fn parse_hub_policy(text: &str) -> Result<HubPolicy, HubPolicyError> {
    let raw: RawFile = toml::from_str(text).map_err(|e| HubPolicyError(e.to_string()))?;
    let d = HubPolicy::default();
    let order = broker_order("[brokers] order", raw.brokers.order.unwrap_or_default())?;
    let strategy = raw
        .brokers
        .strategy
        .map(|s| strategy("[brokers] strategy", &s))
        .transpose()?
        .unwrap_or(d.brokers.strategy);
    let balance_metric = raw
        .brokers
        .balance_metric
        .map(|m| balance_metric("[brokers] balance_metric", &m))
        .transpose()?
        .unwrap_or(d.brokers.balance_metric);
    let balance_window_s = raw
        .brokers
        .balance_window
        .map(|w| balance_window("[brokers] balance_window", &w))
        .transpose()?
        .unwrap_or(d.brokers.balance_window_s);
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
    Ok(HubPolicy {
        brokers: BrokersPolicy {
            order,
            strategy,
            balance_metric,
            balance_window_s,
            broker_zone_order: raw
                .brokers
                .broker_zone_order
                .map(|z| zone_order("[brokers] broker_zone_order", z))
                .transpose()?
                .unwrap_or(d.brokers.broker_zone_order),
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

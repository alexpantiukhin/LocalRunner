//! The ranking of brokers behind [`BrokerRanker`]: which brokers are asked together and which of
//! the fitting ones gets the order.

use crate::policy::{BalanceMetric, BrokerStrategy, BrokersPolicy, ZoneOrder};
use crate::select::ranked;
use lr_core::{ClientView, Declared, Endpoint, JobId, Order, QueueEntry, Ranked, Zone};
use lr_proto::{BrokerLoad, OrderSpec};

/// A broker that has a runner for the order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerCandidate {
    /// Broker name.
    pub name: String,
    /// Zone the broker counts in.
    pub zone: Zone,
    /// How many of its runners suit the order.
    pub runners: usize,
    /// Jobs the broker reports as running plus the orders this hub placed there and the broker
    /// does not report yet.
    pub in_work: u32,
    /// The load the broker reported. Absent unless the strategy is `balanced`, and from a broker
    /// that does not report it.
    pub load: Option<BrokerLoad>,
}

fn figure(metric: BalanceMetric, load: &BrokerLoad) -> u64 {
    match metric {
        BalanceMetric::Busy => load.busy_ms,
        BalanceMetric::Runs => load.runs,
        BalanceMetric::Fill => u64::from(load.fill_bp),
    }
}

fn balance_reason(metric: BalanceMetric, window_s: u64, candidate: &BrokerCandidate) -> String {
    let in_work = candidate.in_work;
    let Some(load) = &candidate.load else {
        return "no load report".to_string();
    };
    let compared = match metric {
        BalanceMetric::Busy => format!("busy {}s", load.busy_ms / 1000),
        BalanceMetric::Runs => format!("runs {}", load.runs),
        BalanceMetric::Fill => format!("fill {}%", load.fill_bp / 100),
    };
    let history = if load.covered_s < window_s {
        format!(", history {}s of {window_s}s", load.covered_s)
    } else {
        String::new()
    };
    format!("in work {in_work}, {compared}{history}")
}

/// How the hub ranks brokers. The hub applies the zone boundary of the order and the fit of the
/// runners itself, so an implementation cannot widen them; a name it invents is ignored.
pub trait BrokerRanker: Send + Sync {
    /// The brokers of the allowed zones in groups, the group to query first leading.
    fn zone_groups(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        brokers: &[(String, Zone)],
    ) -> Vec<Vec<String>>;

    /// The fitting brokers of one group, the most preferred first.
    fn rank(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>>;
}

/// The ranking of `[brokers]` in `hub-policy.toml`: `broker_zone_order`, `order` and `strategy`,
/// each taken from the first `[[brokers.rule]]` that matches the order when the rule sets it.
#[derive(Debug, Clone, Copy, Default)]
pub struct PolicyRanker;

impl BrokerRanker for PolicyRanker {
    fn zone_groups(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        brokers: &[(String, Zone)],
    ) -> Vec<Vec<String>> {
        let preference = policy.preference(entry);
        let group = |wanted: Option<Zone>| {
            let names = brokers
                .iter()
                .filter(|(_, zone)| wanted.is_none_or(|w| *zone == w))
                .map(|(n, _)| n.clone())
                .collect();
            ranked(names, preference.order)
        };
        let groups = match preference.zone_order {
            ZoneOrder::Ranked(zones) => zones.iter().map(|z| group(Some(*z))).collect(),
            ZoneOrder::Any => vec![group(None)],
        };
        groups
            .into_iter()
            .filter(|g: &Vec<String>| !g.is_empty())
            .collect()
    }

    fn rank(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        mut fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>> {
        let strategy = policy.preference(entry).strategy;
        let metric = policy.balance_metric;
        match strategy {
            BrokerStrategy::First => {}
            BrokerStrategy::LeastLoaded => {
                fitting.sort_by_key(|c| std::cmp::Reverse(c.runners));
            }
            BrokerStrategy::Balanced => fitting.sort_by_key(|c| {
                let recent = c.load.as_ref().map(|l| figure(metric, l));
                (c.load.is_none(), c.in_work, recent)
            }),
        }
        fitting
            .into_iter()
            .map(|candidate| {
                let reason = match strategy {
                    BrokerStrategy::First => "configured order".to_string(),
                    BrokerStrategy::LeastLoaded => {
                        format!("{} suitable runners", candidate.runners)
                    }
                    BrokerStrategy::Balanced => {
                        balance_reason(metric, policy.balance_window_s, &candidate)
                    }
                };
                Ranked { candidate, reason }
            })
            .collect()
    }
}

/// The view of an order a ranker gets; the hub knows nothing of the client record of a broker,
/// so the client is blank.
pub(crate) fn queue_entry(job: JobId, spec: &OrderSpec) -> QueueEntry {
    QueueEntry {
        order: Order {
            job,
            requirements: spec.requirements.clone(),
            enqueued_at: spec.enqueued_at,
            declared: Declared::from_spec(&spec.identity, &spec.profile, &spec.labels),
            wanted_priority: spec.wanted_priority,
            avoid: Default::default(),
        },
        client: ClientView {
            key: String::new(),
            label: String::new(),
            machine_id: String::new(),
            endpoint: Endpoint::Ipc {
                os_user: String::new(),
            },
        },
        accepted_at: spec.enqueued_at,
    }
}

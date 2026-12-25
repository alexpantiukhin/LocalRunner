use crate::policy::BrokersPolicy;
use crate::select::ranked;
use crate::stage::Stage;
use lr_core::{ClientView, Declared, Endpoint, JobId, Leftover, Order, QueueEntry, Ranked, Zone};
use lr_proto::{BrokerLoad, OrderSpec};
use std::collections::BTreeMap;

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
    /// does not report yet. Absent when the broker reported no load.
    pub in_work: Option<u32>,
    /// The loads the broker reported, by window in seconds. Empty without a load stage and from a
    /// broker that does not report them.
    pub loads: BTreeMap<u64, BrokerLoad>,
    /// What the order would leave on the runner it starts on. Absent from a broker that does not
    /// report it.
    pub leftover: Option<Leftover>,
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

/// The ranking of `[brokers]` in `hub-policy.toml`: the stages one after another, then `order`,
/// each taken from the first `[[brokers.rule]]` that matches the order when the rule sets it. The
/// groups are the zone steps when the zone is the first stage; else all brokers are one group.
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
        let names = |of: &[&(String, Zone)]| {
            let names = of.iter().map(|(n, _)| n.clone()).collect();
            ranked(names, preference.order)
        };
        let mut steps: BTreeMap<usize, Vec<&(String, Zone)>> = BTreeMap::new();
        for broker in brokers {
            let step = match preference.stages.first() {
                Some(Stage::Zone(order)) => order.rank(broker.1),
                _ => 0,
            };
            steps.entry(step).or_default().push(broker);
        }
        steps.values().map(|step| names(step)).collect()
    }

    fn rank(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        mut fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>> {
        let stages = policy.preference(entry).stages;
        fitting.sort_by_cached_key(|c| stages.iter().map(|s| s.key(c)).collect::<Vec<_>>());
        fitting
            .into_iter()
            .map(|candidate| {
                let mut figures: Vec<String> =
                    stages.iter().map(|s| s.figure(&candidate)).collect();
                figures.dedup();
                let reason = match figures.is_empty() {
                    true => "configured order".to_string(),
                    false => figures.join("; "),
                };
                Ranked { candidate, reason }
            })
            .collect()
    }
}

pub(crate) fn queue_entry(job: JobId, spec: &OrderSpec) -> QueueEntry {
    QueueEntry {
        order: Order {
            job,
            requirements: spec.requirements.clone(),
            enqueued_at: spec.enqueued_at,
            declared: Declared::from_spec(&spec.identity, &spec.profile, &spec.labels),
            wanted_priority: spec.wanted_priority,
            avoid: Default::default(),
            runner_stages: Vec::new(),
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

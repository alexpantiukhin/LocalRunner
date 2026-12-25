//! The keys that `[[brokers.stage]]` replaced: a policy that still has them is refused with the
//! stages that do the same.

use crate::policy::rule_name;
use crate::stage::{period, stages_toml, LoadMetric, LoadStage, Stage, DEFAULT_WINDOW_S};
use lr_core::{Measure, Prefer, ResourceStage, ZoneRanking};
use toml::Value;

/// The keys removed from `[brokers]` and `[[brokers.rule]]` in favour of the stages.
pub const REMOVED_BROKER_KEYS: [&str; 4] = [
    "strategy",
    "balance_metric",
    "balance_window",
    "broker_zone_order",
];

/// The values of the removed keys at one place of the file.
#[derive(Debug, Default)]
pub(crate) struct OldKeys {
    pub(crate) strategy: Option<Value>,
    pub(crate) balance_metric: Option<Value>,
    pub(crate) balance_window: Option<Value>,
    pub(crate) broker_zone_order: Option<Value>,
}

#[derive(Clone)]
struct Equivalent {
    zone: Option<Stage>,
    metric: LoadMetric,
    window_s: u64,
    rest: Vec<Stage>,
}

impl Equivalent {
    fn stages(&self) -> Vec<Stage> {
        self.zone.iter().chain(&self.rest).cloned().collect()
    }

    fn of(stages: Option<&[Stage]>) -> Equivalent {
        let defaults = Stage::defaults();
        let zones = |s: &&Stage| matches!(s, Stage::Zone(_));
        let stages = stages.unwrap_or(&defaults);
        Equivalent {
            zone: stages.iter().find(zones).cloned(),
            metric: LoadMetric::Fill,
            window_s: DEFAULT_WINDOW_S,
            rest: stages.iter().filter(|s| !zones(s)).cloned().collect(),
        }
    }

    fn with(mut self, old: &OldKeys) -> Equivalent {
        let text = |v: &Option<Value>| v.as_ref().and_then(Value::as_str).map(str::to_string);
        if let Some(zones) = &old.broker_zone_order {
            self.zone = zone_stage(zones);
        }
        if let Some(metric) = text(&old.balance_metric) {
            self.metric = LoadMetric::parse(&metric).unwrap_or(self.metric);
        }
        if let Some(window) = text(&old.balance_window) {
            self.window_s = period(&window).unwrap_or(self.window_s);
        }
        let load = |metric| {
            Stage::Load(LoadStage {
                metric,
                window_s: match metric {
                    LoadMetric::Jobs => DEFAULT_WINDOW_S,
                    _ => self.window_s,
                },
                step: None,
            })
        };
        match text(&old.strategy).as_deref() {
            None => {}
            Some("balanced") => self.rest = vec![load(LoadMetric::Jobs), load(self.metric)],
            Some("least_loaded") => {
                self.rest = vec![Stage::Resources(ResourceStage {
                    prefer: Prefer::Largest,
                    measure: Measure::Runners,
                    step: None,
                })];
            }
            Some(_) => self.rest = Vec::new(),
        }
        self
    }
}

fn zone_stage(old: &Value) -> Option<Stage> {
    if old.as_str() == Some("any") {
        return None;
    }
    let steps: Vec<String> = old
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    Some(Stage::Zone(
        ZoneRanking::parse(&steps).unwrap_or_else(|_| ZoneRanking::nearest_first()),
    ))
}

impl OldKeys {
    fn names(&self) -> Vec<&'static str> {
        let given = [
            &self.strategy,
            &self.balance_metric,
            &self.balance_window,
            &self.broker_zone_order,
        ];
        REMOVED_BROKER_KEYS
            .into_iter()
            .zip(given)
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k)
            .collect()
    }
}

fn types_as_is(name: &str) -> bool {
    let plain = |c: char| c.is_alphanumeric() || "-_.".contains(c);
    !name.starts_with('-') && name.chars().all(plain)
}

/// Why a file with removed keys is refused; `None` when it has none. `stages` is the list
/// `[[brokers.stage]]` of the file.
pub(crate) fn refusal(
    brokers: &OldKeys,
    rules: &[(Option<String>, OldKeys)],
    stages: Option<&[Stage]>,
) -> Option<String> {
    let top = Equivalent::of(stages).with(brokers);
    let mut found = Vec::new();
    let mut instead = String::new();
    let mut command = "localrunner policy set-broker-stages".to_string();
    let typed = |list: &str| format!("\"{}\"", list.replace('"', "'"));
    if !brokers.names().is_empty() {
        let list = stages_toml(&top.stages());
        found.push(format!("[brokers] {}", brokers.names().join(", ")));
        instead.push_str(&format!("  [brokers] stage = {list}\n"));
        command.push_str(&format!(" {}", typed(&list)));
    }
    for (index, (name, old)) in rules.iter().enumerate() {
        if old.names().is_empty() {
            continue;
        }
        let shown = rule_name(name.as_deref(), index);
        let list = stages_toml(&top.clone().with(old).stages());
        found.push(format!(
            "[[brokers.rule]] {shown}: {}",
            old.names().join(", ")
        ));
        instead.push_str(&format!("  [[brokers.rule]] {shown}: stage = {list}\n"));
        let rule = match name.as_deref().filter(|n| types_as_is(n)) {
            Some(name) => format!("--rule {name}"),
            None => format!("--rule-number {}", index + 1),
        };
        command.push_str(&format!(" {rule} {}", typed(&list)));
    }
    if found.is_empty() {
        return None;
    }
    Some(format!(
        "{}: removed, brokers are compared by stages. The same choice as stages:\n{instead}Edit the file or run:\n  {command}",
        found.join("; ")
    ))
}

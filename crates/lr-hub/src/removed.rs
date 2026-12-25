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

/// The stages that do the same as the removed keys of a file, for each place that has any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    /// The stages of `[brokers]`; `None` when it has no removed key.
    pub brokers: Option<Vec<Stage>>,
    /// The rules with a removed key by their place in the file, from 1, and their stages.
    pub rules: Vec<(usize, Vec<Stage>)>,
    /// The command that writes these stages.
    pub command: String,
}

fn command(
    brokers: Option<&[Stage]>,
    rules: &[(usize, Vec<Stage>)],
    names: &[(Option<String>, OldKeys)],
) -> String {
    let mut command = "localrunner policy set-broker-stages".to_string();
    let typed = |stages: &[Stage]| format!("\"{}\"", stages_toml(stages).replace('"', "'"));
    if let Some(stages) = brokers {
        command.push_str(&format!(" {}", typed(stages)));
    }
    for (number, stages) in rules {
        let rule = match names[number - 1].0.as_deref().filter(|n| types_as_is(n)) {
            Some(name) => format!("--rule {name}"),
            None => format!("--rule-number {number}"),
        };
        command.push_str(&format!(" {rule} {}", typed(stages)));
    }
    command
}

/// What replaces the removed keys of a file; `None` when it has none. `stages` is the list
/// `[[brokers.stage]]` of the file.
pub(crate) fn replacement(
    brokers: &OldKeys,
    rules: &[(Option<String>, OldKeys)],
    stages: Option<&[Stage]>,
) -> Option<Replacement> {
    let top = Equivalent::of(stages).with(brokers);
    let of_brokers = (!brokers.names().is_empty()).then(|| top.stages());
    let of_rules: Vec<(usize, Vec<Stage>)> = rules
        .iter()
        .enumerate()
        .filter(|(_, (_, old))| !old.names().is_empty())
        .map(|(index, (_, old))| (index + 1, top.clone().with(old).stages()))
        .collect();
    (of_brokers.is_some() || !of_rules.is_empty()).then(|| Replacement {
        command: command(of_brokers.as_deref(), &of_rules, rules),
        brokers: of_brokers,
        rules: of_rules,
    })
}

/// Why a file with removed keys is refused, with the stages of `replacement` that do the same.
pub(crate) fn refusal(
    brokers: &OldKeys,
    rules: &[(Option<String>, OldKeys)],
    replacement: &Replacement,
) -> String {
    let mut found = Vec::new();
    let mut instead = String::new();
    if let Some(stages) = &replacement.brokers {
        let list = stages_toml(stages);
        found.push(format!("[brokers] {}", brokers.names().join(", ")));
        instead.push_str(&format!("  [brokers] stage = {list}\n"));
    }
    for (number, stages) in &replacement.rules {
        let (name, old) = &rules[number - 1];
        let shown = rule_name(name.as_deref(), number - 1);
        let list = stages_toml(stages);
        found.push(format!(
            "[[brokers.rule]] {shown}: {}",
            old.names().join(", ")
        ));
        instead.push_str(&format!("  [[brokers.rule]] {shown}: stage = {list}\n"));
    }
    format!(
        "{}: removed, brokers are compared by stages. The same choice as stages:\n{instead}Edit the file or run:\n  {}",
        found.join("; "),
        replacement.command
    )
}

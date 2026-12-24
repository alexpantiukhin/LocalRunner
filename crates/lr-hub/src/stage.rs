//! `[[brokers.stage]]` of `hub-policy.toml`: the ordered list of comparisons that ranks brokers.

use crate::rank::BrokerCandidate;
use lr_core::{bucket_key, Measure, Prefer, ResourceStage, RunnerStage, ZoneRanking};
use lr_proto::MAX_LOAD_WINDOWS;
use serde::Deserialize;
use std::fmt;

/// Smallest `window` of a load stage: one minute.
pub const MIN_WINDOW_S: u64 = 60;
/// Largest `window` of a load stage: 365 days.
pub const MAX_WINDOW_S: u64 = 365 * 86_400;
/// `window` of a load stage that does not set it: 24 hours.
pub const DEFAULT_WINDOW_S: u64 = 86_400;

/// `metric` of a load stage; the lowest value goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMetric {
    /// Jobs in work now: what the broker reports as running and the orders this hub placed there
    /// that it does not report yet.
    Jobs,
    /// Time the runs of the window held a runner.
    Busy,
    /// Number of runs of the window.
    Runs,
    /// The larger of memory and CPU fill over the window.
    Fill,
}

impl LoadMetric {
    /// Its name in the policy.
    pub fn as_str(self) -> &'static str {
        match self {
            LoadMetric::Jobs => "jobs",
            LoadMetric::Busy => "busy",
            LoadMetric::Runs => "runs",
            LoadMetric::Fill => "fill",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<LoadMetric, String> {
        match raw {
            "jobs" => Ok(LoadMetric::Jobs),
            "busy" => Ok(LoadMetric::Busy),
            "runs" => Ok(LoadMetric::Runs),
            "fill" => Ok(LoadMetric::Fill),
            other => Err(format!(
                "unknown metric `{other}`, expected jobs, busy, runs or fill"
            )),
        }
    }
}

/// A stage `by = "load"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadStage {
    /// The compared figure.
    pub metric: LoadMetric,
    /// Seconds back from now that the figure covers; without meaning for `jobs`.
    pub window_s: u64,
    /// Values in one bucket of this size are equal: jobs, seconds, runs or percent.
    pub step: Option<u64>,
}

/// One comparison of brokers; brokers it finds equal go to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// By the zone of the broker.
    Zone(ZoneRanking),
    /// By what the order leaves free.
    Resources(ResourceStage),
    /// By the load of the broker.
    Load(LoadStage),
}

fn period_text(seconds: u64) -> String {
    match seconds {
        s if s % 86_400 == 0 && s > 86_400 => format!("{}d", s / 86_400),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

/// Reads a period such as `30m`, `6h` or `7d`, from 1m to 365d.
pub(crate) fn period(raw: &str) -> Result<u64, String> {
    let seconds = [("m", 60), ("h", 3600), ("d", 86_400)]
        .into_iter()
        .find_map(|(unit, size)| Some((raw.strip_suffix(unit)?, size)))
        .filter(|(digits, _)| digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(digits, size)| digits.parse::<u64>().ok()?.checked_mul(size));
    match seconds {
        Some(s) if (MIN_WINDOW_S..=MAX_WINDOW_S).contains(&s) => Ok(s),
        Some(_) => Err(format!("`{raw}` is outside 1m..=365d")),
        None => Err(format!(
            "`{raw}` is not a period such as 30m, 6h or 7d, from 1m to 365d"
        )),
    }
}

impl fmt::Display for LoadStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "load {}", self.metric.as_str())?;
        if self.metric != LoadMetric::Jobs {
            write!(f, " over {}", period_text(self.window_s))?;
        }
        let Some(step) = self.step else {
            return Ok(());
        };
        match self.metric {
            LoadMetric::Jobs | LoadMetric::Runs => write!(f, ", step {step}"),
            LoadMetric::Busy => write!(f, ", step {}", period_text(step)),
            LoadMetric::Fill => write!(f, ", step {step}%"),
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stage::Zone(order) => write!(f, "zone {order}"),
            Stage::Resources(stage) => stage.fmt(f),
            Stage::Load(stage) => stage.fmt(f),
        }
    }
}

impl LoadStage {
    fn value(&self, candidate: &BrokerCandidate) -> Option<u64> {
        if self.metric == LoadMetric::Jobs {
            return candidate.in_work.map(u64::from);
        }
        let load = candidate.loads.get(&self.window_s)?;
        Some(match self.metric {
            LoadMetric::Jobs | LoadMetric::Runs => load.runs,
            LoadMetric::Busy => load.busy_ms,
            LoadMetric::Fill => u64::from(load.fill_bp),
        })
    }

    fn figure(&self, candidate: &BrokerCandidate) -> String {
        let Some(value) = self.value(candidate) else {
            return "no load report".to_string();
        };
        let text = match self.metric {
            LoadMetric::Jobs => return format!("in work {value}"),
            LoadMetric::Busy => format!("busy {}s", value / 1000),
            LoadMetric::Runs => format!("runs {value}"),
            LoadMetric::Fill => format!("fill {}%", value / 100),
        };
        match candidate.loads.get(&self.window_s) {
            Some(l) if l.covered_s < self.window_s => {
                format!("{text}, history {}s of {}s", l.covered_s, self.window_s)
            }
            _ => text,
        }
    }

    fn key(&self, candidate: &BrokerCandidate) -> (bool, u64) {
        let unit = match self.metric {
            LoadMetric::Jobs | LoadMetric::Runs => 1,
            LoadMetric::Busy => 1000,
            LoadMetric::Fill => 100,
        };
        let step = self.step.map(|s| s.saturating_mul(unit));
        bucket_key(self.value(candidate), step, Prefer::Smallest)
    }
}

fn resource_value(stage: &ResourceStage, candidate: &BrokerCandidate) -> Option<u64> {
    match stage.measure {
        Measure::Runners => Some(candidate.runners as u64),
        _ => candidate.leftover.as_ref().and_then(|left| stage.of(left)),
    }
}

impl Stage {
    /// The stages used when `hub-policy.toml` configures none.
    pub fn defaults() -> Vec<Stage> {
        vec![Stage::Zone(ZoneRanking::nearest_first())]
    }

    /// The place of `candidate` on this stage, smaller first: equal places go to the next stage,
    /// a broker without a figure goes last.
    pub fn key(&self, candidate: &BrokerCandidate) -> (bool, u64) {
        match self {
            Stage::Zone(order) => (false, order.rank(candidate.zone) as u64),
            Stage::Resources(stage) => stage.key(resource_value(stage, candidate)),
            Stage::Load(stage) => stage.key(candidate),
        }
    }

    /// The figure of `candidate` this stage compares, for messages.
    pub fn figure(&self, candidate: &BrokerCandidate) -> String {
        match self {
            Stage::Zone(_) => format!("zone {}", candidate.zone),
            Stage::Resources(stage) => match (resource_value(stage, candidate), stage.measure) {
                (None, _) => "no resources report".to_string(),
                (Some(v), Measure::Memory) => format!("{v} MB left"),
                (Some(v), Measure::Cpu) => format!("{v} cores left"),
                (Some(v), Measure::Fill) => format!("{}% left", v / 100),
                (Some(v), Measure::Runners) => format!("{v} suitable runners"),
            },
            Stage::Load(stage) => stage.figure(candidate),
        }
    }

    /// The stage as the runners inside a broker are ordered by; `None` for a stage that says
    /// nothing about a single runner.
    pub fn for_runners(&self) -> Option<RunnerStage> {
        match self {
            Stage::Zone(order) => Some(RunnerStage::Zone {
                order: order.clone(),
            }),
            Stage::Resources(stage) if stage.measure != Measure::Runners => {
                Some(RunnerStage::Resources(*stage))
            }
            Stage::Resources(_) | Stage::Load(_) => None,
        }
    }

    /// The stage as an inline table of the policy.
    pub fn to_toml(&self) -> String {
        match self {
            Stage::Zone(order) => {
                let steps: Vec<String> = order.steps().iter().map(|s| format!("\"{s}\"")).collect();
                format!("{{ by = \"zone\", order = [{}] }}", steps.join(", "))
            }
            Stage::Resources(s) => {
                let step = s.step.map_or_else(String::new, |n| format!(", step = {n}"));
                format!(
                    "{{ by = \"resources\", prefer = \"{}\", measure = \"{}\"{step} }}",
                    s.prefer.as_str(),
                    s.measure.as_str()
                )
            }
            Stage::Load(s) => {
                let window = match s.metric {
                    LoadMetric::Jobs => String::new(),
                    _ => format!(", window = \"{}\"", period_text(s.window_s)),
                };
                let step = match (s.step, s.metric) {
                    (None, _) => String::new(),
                    (Some(n), LoadMetric::Busy) => format!(", step = \"{}\"", period_text(n)),
                    (Some(n), _) => format!(", step = {n}"),
                };
                let metric = s.metric.as_str();
                format!("{{ by = \"load\", metric = \"{metric}\"{window}{step} }}")
            }
        }
    }
}

/// The list of `stages` as the value of `stage` in the policy.
pub fn stages_toml(stages: &[Stage]) -> String {
    let stages: Vec<String> = stages.iter().map(Stage::to_toml).collect();
    format!("[{}]", stages.join(", "))
}

/// The list of `stages` in words, for messages.
pub(crate) fn describe(stages: &[Stage]) -> String {
    let mut out: Vec<String> = stages.iter().map(ToString::to_string).collect();
    out.push(match stages.is_empty() {
        true => "none, only the configured order".into(),
        false => "then the configured order".into(),
    });
    out.join("; ")
}

/// The windows a broker must report its load over to compare it by `stages`; the shortest one
/// when only the jobs in work are compared.
pub(crate) fn load_windows(stages: &[Stage]) -> Vec<u64> {
    let mut windows = Vec::new();
    let mut any = false;
    for stage in stages {
        let Stage::Load(load) = stage else {
            continue;
        };
        any = true;
        if load.metric != LoadMetric::Jobs && !windows.contains(&load.window_s) {
            windows.push(load.window_s);
        }
    }
    if any && windows.is_empty() {
        windows.push(MIN_WINDOW_S);
    }
    windows
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawStep {
    Number(i64),
    Text(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawStage {
    by: String,
    order: Option<Vec<String>>,
    prefer: Option<String>,
    measure: Option<String>,
    metric: Option<String>,
    window: Option<String>,
    step: Option<RawStep>,
}

fn needed<T>(key: &str, by: &str, value: Option<T>) -> Result<T, String> {
    value.ok_or_else(|| format!("{key}: is required for by = \"{by}\""))
}

fn count_step(step: Option<RawStep>) -> Result<Option<u64>, String> {
    match step {
        None => Ok(None),
        Some(RawStep::Number(n)) if n > 0 => Ok(Some(n.unsigned_abs())),
        Some(RawStep::Number(n)) => Err(format!("step: {n} is not above 0")),
        Some(RawStep::Text(t)) => Err(format!("step: `{t}` is not a whole number")),
    }
}

fn period_step(step: Option<RawStep>) -> Result<Option<u64>, String> {
    match step {
        None => Ok(None),
        Some(RawStep::Text(t)) => period(&t).map(Some).map_err(|e| format!("step: {e}")),
        Some(RawStep::Number(n)) => Err(format!(
            "step: {n} is not a period such as 10m, 1h or 1d: busy is time"
        )),
    }
}

impl RawStage {
    fn only(&self, allowed: &[&str]) -> Result<(), String> {
        let given = [
            ("order", self.order.is_some()),
            ("prefer", self.prefer.is_some()),
            ("measure", self.measure.is_some()),
            ("metric", self.metric.is_some()),
            ("window", self.window.is_some()),
            ("step", self.step.is_some()),
        ];
        match given.iter().find(|(k, on)| *on && !allowed.contains(k)) {
            Some((key, _)) => Err(format!(
                "{key}: does not apply to by = \"{}\", which takes {}",
                self.by,
                allowed.join(", ")
            )),
            None => Ok(()),
        }
    }

    fn parse(self) -> Result<Stage, String> {
        match self.by.as_str() {
            "zone" => {
                self.only(&["order"])?;
                let steps = needed("order", "zone", self.order)?;
                let order = ZoneRanking::parse(&steps).map_err(|e| format!("order: {e}"))?;
                Ok(Stage::Zone(order))
            }
            "resources" => {
                self.only(&["prefer", "measure", "step"])?;
                let prefer = needed("prefer", "resources", self.prefer)?;
                let measure = needed("measure", "resources", self.measure)?;
                Ok(Stage::Resources(ResourceStage {
                    prefer: prefer.parse().map_err(|e| format!("prefer: {e}"))?,
                    measure: measure.parse().map_err(|e| format!("measure: {e}"))?,
                    step: count_step(self.step)?,
                }))
            }
            "load" => {
                self.only(&["metric", "window", "step"])?;
                let metric = needed("metric", "load", self.metric)?;
                let metric = LoadMetric::parse(&metric).map_err(|e| format!("metric: {e}"))?;
                if metric == LoadMetric::Jobs && self.window.is_some() {
                    return Err("window: jobs counts the jobs in work now, it has no window".into());
                }
                Ok(Stage::Load(LoadStage {
                    metric,
                    window_s: match self.window {
                        Some(w) => period(&w).map_err(|e| format!("window: {e}"))?,
                        None => DEFAULT_WINDOW_S,
                    },
                    step: match metric {
                        LoadMetric::Busy => period_step(self.step)?,
                        _ => count_step(self.step)?,
                    },
                }))
            }
            other => Err(format!(
                "by: unknown value `{other}`, expected zone, resources or load"
            )),
        }
    }
}

/// Checks a list of stages; an error starts with the 1-based number of the stage.
pub(crate) fn parse_stages(raw: Vec<RawStage>) -> Result<Vec<Stage>, String> {
    let mut stages: Vec<Stage> = Vec::with_capacity(raw.len());
    for (i, raw) in raw.into_iter().enumerate() {
        let at = |e: String| format!("stage {}: {e}", i + 1);
        let stage = raw.parse().map_err(at)?;
        let zones = |s: &Stage| matches!(s, Stage::Zone(_));
        if zones(&stage) && stages.iter().any(zones) {
            return Err(at("the list already has a zone stage".into()));
        }
        stages.push(stage);
        if load_windows(&stages).len() > MAX_LOAD_WINDOWS {
            return Err(at(format!(
                "window: a list may compare the load over at most {MAX_LOAD_WINDOWS} different windows"
            )));
        }
    }
    Ok(stages)
}

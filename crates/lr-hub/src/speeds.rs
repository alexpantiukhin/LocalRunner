use lr_abstractions::BENCH_VERSION;
use lr_core::{speed_milli_of, speed_text, Requirements, SPEED_ONE};
use lr_proto::{RunnerInfo, RunnerKind};
use std::collections::BTreeMap;

use crate::LOCAL_BROKER;

/// The key of the unit among the measured speeds: no runner, as it names no broker.
const UNIT: &str = "unit";

const LOWEST: f64 = 0.01;
const HIGHEST: f64 = 100.0;

/// A measured speed as `runner-speeds.toml` keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measurement {
    /// Speed of one core in thousandths of that of this machine.
    pub milli: u32,
    /// Version of the benchmark that measured it.
    pub bench: u16,
}

/// The score of one core of the machine of the hub, the unit of the measured speeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    /// Score of one core.
    pub score: u64,
    /// Version of the benchmark that gave the score.
    pub bench: u16,
}

impl Measurement {
    /// Whether another version of the benchmark measured it, so it is not applied.
    pub fn stale(&self) -> bool {
        self.bench != BENCH_VERSION
    }
}

/// The speeds the hub keeps, by `broker:runner`: those set by hand and those measured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Speeds {
    /// Set by hand, in thousandths.
    pub own: BTreeMap<String, u32>,
    /// Measured on command.
    pub measured: BTreeMap<String, Measurement>,
    /// What the machine of the hub scored last.
    pub unit: Option<Unit>,
}

pub(crate) fn bare(runner: &str) -> &str {
    runner.strip_prefix("local:").unwrap_or(runner)
}

impl Speeds {
    /// The speed in thousandths kept for `runner` of `broker`: the value set by hand, else the
    /// measured one; `None` when it has none. The runners of this machine have none.
    pub fn applied(&self, broker: &str, runner: &str) -> Option<u32> {
        let key = format!("{broker}:{}", bare(runner));
        self.own.get(&key).copied().or_else(|| {
            let measured = self.measured.get(&key)?;
            (!measured.stale()).then_some(measured.milli)
        })
    }

    /// The speeds of the runners of `broker` that are not 1 for want of a value, by name.
    fn of_broker(&self, broker: &str) -> BTreeMap<String, u32> {
        self.own
            .keys()
            .chain(self.measured.keys())
            .filter_map(|key| {
                let runner = key.strip_prefix(broker)?.strip_prefix(':')?;
                Some((runner.to_string(), self.applied(broker, runner)?))
            })
            .collect()
    }

    /// Turns the `scores` of runners, by `broker:runner`, into measured speeds; nothing changes
    /// while the own machine has no score of this version of the benchmark.
    pub fn absorb(&mut self, scores: &BTreeMap<String, (u64, u16)>) {
        let Some(unit) = self.unit.filter(|u| u.bench == BENCH_VERSION) else {
            return;
        };
        for (key, &(score, bench)) in scores {
            let measured = Measurement {
                milli: speed_milli_of(score, unit.score).min(100_000),
                bench,
            };
            self.measured.insert(key.clone(), measured);
        }
    }

    /// The text of `runner-speeds.toml`.
    pub fn render(&self) -> String {
        let quoted = |key: &str| toml::Value::String(key.to_string()).to_string();
        let mut text = String::new();
        if !self.own.is_empty() {
            text.push_str("[own]\n");
            for (key, milli) in &self.own {
                text.push_str(&format!("{} = {}\n", quoted(key), speed_text(*milli)));
            }
        }
        if !self.measured.is_empty() || self.unit.is_some() {
            text.push_str("[measured]\n");
            if let Some(unit) = self.unit {
                text.push_str(&format!(
                    "{UNIT} = {{ speed = 1.0, bench = {}, score = {} }}\n",
                    unit.bench, unit.score,
                ));
            }
            for (key, m) in &self.measured {
                text.push_str(&format!(
                    "{} = {{ speed = {}, bench = {} }}\n",
                    quoted(key),
                    f64::from(m.milli) / f64::from(SPEED_ONE),
                    m.bench,
                ));
            }
        }
        text
    }
}

fn factor_of(key: &str, value: Option<&toml::Value>) -> Result<u32, String> {
    value
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|v| v as f64)))
        .and_then(speed_milli)
        .ok_or_else(|| format!("{key}: a speed is a number from {LOWEST} to {HIGHEST}"))
}

/// The speeds of the text of `runner-speeds.toml`.
pub fn parse_speeds(text: &str) -> Result<Speeds, String> {
    let file: toml::Table = toml::from_str(text).map_err(|e| e.message().to_string())?;
    let mut speeds = Speeds::default();
    for (section, entries) in &file {
        let entries = entries
            .as_table()
            .ok_or_else(|| format!("{section}: a table of speeds is expected"))?;
        match section.as_str() {
            "own" => {
                for (key, value) in entries {
                    speeds.own.insert(key.clone(), factor_of(key, Some(value))?);
                }
            }
            "measured" => {
                for (key, value) in entries {
                    let entry = value
                        .as_table()
                        .ok_or_else(|| format!("{key}: a measurement is a table"))?;
                    let bench = entry
                        .get("bench")
                        .and_then(toml::Value::as_integer)
                        .and_then(|v| u16::try_from(v).ok())
                        .ok_or_else(|| format!("{key}: bench is the version of the benchmark"))?;
                    let score = entry
                        .get("score")
                        .and_then(toml::Value::as_integer)
                        .and_then(|v| u64::try_from(v).ok());
                    if let Some(score) = score.filter(|_| key == UNIT) {
                        speeds.unit = Some(Unit { score, bench });
                        continue;
                    }
                    let measured = Measurement {
                        milli: factor_of(key, entry.get("speed"))?,
                        bench,
                    };
                    speeds.measured.insert(key.clone(), measured);
                }
            }
            _ => return Err(format!("{section}: the tables are `own` and `measured`")),
        }
    }
    Ok(speeds)
}

/// A speed set by hand in thousandths; `None` outside the range of 0.01 to 100.
pub fn speed_milli(factor: f64) -> Option<u32> {
    (LOWEST..=HIGHEST)
        .contains(&factor)
        .then(|| (factor * 1000.0).round() as u32)
}

/// Makes the formulas of `req` ready for `broker`: the speeds of its runners, or no formulas for
/// a broker that does not know them.
pub(crate) fn aim(req: &mut Requirements, broker: &str, speeds: &Speeds, knows_formulas: bool) {
    if !knows_formulas {
        req.scaling = None;
        return;
    }
    if let Some(scaling) = &mut req.scaling {
        scaling.speeds_milli = speeds.of_broker(broker);
    }
}

/// Whether `runner`, listed by `broker`, is on the machine of the hub: a runner of the broker
/// of this machine that does not connect from another one.
pub fn of_this_machine(broker: &str, runner: &RunnerInfo) -> bool {
    broker == LOCAL_BROKER && !runner.other_machine
}

pub(crate) fn fill(runners: &mut [RunnerInfo], broker: &str, speeds: &Speeds) {
    for runner in runners {
        if runner.kind == Some(RunnerKind::Unmanaged) {
            continue;
        }
        let here = of_this_machine(broker, runner);
        runner.speed_manual = !here
            && speeds
                .own
                .contains_key(&format!("{broker}:{}", bare(&runner.name)));
        runner.speed_milli = if here {
            Some(SPEED_ONE)
        } else {
            speeds.applied(broker, &runner.name)
        };
    }
}

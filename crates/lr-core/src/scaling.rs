//! The values of an order that depend on the speed of the runner that takes it.

use crate::formula::Formula;
use crate::hub_layer::{Amount, ResourceLayer};
use crate::matching::Capabilities;
use crate::requirements::Requirements;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// The speed, in thousandths, of a runner that has no measurement and no value set by hand.
pub const SPEED_ONE: u32 = 1000;

/// The formulas of an order and what is needed to evaluate them for a runner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scaling {
    /// Formula of the job timeout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// Formula of the CPU count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    /// The job timeout at speed 1.
    pub base_timeout_s: u64,
    /// The CPU count at speed 1.
    pub base_cpu: u32,
    /// Score of one core of the machine of the hub.
    pub hub_score: u64,
    /// Version of the benchmark of that score.
    pub bench: u16,
    /// Speeds set by hand in thousandths, by runner name of the broker the order is sent to.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub manual_milli: BTreeMap<String, u32>,
    /// `max_job_timeout_s` of the broker that holds the order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_timeout_s: Option<u64>,
    /// Whether that broker trims a timeout above its maximum instead of refusing it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub limit_trim: bool,
    /// CPU of the pool of the broker that holds the order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_cpu: Option<u32>,
    /// The speed the values of the requirements were computed for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_milli: Option<u32>,
}

/// The values a run was granted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RanWith {
    /// Job timeout in seconds.
    pub timeout_s: u64,
    /// CPU count.
    pub cpu: u32,
    /// Speed of the runner in thousandths.
    pub speed_milli: u32,
}

/// The speed in thousandths of a runner with `score` for a hub with `hub_score`.
pub fn speed_milli_of(score: u64, hub_score: u64) -> u32 {
    let hub = u128::from(hub_score.max(1));
    let milli = (u128::from(score) * u128::from(SPEED_ONE) + hub / 2) / hub;
    u32::try_from(milli.max(1)).unwrap_or(u32::MAX)
}

/// A speed in thousandths as people read it: `0.50`.
pub fn speed_text(milli: u32) -> String {
    format!("{:.2}", f64::from(milli) / f64::from(SPEED_ONE))
}

impl Scaling {
    /// The speed of the runner `runner` with `caps`.
    pub fn speed_of(&self, runner: &str, caps: &Capabilities) -> u32 {
        let bare = runner.strip_prefix("local:").unwrap_or(runner);
        if let Some(set) = self.manual_milli.get(bare) {
            return *set;
        }
        match caps.core_score {
            Some(score) if caps.bench == Some(self.bench) && self.hub_score > 0 => {
                speed_milli_of(score, self.hub_score)
            }
            _ => SPEED_ONE,
        }
    }

    /// The formulas of `values` for the order that needs `needs` at speed 1; `None` when they
    /// have none. The hub adds its score and the version of its benchmark.
    pub fn of(values: &ResourceLayer, needs: &Requirements) -> Option<Box<Scaling>> {
        let formula = |v: &Option<Amount>| v.as_ref()?.formula().map(str::to_string);
        let (timeout, cpu) = (formula(&values.timeout_s), formula(&values.cpu));
        (timeout.is_some() || cpu.is_some()).then(|| {
            Box::new(Scaling {
                timeout,
                cpu,
                base_timeout_s: needs.timeout_s,
                base_cpu: needs.cpu,
                ..Scaling::default()
            })
        })
    }

    fn formula_value(text: Option<&str>, speed_milli: u32) -> Option<u64> {
        Formula::parse(text?).ok()?.eval(speed_milli)
    }

    /// The job timeout at `speed_milli` before the maximum of a broker.
    fn timeout_at(&self, speed_milli: u32) -> u64 {
        Self::formula_value(self.timeout.as_deref(), speed_milli).unwrap_or(self.base_timeout_s)
    }

    fn cpu_at(&self, speed_milli: u32) -> u32 {
        Self::formula_value(self.cpu.as_deref(), speed_milli)
            .map_or(self.base_cpu, |v| u32::try_from(v).unwrap_or(u32::MAX))
    }

    fn trimmed(&self, timeout_s: u64) -> u64 {
        match self.limit_timeout_s {
            Some(max) if self.limit_trim => timeout_s.min(max),
            _ => timeout_s,
        }
    }
}

impl Requirements {
    /// The requirements as the runner named `runner` with `caps` gets them.
    pub fn for_runner(&self, runner: &str, caps: &Capabilities) -> Cow<'_, Requirements> {
        let Some(scaling) = &self.scaling else {
            return Cow::Borrowed(self);
        };
        let speed = scaling.speed_of(runner, caps);
        let mut out = self.clone();
        if scaling.timeout.is_some() {
            out.timeout_s = scaling.trimmed(scaling.timeout_at(speed));
        }
        if scaling.cpu.is_some() {
            out.cpu = scaling.cpu_at(speed);
        }
        if let Some(applied) = &mut out.scaling {
            applied.applied_milli = Some(speed);
        }
        Cow::Owned(out)
    }

    /// The requirements with the values of speed 1 again.
    pub fn unscaled(&self) -> Requirements {
        let mut out = self.clone();
        if let Some(scaling) = &mut out.scaling {
            scaling.applied_milli = None;
            if scaling.timeout.is_some() {
                out.timeout_s = scaling.trimmed(scaling.base_timeout_s);
            }
            if scaling.cpu.is_some() {
                out.cpu = scaling.base_cpu;
            }
        }
        out
    }

    /// The values these requirements were computed for and the speed, when they were.
    pub fn ran_with(&self) -> Option<RanWith> {
        let speed_milli = self.scaling.as_ref()?.applied_milli?;
        Some(RanWith {
            timeout_s: self.timeout_s,
            cpu: self.cpu,
            speed_milli,
        })
    }

    /// Gives requirements read from the stored order the values a run was granted with.
    pub fn restore(&mut self, ran: RanWith) {
        if let Some(scaling) = &mut self.scaling {
            scaling.applied_milli = Some(ran.speed_milli);
            self.timeout_s = ran.timeout_s;
            self.cpu = ran.cpu;
        }
    }

    /// The timeout of a step whose timeout at speed 1 is `base_s`: scaled in the proportion of
    /// the job timeout and never above it.
    pub fn step_timeout_s(&self, base_s: u64) -> u64 {
        let Some(scaling) = &self.scaling else {
            return base_s;
        };
        let Some(speed) = scaling.applied_milli else {
            return base_s;
        };
        if scaling.timeout.is_none() || scaling.base_timeout_s == 0 || base_s == 0 {
            return base_s;
        }
        let scaled = (u128::from(base_s) * u128::from(scaling.timeout_at(speed)))
            .div_ceil(u128::from(scaling.base_timeout_s));
        u64::try_from(scaled)
            .unwrap_or(u64::MAX)
            .min(self.timeout_s)
    }
}

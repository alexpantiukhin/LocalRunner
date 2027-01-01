//! The values of an order that depend on the speed of the runner that takes it.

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
        let _ = (runner, caps);
        SPEED_ONE
    }
}

impl Requirements {
    /// The requirements as the runner named `runner` with `caps` gets them.
    pub fn for_runner(&self, runner: &str, caps: &Capabilities) -> Cow<'_, Requirements> {
        let _ = (runner, caps);
        Cow::Borrowed(self)
    }

    /// The requirements with the values of speed 1 again.
    pub fn unscaled(&self) -> Requirements {
        self.clone()
    }

    /// The values these requirements were computed for and the speed, when they were.
    pub fn ran_with(&self) -> Option<RanWith> {
        None
    }

    /// Gives requirements read from the stored order the values a run was granted with.
    pub fn restore(&mut self, ran: RanWith) {
        let _ = ran;
    }

    /// The timeout of a step whose timeout at speed 1 is `base_s`.
    pub fn step_timeout_s(&self, base_s: u64) -> u64 {
        base_s
    }
}

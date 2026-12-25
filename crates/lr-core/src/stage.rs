//! The stages that compare brokers and the runners inside a broker: what the first stage finds
//! equal, the next one decides.

use crate::matching::Capabilities;
use crate::model::Zone;
use crate::scheduler::{Free, PoolLimits};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// The `order` of a zone stage: steps of zones, the most preferred first. The zones of one step
/// (`remote+lan`) are equal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct ZoneRanking(Vec<Vec<Zone>>);

impl ZoneRanking {
    /// Local, lan, remote.
    pub fn nearest_first() -> ZoneRanking {
        ZoneRanking(vec![vec![Zone::Local], vec![Zone::Lan], vec![Zone::Remote]])
    }

    /// Reads steps such as `["remote+lan", "local"]`: `local`, `lan` and `remote` exactly once
    /// each, `shared` at most once.
    pub fn parse(steps: &[String]) -> Result<ZoneRanking, String> {
        let steps: Vec<Vec<Zone>> = steps
            .iter()
            .map(|step| step.split('+').map(|z| z.trim().parse()).collect())
            .collect::<Result<_, String>>()?;
        let count = |zone: Zone| steps.iter().flatten().filter(|z| **z == zone).count();
        let once = [Zone::Local, Zone::Lan, Zone::Remote]
            .into_iter()
            .all(|z| count(z) == 1);
        if !once || count(Zone::Shared) > 1 {
            return Err(
                "must name local, lan and remote, each exactly once (shared is optional); zones of one step are joined with `+`"
                    .into(),
            );
        }
        Ok(ZoneRanking(steps))
    }

    /// The steps as they are written in a policy.
    pub fn steps(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|step| {
                let zones: Vec<&str> = step.iter().map(|z| z.as_str()).collect();
                zones.join("+")
            })
            .collect()
    }

    fn step_of(&self, zone: Zone) -> Option<usize> {
        self.0.iter().position(|step| step.contains(&zone))
    }

    /// The place of `zone`, smaller first. `shared` that no step names lies next to `local` on
    /// the side of `lan`, or is equal to them when they share a step.
    pub fn rank(&self, zone: Zone) -> usize {
        let place = |z: Zone| 2 * self.step_of(z).unwrap_or(self.0.len()) + 1;
        if zone != Zone::Shared || self.step_of(zone).is_some() {
            return place(zone);
        }
        let (local, lan) = (place(Zone::Local), place(Zone::Lan));
        match local.cmp(&lan) {
            std::cmp::Ordering::Less => local + 1,
            std::cmp::Ordering::Equal => local,
            std::cmp::Ordering::Greater => local - 1,
        }
    }
}

impl TryFrom<Vec<String>> for ZoneRanking {
    type Error = String;

    fn try_from(steps: Vec<String>) -> Result<ZoneRanking, String> {
        ZoneRanking::parse(&steps)
    }
}

impl From<ZoneRanking> for Vec<String> {
    fn from(ranking: ZoneRanking) -> Vec<String> {
        ranking.steps()
    }
}

impl fmt::Display for ZoneRanking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.steps().join(" > "))
    }
}

/// `prefer` of a resources stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    /// The smallest value first.
    Smallest,
    /// The largest value first.
    Largest,
}

impl Prefer {
    /// Its name in a policy.
    pub fn as_str(self) -> &'static str {
        match self {
            Prefer::Smallest => "smallest",
            Prefer::Largest => "largest",
        }
    }
}

impl FromStr for Prefer {
    type Err = String;

    fn from_str(s: &str) -> Result<Prefer, String> {
        match s {
            "smallest" => Ok(Prefer::Smallest),
            "largest" => Ok(Prefer::Largest),
            other => Err(format!(
                "unknown value `{other}`, expected smallest or largest"
            )),
        }
    }
}

/// `measure` of a resources stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Measure {
    /// Memory left after the order, MB.
    Memory,
    /// Cores left after the order.
    Cpu,
    /// The smaller of the shares of memory and cores left after the order, percent.
    Fill,
    /// The number of runners that suit the order. It says nothing about a single runner.
    Runners,
}

impl Measure {
    /// Its name in a policy.
    pub fn as_str(self) -> &'static str {
        match self {
            Measure::Memory => "memory",
            Measure::Cpu => "cpu",
            Measure::Fill => "fill",
            Measure::Runners => "runners",
        }
    }
}

impl FromStr for Measure {
    type Err = String;

    fn from_str(s: &str) -> Result<Measure, String> {
        match s {
            "memory" => Ok(Measure::Memory),
            "cpu" => Ok(Measure::Cpu),
            "fill" => Ok(Measure::Fill),
            "runners" => Ok(Measure::Runners),
            other => Err(format!(
                "unknown measure `{other}`, expected memory, cpu, fill or runners"
            )),
        }
    }
}

/// What a runner has left once an order runs on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftover {
    /// Memory left, MB.
    pub mem_mb: u64,
    /// Cores left.
    pub cpu: u32,
    /// The smaller of the shares of memory and cores left, hundredths of a percent of the
    /// capacity.
    pub share_bp: u32,
}

impl Leftover {
    /// What an order of `mem_mb` and `cpu` leaves on a runner with `caps`, of whose capacity
    /// within `pool` at most `free` is free. `mem_mb` includes the services the order would
    /// start on that runner.
    pub fn on(
        caps: &Capabilities,
        pool: &PoolLimits,
        free: Free,
        mem_mb: u64,
        cpu: u32,
    ) -> Leftover {
        let usable = (caps.mem_mb.min(pool.mem_mb), caps.cpu.min(pool.cpu));
        Leftover::after(usable, (free.mem_mb, free.cpu), mem_mb, cpu)
    }

    /// What is left of `capacity` (memory in MB, cores), of which at most `free` is free now,
    /// after an order of `mem_mb` and `cpu`.
    pub fn after(capacity: (u64, u32), free: (u64, u32), mem_mb: u64, cpu: u32) -> Leftover {
        let mem_left = capacity.0.min(free.0).saturating_sub(mem_mb);
        let cpu_left = capacity.1.min(free.1).saturating_sub(cpu);
        let share = |left: u64, of: u64| {
            left.saturating_mul(10_000)
                .checked_div(of)
                .map_or(0, |bp| u32::try_from(bp).unwrap_or(u32::MAX))
        };
        Leftover {
            mem_mb: mem_left,
            cpu: cpu_left,
            share_bp: share(mem_left, capacity.0)
                .min(share(u64::from(cpu_left), u64::from(capacity.1))),
        }
    }
}

/// The place of a value among others, smaller first: a value that is not known goes last, and
/// values of one bucket of the size `step` are equal.
pub fn bucket_key(value: Option<u64>, step: Option<u64>, prefer: Prefer) -> (bool, u64) {
    let Some(value) = value else {
        return (true, 0);
    };
    let bucket = value / step.unwrap_or(1).max(1);
    match prefer {
        Prefer::Smallest => (false, bucket),
        Prefer::Largest => (false, u64::MAX - bucket),
    }
}

/// A stage `by = "resources"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceStage {
    /// Which end goes first.
    pub prefer: Prefer,
    /// What is compared.
    pub measure: Measure,
    /// Values in one bucket of this size are equal: MB, cores, percent or runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
}

impl ResourceStage {
    /// The compared figure of `left`, in the unit of `step` (hundredths of a percent for
    /// `fill`); `None` for `runners`, which is no figure of a runner.
    pub fn of(&self, left: &Leftover) -> Option<u64> {
        match self.measure {
            Measure::Memory => Some(left.mem_mb),
            Measure::Cpu => Some(u64::from(left.cpu)),
            Measure::Fill => Some(u64::from(left.share_bp)),
            Measure::Runners => None,
        }
    }

    /// The place of a figure given by [`ResourceStage::of`], smaller first.
    pub fn key(&self, value: Option<u64>) -> (bool, u64) {
        let step = match self.measure {
            Measure::Fill => self.step.map(|s| s.saturating_mul(100)),
            _ => self.step,
        };
        bucket_key(value, step, self.prefer)
    }
}

impl fmt::Display for ResourceStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "resources {} {}",
            self.prefer.as_str(),
            self.measure.as_str()
        )?;
        let Some(step) = self.step else {
            return Ok(());
        };
        match self.measure {
            Measure::Memory => write!(f, ", step {step} MB"),
            Measure::Cpu | Measure::Runners => write!(f, ", step {step}"),
            Measure::Fill => write!(f, ", step {step}%"),
        }
    }
}

/// A stage that orders the runners of a broker, as an order carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum RunnerStage {
    /// By the zone of the runner relative to the client.
    Zone {
        /// The order of zones.
        order: ZoneRanking,
    },
    /// By what the runner has left after the order.
    Resources(ResourceStage),
}

impl fmt::Display for RunnerStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunnerStage::Zone { order } => write!(f, "zone {order}"),
            RunnerStage::Resources(stage) => stage.fmt(f),
        }
    }
}

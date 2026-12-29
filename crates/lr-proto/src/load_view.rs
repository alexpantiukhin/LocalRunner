use crate::Others;
use lr_core::{Dist, Timestamp};
use serde::{Deserialize, Serialize};

/// Filter of `load`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadFilter {
    /// Only runs of this client key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Only runs on this runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Only runs from this time on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
}

/// Load of a set of runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLoad {
    /// Runs counted.
    #[serde(default)]
    pub runs: u64,
    /// Runs that were lost.
    #[serde(default)]
    pub lost: u64,
    /// Time the runs held a runner, ms.
    #[serde(default)]
    pub busy_ms: u64,
    /// Declared memory times run time, MB*ms.
    #[serde(default)]
    pub mem_mb_ms: u64,
    /// Declared cores times run time, core*ms.
    #[serde(default)]
    pub cpu_ms: u64,
    /// Time in the queue, ms.
    #[serde(default)]
    pub wait_ms: Dist,
    /// Run time, ms.
    #[serde(default)]
    pub run_ms: Dist,
    /// Declared memory, MB.
    #[serde(default)]
    pub req_mem_mb: Dist,
    /// Declared cores.
    #[serde(default)]
    pub req_cpu: Dist,
    /// Declared timeout, s.
    #[serde(default)]
    pub req_timeout_s: Dist,
    /// Measured peak memory, MB.
    #[serde(default)]
    pub peak_mem_mb: Dist,
    /// Measured peak as a percentage of the declared memory.
    #[serde(default)]
    pub peak_vs_req_pct: Dist,
}

/// Why a runner takes the load it takes: of the runs of the window whose stored requirements
/// could be read, judged against the runners as they are now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FitCount {
    /// Runs that fit this runner and no other.
    #[serde(default)]
    pub only_here: u64,
    /// Runs that fit this runner and at least one more.
    #[serde(default)]
    pub any: u64,
}

/// Load of one runner with its capacity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerLoad {
    /// Runner name.
    pub runner: String,
    /// Memory of the runner, MB.
    #[serde(default)]
    pub mem_mb: u64,
    /// Cores of the runner.
    #[serde(default)]
    pub cpu: u32,
    /// Runs on it.
    #[serde(default)]
    pub load: RunLoad,
    /// The runs of the window this runner alone fits and those it shares with other runners;
    /// absent from older brokers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fits: Option<FitCount>,
}

/// Load of one client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientLoad {
    /// Client key.
    pub client: String,
    /// Client label.
    #[serde(default)]
    pub label: String,
    /// Runs of the client.
    #[serde(default)]
    pub load: RunLoad,
}

/// Orders the broker refused at intake for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedCount {
    /// Reason code, `rejected_*`.
    pub code: String,
    /// Orders refused for it.
    #[serde(default)]
    pub orders: u64,
    /// The explanation stored with the first of them.
    #[serde(default)]
    pub example: String,
    /// Labels (or keys) of the clients whose orders were refused.
    #[serde(default)]
    pub clients: Vec<String>,
}

/// Memory and cores of the pool that all runners of a broker share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolCapacity {
    /// Memory of the pool, MB.
    pub mem_mb: u64,
    /// Cores of the pool.
    pub cpu: u32,
}

/// The figures of one broker over the window of a load answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrokerFigures {
    /// Time the runs held a runner, ms.
    pub busy_ms: u64,
    /// Runs counted.
    pub runs: u64,
    /// Memory fill in hundredths of a percent; `None` without capacity.
    pub mem_fill_bp: Option<u32>,
    /// CPU fill in hundredths of a percent; `None` without capacity.
    pub cpu_fill_bp: Option<u32>,
}

/// Answer to `load`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadView {
    /// When the answer was computed.
    pub now: Timestamp,
    /// Start of the window the answer covers.
    pub since: Timestamp,
    /// The window was cut because there were more runs than the broker reads.
    #[serde(default)]
    pub truncated: bool,
    /// All runs of the window.
    #[serde(default)]
    pub all: RunLoad,
    /// By runner.
    #[serde(default)]
    pub runners: Vec<RunnerLoad>,
    /// By client.
    #[serde(default)]
    pub clients: Vec<ClientLoad>,
    /// Orders the broker refused in the window, by reason; they count in no other figure.
    /// Absent from older brokers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<Vec<RejectedCount>>,
    /// The pool of the broker; absent from older brokers and from an answer for one runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<PoolCapacity>,
    /// The figures cover only the runs of the asking client; absent from an older broker, which
    /// does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_only: Option<bool>,
    /// The runs of the other clients; only with `own_only` and as far as `[visibility]` allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others: Option<Others>,
}

impl LoadView {
    /// Busy time, runs and fill of the broker as a whole. The capacity is the pool over the
    /// window and every used time counts against it; without a pool it is the sum of the runner
    /// capacities, and the used time of a runner without capacity is left out.
    pub fn broker_figures(&self) -> BrokerFigures {
        let period_ms = u128::from(self.now.0.saturating_sub(self.since.0));
        let mut figures = BrokerFigures::default();
        let (mut mem_used, mut cpu_used) = (0u128, 0u128);
        let (mut mem_capacity, mut cpu_capacity) = (0u128, 0u128);
        for r in &self.runners {
            figures.busy_ms = figures.busy_ms.saturating_add(r.load.busy_ms);
            figures.runs = figures.runs.saturating_add(r.load.runs);
            if self.pool.is_none() && r.mem_mb == 0 && r.cpu == 0 {
                continue;
            }
            mem_used += u128::from(r.load.mem_mb_ms);
            cpu_used += u128::from(r.load.cpu_ms);
            mem_capacity += u128::from(r.mem_mb) * period_ms;
            cpu_capacity += u128::from(r.cpu) * period_ms;
        }
        if let Some(pool) = self.pool {
            mem_capacity = u128::from(pool.mem_mb) * period_ms;
            cpu_capacity = u128::from(pool.cpu) * period_ms;
        }
        figures.mem_fill_bp = fill_bp(mem_used, mem_capacity);
        figures.cpu_fill_bp = fill_bp(cpu_used, cpu_capacity);
        figures
    }
}

/// Used time over capacity time in hundredths of a percent; `None` without capacity.
pub fn fill_bp(used: u128, capacity: u128) -> Option<u32> {
    if capacity == 0 {
        return None;
    }
    Some(u32::try_from(used * 10_000 / capacity).unwrap_or(u32::MAX))
}

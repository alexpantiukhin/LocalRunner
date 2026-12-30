use crate::{Others, RejectedCount};
use lr_core::{Summary, Timestamp};
use serde::{Deserialize, Serialize};

/// The figures of one row of the load tab: a broker, a runner or a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupReport {
    /// Broker, runner or client name.
    pub name: String,
    /// Client key of a client row, the value the client filter takes; `name` is its label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Broker of a runner row.
    #[serde(default)]
    pub broker: Option<String>,
    /// Runners in the row.
    #[serde(default)]
    pub runners: u64,
    /// Memory of the runners, MB.
    #[serde(default)]
    pub mem_mb: u64,
    /// Cores of the runners.
    #[serde(default)]
    pub cpu: u32,
    /// Runs counted.
    #[serde(default)]
    pub runs: u64,
    /// Runs that were lost.
    #[serde(default)]
    pub lost: u64,
    /// Time the runs held a runner, ms.
    #[serde(default)]
    pub busy_ms: u64,
    /// Requested memory time over memory capacity time, in basis points; not capped.
    #[serde(default)]
    pub mem_fill_bp: Option<u32>,
    /// Requested core time over core capacity time, in basis points; not capped.
    #[serde(default)]
    pub cpu_fill_bp: Option<u32>,
    /// Time in the queue, ms; only on client rows.
    #[serde(default)]
    pub wait_ms: Option<Summary>,
    /// Run time, ms.
    #[serde(default)]
    pub run_ms: Option<Summary>,
    /// Declared memory, MB.
    #[serde(default)]
    pub req_mem_mb: Option<Summary>,
    /// Declared cores.
    #[serde(default)]
    pub req_cpu: Option<Summary>,
    /// Declared timeout, s.
    #[serde(default)]
    pub req_timeout_s: Option<Summary>,
    /// Measured peak memory, MB.
    #[serde(default)]
    pub peak_mem_mb: Option<Summary>,
    /// Measured peak as a percentage of the declared memory.
    #[serde(default)]
    pub peak_vs_req_pct: Option<Summary>,
    /// Runs of the window that fit only this runner; only on runner rows of brokers that count
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_here: Option<u64>,
    /// Runs of the window that fit this runner and at least one more; as `only_here`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any: Option<u64>,
    /// As `own_only` of the load view; only on broker rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_only: Option<bool>,
    /// As `others` of the load view; only on broker rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others: Option<Others>,
}

/// The load of the brokers of a hub in one window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadReport {
    /// When the report was built.
    pub taken_at: Timestamp,
    /// Start of the window.
    pub since: Timestamp,
    /// A broker cut its window.
    #[serde(default)]
    pub truncated: bool,
    /// One row per broker.
    #[serde(default)]
    pub brokers: Vec<GroupReport>,
    /// One row per runner.
    #[serde(default)]
    pub runners: Vec<GroupReport>,
    /// One row per client, merged across brokers.
    #[serde(default)]
    pub clients: Vec<GroupReport>,
    /// Time in the queue over all brokers, ms.
    #[serde(default)]
    pub wait_ms: Option<Summary>,
    /// Brokers that could not answer the load request; their figures are not in the report, except
    /// those of the brokers in `stale`.
    #[serde(default)]
    pub without_load: Vec<String>,
    /// Brokers whose answer is still awaited; their figures are not in the report, except those
    /// of the brokers in `stale`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    /// Brokers whose figures in the report are those of an older answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<String>,
    /// Orders the brokers refused, by reason, merged across brokers; absent when no broker
    /// counts them. Refusals made by the hub itself are not stored and not counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<Vec<RejectedCount>>,
}

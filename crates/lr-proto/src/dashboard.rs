use crate::api::{HeldSlot, JobDetail, PoolLoad, QueueEvent, RunnerInfo, WaitingSlot};
use crate::card_rows::CardRow;
use crate::ipc::BrokerStatus;
use lr_core::Timestamp;
use serde::{Deserialize, Serialize};

/// Where a job of the dashboard stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardList {
    /// Executing on a runner.
    Running,
    /// Waiting in a broker queue.
    Queued,
    /// Waiting in the hub's outbox for an unreachable broker.
    Outbox,
    /// Finished.
    History,
    /// A list of a newer minor version.
    #[serde(other)]
    Unknown,
}

/// One job as every tab of the dashboard shows it: the full card plus its place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardJob {
    /// Broker that holds it; `None` for an order still in the outbox without a target.
    pub broker: Option<String>,
    /// Which list it belongs to.
    pub list: DashboardList,
    /// Position in the queue from 1.
    #[serde(default)]
    pub position: Option<u32>,
    /// The card: summary, project, source, label, note, directory, steps.
    pub detail: JobDetail,
    /// Last lines of the current step of a running job.
    #[serde(default)]
    pub last_lines: Vec<String>,
    /// The broker is unreachable and this row is the last known value.
    #[serde(default)]
    pub stale: bool,
    /// The kind of the wait of a queued job, as [`crate::QueueItem::wait_code`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_code: Option<String>,
    /// The effective priority of a queued job, as [`crate::QueueItem::priority`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// What the job asked for, as [`crate::QueueItem::requested`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<crate::Requested>,
    /// What the job needs from a runner as rows, built once for the CLI and the page; empty
    /// when the broker gave none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<CardRow>,
    /// The held slot of an unmanaged runner this running row stands for; absent for a job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<HeldSlot>,
    /// The waiting slot of an unmanaged runner this queued row stands for; absent for a job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_slot: Option<WaitingSlot>,
    /// How the job ended in words, as [`crate::ending_words`]; absent when there is nothing to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<String>,
    /// The brokers that gave the order back before this record, the earliest first, as far as
    /// the history that was read shows them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_from: Vec<String>,
}

/// A broker whose part of a view could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SilentBroker {
    /// Broker name.
    pub broker: String,
    /// Why it was not read.
    pub note: String,
    /// The answer is still awaited: it is added when it comes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// The runners of one broker with its pool load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerRunners {
    /// Broker name.
    pub broker: String,
    /// Pool load.
    pub pool: PoolLoad,
    /// Runners.
    pub runners: Vec<RunnerInfo>,
    /// The broker is unreachable, or did not answer the read, and these are the last known
    /// values (empty when none were known).
    #[serde(default)]
    pub stale: bool,
    /// Why the values are not fresh (`no answer in 3 s`); absent when they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The broker is reachable and its answer is still awaited.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// Everything the dashboard page shows at one moment (spec 9.1, 9.3); one model feeds the
/// live page and the HTML snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    /// When the snapshot was taken.
    pub taken_at: Timestamp,
    /// Known brokers with availability and outbox size.
    pub brokers: Vec<BrokerStatus>,
    /// Running, queued, outbox and finished jobs.
    pub jobs: Vec<DashboardJob>,
    /// Runners per broker.
    pub runners: Vec<BrokerRunners>,
    /// The card of each runner as rows, the rows `runners <name>` prints; empty from an older
    /// hub.
    #[serde(default)]
    pub runner_cards: Vec<RunnerCardRows>,
    /// Which part of the history the finished jobs are; absent when the brokers do not report
    /// the total, so the page cannot page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_page: Option<HistoryPage>,
    /// How many queued orders the rows show against how many the brokers hold; absent when
    /// the brokers do not report the total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_count: Option<GridCount>,
    /// The brokers whose finished runs are missing here or are the last known ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_silent: Vec<SilentBroker>,
    /// The reachable brokers whose running and queued jobs are missing here or are the last known
    /// ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue_silent: Vec<SilentBroker>,
}

/// The card of one runner as rows, built once for the CLI and the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerCardRows {
    /// Broker that holds the runner.
    pub broker: String,
    /// Runner name.
    pub runner: String,
    /// The rows of the card, in order.
    pub rows: Vec<CardRow>,
}

/// The part of the history a snapshot carries: up to `limit` runs from run number `offset` (from
/// 0, newest first) of the `total` runs of all brokers together that the search matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    /// Runs skipped of the merged history.
    pub offset: u64,
    /// Page size.
    pub limit: u64,
    /// Runs of all brokers that the search matches.
    pub total: u64,
    /// Whether `total` is only an upper bound: records of moved orders that were not matched
    /// with their final record are counted in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
    /// Whether `total` counts only the brokers that answered: some of the brokers asked did not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// A grid that a hard limit may have cut: the rows it shows and the rows there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCount {
    /// Rows shown.
    pub shown: u64,
    /// Rows the brokers hold.
    pub total: u64,
}

/// A live update of the dashboard: an event of one broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardEvent {
    /// Broker that sent it.
    pub broker: String,
    /// The event.
    pub event: QueueEvent,
}

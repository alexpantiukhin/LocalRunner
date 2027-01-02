use crate::caps::WireCapabilities;
use crate::common::ServiceReport;
use crate::history_select::HistorySelect;
use crate::load_view::{LoadFilter, LoadView};
use crate::reason::ReasonCode;
use crate::stats_view::StatsView;
use lr_core::{JobId, JobState, RanWith, Requirements, StepState, Timestamp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Default and largest page of `history`.
pub const HISTORY_LIMIT_DEFAULT: u64 = 100;
/// Largest page of `history`; a larger request is cut to it.
pub const HISTORY_LIMIT_MAX: u64 = 500;
/// Default size of each list of `status`.
pub const STATUS_LIMIT_DEFAULT: u64 = 50;
/// Largest size of each list of `status`.
pub const STATUS_LIMIT_MAX: u64 = 200;

/// The page size to use: `requested` or `default`, at least 1 and at most `max`.
pub fn effective_limit(requested: Option<u64>, default: u64, max: u64) -> u64 {
    requested.unwrap_or(default).clamp(1, max)
}

/// Where a job came from, as a filter value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireSource {
    /// Terminal or agent session.
    Session,
    /// GitHub Actions job.
    Github,
}

/// Filter of the `status` view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusFilter {
    /// Project.
    pub project: Option<String>,
    /// Source kind.
    pub source: Option<WireSource>,
    /// Label `--as`.
    pub label: Option<String>,
    /// Size of each list; bounded by [`STATUS_LIMIT_MAX`].
    pub limit: Option<u64>,
    /// Continue the queue list after the `next` token of the previous answer.
    pub cursor: Option<String>,
    /// Which orders that left the queue `recent` lists (`status --recent`); without it the
    /// latest [`StatusFilter::effective_limit`] ones. Absent from older senders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent: Option<RecentFilter>,
}

/// The orders that left the queue (finished, failed, cancelled, withdrawn, rejected) that
/// `status` lists in `recent`, newest end first; every set field must hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFilter {
    /// At most this many; bounded by [`STATUS_LIMIT_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// Only orders that ended at or after this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
}

impl RecentFilter {
    /// How many to list at most: `count`, else [`STATUS_LIMIT_MAX`] with `since` and
    /// `default` without it.
    pub fn effective_count(&self, default: u64) -> u64 {
        let fallback = if self.since.is_some() {
            STATUS_LIMIT_MAX
        } else {
            default
        };
        effective_limit(self.count, fallback, STATUS_LIMIT_MAX)
    }
}

impl StatusFilter {
    /// The bounded list size.
    pub fn effective_limit(&self) -> u64 {
        effective_limit(self.limit, STATUS_LIMIT_DEFAULT, STATUS_LIMIT_MAX)
    }
}

/// Filter of `history` (spec 8); every set field must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFilter {
    /// Client key.
    pub client: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Source kind.
    pub source: Option<WireSource>,
    /// Label `--as`.
    pub label: Option<String>,
    /// Profile.
    pub profile: Option<String>,
    /// State.
    pub state: Option<JobState>,
    /// Platform.
    pub platform: Option<String>,
    /// Runner.
    pub runner: Option<String>,
    /// Only runs queued at or after this time.
    pub since: Option<Timestamp>,
    /// Only runs that were running at some moment at or after this time: started, and not
    /// finished before it (a run still going counts). Absent from older senders, and an older
    /// broker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_since: Option<Timestamp>,
    /// Only runs that started at or before this time. Absent from older senders, and an older
    /// broker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_until: Option<Timestamp>,
    /// Only runs that are not final.
    pub active_only: bool,
    /// Maximum number of runs; bounded by [`HISTORY_LIMIT_MAX`].
    pub limit: Option<u64>,
    /// Continue after the `next` token of the previous answer.
    pub cursor: Option<String>,
    /// Skip this many runs of the list, newest first; wins over `cursor`. Absent from older
    /// senders, and an older broker ignores it and answers the first page (it also leaves
    /// `total` out of the answer, which tells the sender so).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Only runs of the asking client (`history` without `--all` or `--client`); the broker
    /// puts the asker's key in place of `client`. Absent from older senders.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    /// Only orders or only the holds of slots of unmanaged runners; absent shows both.
    /// Absent from older senders, and an older broker ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RunKind>,
    /// Only the records of orders the broker gave back (`moved`), or only the others: a moved
    /// order did not end here. Absent shows both; absent from older senders, and an older broker
    /// ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<bool>,
    /// Only the finished runs this search selects, judged by what the asker may see of them.
    /// Absent from older senders; an older broker ignores it, which the missing `selected` of its
    /// answer tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<Box<HistorySelect>>,
    /// Only the runs with these job ids. Absent from older senders; an older broker ignores it,
    /// which the missing `selected` of its answer tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<Vec<JobId>>,
}

/// What a history record is: an order that ran, or the hold of a slot of an unmanaged runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// An order of a client.
    Order,
    /// The hold of a slot of an unmanaged runner.
    Slot,
}

impl RunKind {
    /// The kind of the record with this job id: the hold of a slot has the id
    /// `<runner> (slot @<start in ms>)`.
    pub fn of(job: &lr_core::JobId) -> RunKind {
        if job.0.contains(" (slot @") {
            RunKind::Slot
        } else {
            RunKind::Order
        }
    }
}

impl HistoryFilter {
    /// The bounded page size.
    pub fn effective_limit(&self) -> u64 {
        effective_limit(self.limit, HISTORY_LIMIT_DEFAULT, HISTORY_LIMIT_MAX)
    }
}

/// Filter of `stats` (spec 8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsFilter {
    /// Client key.
    pub client: Option<String>,
    /// Project.
    pub project: Option<String>,
    /// Profile.
    pub profile: Option<String>,
    /// Only runs queued at or after this time.
    pub since: Option<Timestamp>,
}

/// What a subscription delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// Queue and job changes.
    Queue,
    /// Runner and service changes.
    Runners,
    /// A topic of a newer minor version.
    #[serde(other)]
    Unknown,
}

/// Read requests of the CLI and the dashboard (spec 3.9, 9.3).
///
/// Compatibility rule for every message of the protocol: a new field is an `Option` or has a
/// serde default, and unknown fields are ignored; an unknown tag of a nested enum becomes
/// its `Unknown` variant instead of failing the whole message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ReadRequest {
    /// Queue and running jobs with steps and wait reasons.
    Status(StatusFilter),
    /// Finished and active runs.
    History(HistoryFilter),
    /// Like `history`, with the full record of each run (steps, canceller); answered with
    /// [`ReadReply::Details`], by an older broker with [`ReadReply::Unknown`].
    HistoryDetails(HistoryFilter),
    /// The full record of one run.
    HistoryShow {
        /// The job.
        job: JobId,
        /// Client key of the run when several clients use this JobId.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
    },
    /// Why a job waits.
    Explain {
        /// The job.
        job: JobId,
        /// Client key of the run when several clients use this JobId.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
    },
    /// The stored log; with `follow` a running job's log is streamed as `log_chunk`.
    Log {
        /// The job.
        job: JobId,
        /// Only this step.
        step: Option<String>,
        /// Only the last lines.
        tail: Option<u64>,
        /// Keep streaming.
        follow: bool,
        /// Client key of the run when several clients use this JobId.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        /// The asker holds a log of any length in frames of a few KB, so the broker need not
        /// limit their number. Set by a hub; absent (`false`) from senders of an earlier minor
        /// version, which drop a log read of 1024 frames they did not pass on yet.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        small_frames: bool,
    },
    /// Statistics and saturation.
    Stats(StatsFilter),
    /// Load of the runners and clients; answered with [`ReadReply::Load`], by an older broker
    /// with [`ReadReply::Unknown`].
    Load(LoadFilter),
    /// Runners with load, tags, services and cache.
    Runners,
    /// Subscribe to events.
    Subscribe {
        /// What to deliver.
        topics: Vec<Topic>,
    },
    /// Cancel a subscription.
    Unsubscribe {
        /// Subscription id.
        sub: u64,
    },
    /// Which runners suit these requirements of an order of the asking client, with the zone of
    /// each runner judged relative to that client; answered with [`ReadReply::Fits`], by an
    /// older broker with [`ReadReply::Unknown`].
    Fits {
        /// What the order needs; `requirements.commands` names the commands of its steps, which
        /// the broker keeps only for a client limited to named commands, as it does for an order.
        needs: JobNeeds,
    },
    /// Which of the secrets named the policy allows the label of the asking client; answered
    /// with [`ReadReply::SecretAccess`], by an older broker with [`ReadReply::Unknown`]. It tells
    /// neither the rest of the policy nor any value.
    SecretAccess {
        /// The names asked about.
        names: BTreeSet<String>,
    },
    /// Stop streaming the log that the read call `req` of this connection follows (the viewer
    /// went away); answered with [`ReadReply::Unsubscribed`] carrying `req`.
    Unfollow {
        /// The `req` of the following `log` call.
        req: u64,
    },
    /// The speed measurement the broker keeps in its own queue; answered at once with
    /// [`ReadReply::Measurement`], by an older broker with [`ReadReply::Unknown`]. Without
    /// `queue` and `cancel` it only asks.
    Measurement {
        /// Put a measurement of every runner ahead of the waiting orders, unless one is there.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queue: bool,
        /// Measure the machine of the broker too, and of its runners only those of other
        /// machines: asked of the broker of the asker's own machine.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unit: bool,
        /// Drop the measurement.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancel: bool,
    },
    /// A request of a newer minor version; answered with [`ReadReply::Unknown`].
    #[serde(other)]
    Unknown,
}

/// A run in a list. Fields that the broker's visibility policy hides from other clients are
/// `None` (spec 3.2: `summary` shows id, state, platform, runner, times and client label).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSummary {
    /// The job.
    pub job: JobId,
    /// Label of the client key.
    pub client_label: String,
    /// State.
    pub state: JobState,
    /// Platform.
    pub platform: Option<String>,
    /// Runner.
    pub runner: Option<String>,
    /// When it was queued.
    pub queued_at: Timestamp,
    /// Start on the broker clock.
    pub started_at: Option<Timestamp>,
    /// End.
    pub finished_at: Option<Timestamp>,
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Reason code of a non-regular end.
    pub reason: Option<ReasonCode>,
    /// Project; hidden at `summary`.
    pub project: Option<String>,
    /// Label `--as`; hidden at `summary`.
    pub label: Option<String>,
    /// Profile; hidden at `summary`.
    pub profile: Option<String>,
    /// Source of the identity (session or GitHub); hidden at `summary`. Absent from older peers.
    #[serde(default)]
    pub source: Option<WireSource>,
    /// Note `--note`; hidden at `summary`. Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Working directory of the submitter; hidden at `summary`. Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Job timeout in seconds; hidden at `summary`. Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// Link to the GitHub run of a `github` job; hidden at `summary`. Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_run_url: Option<String>,
    /// Peak memory in MB reported when the job ended; hidden at `summary`, absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_mem_mb: Option<u64>,
    /// Peak disk use in MB reported when the job ended; hidden at `summary`, absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_disk_mb: Option<u64>,
    /// How long the job was at its CPU quota, when that was noticeable; hidden at `summary`, absent
    /// from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_held: Option<lr_core::CpuHeld>,
    /// Labels of the profile of a queued or running job; hidden at `summary`, empty for a finished
    /// job and absent from older peers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Who ended the order early: the `--as` label of `cancel`, the sender label of a withdrawn
    /// order, `upgrade` or `down` for a runner stopped by them, `lock` for a runner that
    /// stopped while an upgrade lock held it in drain, `broker` for a refusal or a return;
    /// absent when not known (never empty), hidden at `summary`, absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_by: Option<String>,
    /// Zone of the runner the run was granted to, relative to its client; absent while it waits,
    /// for a run granted before the broker kept it, and from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<lr_core::Zone>,
    /// Priority of the order when it was granted; hidden at `summary`, absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// The rule the priority came from; hidden at `summary`, absent when no rule set it and from
    /// older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

/// A step of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepView {
    /// Position from 0.
    pub ord: u32,
    /// Name.
    pub name: String,
    /// State.
    pub state: StepState,
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Start.
    pub started_at: Option<Timestamp>,
    /// End.
    pub finished_at: Option<Timestamp>,
    /// Step timeout.
    pub timeout_s: u64,
}

/// The full record of a run (`history show`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobDetail {
    /// The summary.
    pub summary: JobSummary,
    /// Note of the submitter.
    pub note: Option<String>,
    /// Working directory on the client.
    pub cwd: Option<String>,
    /// OS user of the submitter.
    pub os_user: Option<String>,
    /// Source kind.
    pub source: Option<WireSource>,
    /// Link to the GitHub run.
    pub github_run_url: Option<String>,
    /// Steps.
    pub steps: Vec<StepView>,
    /// Names of the secrets requested, never values.
    pub secrets: Vec<String>,
    /// Who cancelled it, as in [`JobSummary::cancelled_by`]; absent when not known.
    pub cancelled_by: Option<String>,
    /// The free text the user gave with the cancel or, for a run that ended `runner_restarted`,
    /// what the runner told about it, with the cause; absent without one, for a reader who does
    /// not see the order fields, and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_text: Option<String>,
    /// Why it waits, for a queued job.
    pub wait_reason: Option<String>,
    /// What the order needs from a runner, read from the stored order; absent for a reader who
    /// does not see the order fields, when the stored order cannot be read, and from an older
    /// broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<JobNeeds>,
    /// Operating system the runner reported when the order was assigned to it, kept with the
    /// run: it outlives the runner record. Absent for a run granted before the broker kept it,
    /// while the order has no runner yet, for a live job and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_os: Option<String>,
}

/// A running job with steps and the tail of the current step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningView {
    /// The run.
    pub summary: JobSummary,
    /// Steps.
    pub steps: Vec<StepView>,
    /// Last lines of the current step.
    pub last_lines: Vec<String>,
    /// How long before this answer the log of the run last received output, in milliseconds on
    /// the broker clock; absent while it has had none, for a reader who does not see the
    /// order fields, and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output_ago_ms: Option<u64>,
    /// What the job asked for; absent for a reader who does not see the order fields and from
    /// an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<Requested>,
    /// What the job needs from a runner; absent for a reader who does not see the order
    /// fields and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<JobNeeds>,
}

/// What an order needs from a runner: the requirements its profile gives and the profile
/// arguments the submitter passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobNeeds {
    /// The requirements of the order.
    pub requirements: Requirements,
    /// The profile arguments (`--arg`), as given.
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    /// The values the profile arguments had (see [`OrderSpec::bound_args`]). Absent from an
    /// older broker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_args: Vec<(String, String)>,
    /// The submitter gave no `--zones`; see [`OrderSpec::zones_default`]. Absent from an older
    /// broker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zones_default: bool,
    /// The values the run was granted with, for an order with formulas; absent before the grant
    /// and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_with: Option<RanWith>,
}

/// What an order asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requested {
    /// Memory in MB.
    pub mem_mb: u64,
    /// CPU cores.
    pub cpu: u32,
    /// Tags it needs, sorted.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Requested {
    /// `4096 MB, 2 CPU, tags a, b`.
    pub fn describe(&self) -> String {
        let mut text = format!("{} MB, {} CPU", self.mem_mb, self.cpu);
        if !self.tags.is_empty() {
            text.push_str(&format!(", tags {}", self.tags.join(", ")));
        }
        text
    }
}

/// A job ahead of a waiting order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockingJob {
    /// The job.
    pub job: JobId,
    /// Its `--as` label.
    pub label: Option<String>,
    /// Its profile.
    pub profile: Option<String>,
    /// Whether it holds the runner now (else it is queued ahead).
    pub running: bool,
    /// Seconds since it started; 0 for a job that is not running.
    pub elapsed_s: u64,
    /// Its timeout in seconds.
    pub timeout_s: u64,
    /// The unmanaged runner whose held slot this is: then `elapsed_s` is how long the slot has
    /// been held and `timeout_s` its time to live, a ceiling and not the expected hold. Absent
    /// for an order and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

impl BlockingJob {
    /// How far along it is: `3 min of 30 min`, `timeout 10 min` for a queued job, `held 6 min`
    /// for a slot.
    pub fn timing(&self) -> String {
        match (&self.slot, self.running) {
            (Some(_), _) => format!("held {}", span(self.elapsed_s)),
            (None, true) => format!("{} of {}", span(self.elapsed_s), span(self.timeout_s)),
            (None, false) => format!("timeout {}", span(self.timeout_s)),
        }
    }
}

/// A slot an unmanaged runner holds: the whole pool, until its hook releases it or its time to
/// live runs out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldSlot {
    /// The unmanaged runner.
    pub runner: String,
    /// When the slot was granted, on the broker clock.
    pub held_since: Timestamp,
    /// How long the slot had been held when the broker answered, in seconds.
    pub held_s: u64,
    /// Its time to live in seconds: the ceiling of the hold, not its expected length.
    pub ttl_s: u64,
    /// The client label the slot is planned as, the same one an order of that client carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_label: Option<String>,
    /// The priority the rules of the policy give the slot, as for an order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
}

/// A slot an unmanaged runner asked for and waits for: its hook holds the job of that runner
/// until the broker grants the whole pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingSlot {
    /// The unmanaged runner.
    pub runner: String,
    /// When its hook asked for the slot, on the broker clock.
    pub waiting_since: Timestamp,
    /// How long it had waited when the broker answered, in seconds.
    pub waiting_s: u64,
    /// Why it waits, worded as the wait reason of an order; absent before the planner has
    /// looked at it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    /// The kind of the wait, as [`QueueItem::wait_code`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_code: Option<String>,
    /// The client label the slot is planned as, the same one an order of that client carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_label: Option<String>,
    /// The priority the rules of the policy give the slot, as for an order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// Its place in the broker's waiting list, orders and slots together, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

/// The wait of a queued order in parts, for a reader that lays it out itself; the same facts
/// as the text of `explain`, without who the order waits for and the bound, which are
/// [`WaitDetail`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitParts {
    /// Why it waits.
    pub reason: String,
    /// The runners that do not suit it, one `name: why` each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsuited: Vec<String>,
    /// The labels of the profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Where the priority comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// The rule or list by which the broker prefers runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_order: Option<String>,
    /// How the hub chose the broker; filled by the hub, never by the broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<String>,
    /// Why the hub has not moved the order to another broker; filled by the hub, never by the
    /// broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_moved: Option<String>,
}

/// Who a waiting order waits for and for how long at most.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitDetail {
    /// The jobs ahead whose fields the reader may see, running ones first.
    pub blocking: Vec<BlockingJob>,
    /// How many jobs ahead the reader may not see: they are in the bound, not named.
    #[serde(default)]
    pub unnamed: u32,
    /// The remaining timeouts of the running jobs ahead plus the full timeouts of the queued
    /// jobs ahead, in seconds: the wait is no longer than this, and with several runners or
    /// jobs that run in parallel it is shorter.
    pub bound_s: u64,
    /// How long the wait typically is, in seconds, by the finished runs of the profiles ahead;
    /// filled by the reader, never by the broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typical_s: Option<u32>,
}

fn span(s: u64) -> String {
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

impl WaitDetail {
    /// The running jobs ahead as `order j1 (profile p, label l, 3 min of 30 min)`, joined by
    /// commas, then how many more are ahead; empty when nothing is ahead.
    pub fn blockers(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for b in self
            .blocking
            .iter()
            .filter(|b| b.running && b.slot.is_none())
        {
            parts.push(format!(
                "order {} ({}{}{} of {})",
                b.job,
                b.profile
                    .as_deref()
                    .map(|p| format!("profile {p}, "))
                    .unwrap_or_default(),
                b.label
                    .as_deref()
                    .map(|l| format!("label {l}, "))
                    .unwrap_or_default(),
                span(b.elapsed_s),
                span(b.timeout_s)
            ));
        }
        let queued = self.blocking.iter().filter(|b| !b.running).count() as u32 + self.unnamed;
        let mut text = parts.join(", ");
        if queued > 0 {
            if !text.is_empty() {
                text.push_str(" and ");
            }
            text.push_str(&format!("{queued} more ahead"));
        }
        text
    }

    /// `waits for the slot of ci (held 6 min)`: the held slots of unmanaged runners that hold
    /// the pool; `None` when no slot is held.
    pub fn slot_wait(&self) -> Option<String> {
        let held: Vec<String> = self
            .blocking
            .iter()
            .filter_map(|b| {
                b.slot
                    .as_deref()
                    .map(|name| format!("{name} (held {})", span(b.elapsed_s)))
            })
            .collect();
        match held.len() {
            0 => None,
            1 => Some(format!("waits for the slot of {}", held[0])),
            _ => Some(format!("waits for the slots of {}", held.join(", "))),
        }
    }

    /// The bound alone: `no later than 31 min`, or `up to 2 h 0 min by the slot TTL` when a
    /// held slot is ahead.
    pub fn short_bound(&self) -> String {
        match self.blocking.iter().any(|b| b.slot.is_some()) {
            true => format!("up to {} by the slot TTL", span(self.bound_s)),
            false => format!("no later than {}", span(self.bound_s)),
        }
    }

    /// `no later than 31 min: ...`, worded as a bound and not as a forecast. When a held slot is
    /// ahead, the bound counts its time to live, so it is worded as the TTL ceiling.
    pub fn bound(&self) -> String {
        if self.blocking.iter().any(|b| b.slot.is_some()) {
            let slot_s: u64 = self
                .blocking
                .iter()
                .filter(|b| b.slot.is_some())
                .map(|b| b.timeout_s.saturating_sub(b.elapsed_s))
                .sum();
            let rest_s = self.bound_s.saturating_sub(slot_s);
            let released =
                "the slot is released when the job of its runner ends, usually much sooner";
            if rest_s == 0 {
                return format!(
                    "up to {} by the slot TTL, a ceiling and not a forecast: {released}",
                    span(self.bound_s)
                );
            }
            return format!(
                "up to {}: {} of the remaining slot TTL plus {} of the timeouts of the jobs ahead, a ceiling and not a forecast: {released}",
                span(self.bound_s),
                span(slot_s),
                span(rest_s)
            );
        }
        format!(
            "no later than {}: the remaining timeouts of the running jobs ahead plus the timeouts of the queued ones, shorter with several runners",
            span(self.bound_s)
        )
    }
}

/// A queued order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    /// The order as a run.
    pub summary: JobSummary,
    /// Position in the queue from 1.
    pub position: u32,
    /// Why it waits.
    pub wait_reason: Option<String>,
    /// The kind of the wait (`runner_busy`, `memory`, `cpu`, `tag`, `rule`, `no_runner`,
    /// `offline`, `reserved`, `directory`), hidden with the reason. Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_code: Option<String>,
    /// The effective priority the policy gives the order, greater first (the first matching
    /// rule that sets one, else 0), hidden from a reader who may not see the order's fields.
    /// Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    /// What the order asks for, hidden from a reader who may not see its fields. Absent from
    /// older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<Requested>,
    /// Who it waits for and the upper bound of the wait, for an order that waits for capacity
    /// (`runner_busy`, `memory`, `cpu`, `tag`, `directory`), hidden with the reason. Absent
    /// from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<WaitDetail>,
    /// What the order needs from a runner, hidden from a reader who may not see its fields.
    /// Absent from older peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<JobNeeds>,
}

/// Pool load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolLoad {
    /// Memory in use.
    pub used_mem_mb: u64,
    /// Pool memory.
    pub total_mem_mb: u64,
    /// CPU in use.
    pub used_cpu: u32,
    /// Pool CPU.
    pub total_cpu: u32,
}

/// The `status` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusView {
    /// Running jobs.
    pub running: Vec<RunningView>,
    /// Queue, head first.
    pub queue: Vec<QueueItem>,
    /// Latest finished jobs.
    pub recent: Vec<JobSummary>,
    /// Pool load.
    pub pool: PoolLoad,
    /// Token for the next part of the queue, `None` at the end.
    pub next: Option<String>,
    /// How many orders the filter matches in the whole queue, whatever the size of the list;
    /// absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_total: Option<u32>,
    /// The slots that unmanaged runners hold, shown with the running jobs; empty when none is
    /// held and from an older broker. When the filter names a project, a label or a source,
    /// only the slots that block an order the filter matches are listed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<HeldSlot>,
    /// The slots that unmanaged runners asked for and wait for, shown with the queue; empty
    /// when none waits, when the filter names a project, a label or a source, and from an
    /// older broker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_slots: Vec<WaitingSlot>,
}

/// A tag held by a running job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldTag {
    /// Tag.
    pub tag: String,
    /// Holder.
    pub job: JobId,
    /// Whether nobody else may hold it.
    pub exclusive: bool,
}

/// How recently a runner was heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerLiveness {
    /// Heard within the last one and a half heartbeat intervals (22.5 s at the default 15 s).
    Online,
    /// Connected, but a heartbeat is overdue; it is not given work.
    Stale,
    /// Not connected, or silent for the offline limit; also what an unknown value reads as.
    #[serde(other)]
    Offline,
}

impl RunnerInfo {
    /// Whether the runner is offline and has been silent for [`LONG_OFFLINE_S`] or longer, by the
    /// silence the broker measured; false for a broker too old to report it.
    pub fn long_offline(&self) -> bool {
        let gone = match self.liveness {
            Some(RunnerLiveness::Offline) => true,
            Some(_) => false,
            None => !self.online,
        };
        gone && self.silent_for_s.is_some_and(|s| s >= LONG_OFFLINE_S)
    }
}

/// How a runner is connected to the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerKind {
    /// Connected over the local channel of the broker on this machine.
    Local,
    /// Connected by key; never in the zone `local`.
    Joined,
    /// A third-party runner on this machine that holds a slot of the pool through hooks; it
    /// has no connection to the broker.
    Unmanaged,
    /// A kind this version does not know.
    #[serde(other)]
    Unknown,
}

/// The kind of a third-party runner that holds a slot of the pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmanagedKind {
    /// A GitHub Actions self-hosted runner.
    Actions,
    /// A kind this version does not know.
    #[serde(other)]
    Unknown,
}

/// Where an unmanaged runner stands in the queue for its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmanagedState {
    /// It holds no slot and asks for none.
    Idle,
    /// It asked for the slot and waits.
    Waiting,
    /// It holds the slot.
    Held,
    /// No hook of it has been seen yet, or a state this version does not know.
    #[serde(other)]
    Unknown,
}

/// Whether an unmanaged runner may be frozen, as its registration says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeMode {
    /// It may.
    On,
    /// Its owner switched it off.
    Off,
    /// It runs in a container, where nothing outside can freeze it.
    Container,
    /// A mode this version does not know.
    #[serde(other)]
    Unknown,
}

/// How an unmanaged runner is kept from taking new work while another one holds the slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeState {
    /// It is not: its owner switched it off.
    Off,
    /// It is not: it runs in a container.
    Container,
    /// It is not: its registration names no directory to recognize it by.
    NoDirectory,
    /// It is not: no client that freezes runners is connected.
    NoHelper,
    /// It is not: the connected clients do not find the runner among the processes of their user.
    NotFound,
    /// It will be frozen when it must not take new work.
    Ready,
    /// It is frozen now.
    Frozen,
    /// It was frozen when the client that froze it went away, and nobody has said since that it
    /// runs again.
    LeftFrozen,
    /// A state this version does not know.
    #[serde(other)]
    Unknown,
}

/// What the broker knows about an unmanaged runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmanagedInfo {
    /// Kind of the runner.
    pub kind: UnmanagedKind,
    /// Directory of the runner on its machine, when it was given.
    pub dir: Option<String>,
    /// Seconds after which a held slot is taken back when no release arrives.
    pub ttl_s: u64,
    /// Where it stands now.
    pub state: UnmanagedState,
    /// Since when it holds the slot.
    pub held_since: Option<Timestamp>,
    /// When a hook of the runner was last seen.
    pub hooks_seen_at: Option<Timestamp>,
    /// Name of the last hook seen.
    pub last_hook: Option<String>,
    /// Client label its slots are planned with, when the registration sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// How it is kept from taking new work; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze: Option<FreezeState>,
}

/// Seconds of silence after which an offline runner counts as long offline and is left out of
/// lists unless they are asked for it: seven days.
pub const LONG_OFFLINE_S: u64 = 7 * 24 * 3600;

/// The verdict of one runner for the requirements of an order: whether the scheduler would give
/// the order to it, and why not, computed from the runner as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerFit {
    /// The runner.
    pub runner: String,
    /// Whether the runner suits the order; an offline runner that suits it fits.
    pub fits: bool,
    /// Why it does not suit, one reason each; empty when it fits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// How recently the runner was heard.
    pub state: RunnerLiveness,
    /// The verdict is for the slot of an unmanaged registration, which never takes an order;
    /// false also from a broker that does not say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmanaged: bool,
    /// Speed of the runner in thousandths, for an order with formulas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_milli: Option<u32>,
    /// The job timeout the runner would get, for an order with formulas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    /// The CPU count the runner would get, for an order with formulas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u32>,
}

/// A runner on the runners page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerInfo {
    /// Name.
    pub name: String,
    /// Connected and not silent for the offline limit (a stale runner is still true here).
    pub online: bool,
    /// What it offers, with cache figures.
    pub caps: WireCapabilities,
    /// Last activity.
    pub last_seen: Option<Timestamp>,
    /// Free memory in the pool budget.
    pub free_mem_mb: u64,
    /// Free CPU in the pool budget.
    pub free_cpu: u32,
    /// Tags held now.
    pub held_tags: Vec<HeldTag>,
    /// Live services.
    pub services: Vec<ServiceReport>,
    /// Characteristics that failed the check.
    pub unmet: Vec<String>,
    /// How recently the runner was heard; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<RunnerLiveness>,
    /// Seconds since the runner was last heard; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_for_s: Option<u64>,
    /// Whether the runner is local or joined by key; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RunnerKind>,
    /// Name of the pool whose budget the runner shares; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Whether an order needing no tags and the least memory and CPU could start on this runner
    /// now: the runner takes work, is not busy and the pool has memory and CPU left. Absent from
    /// an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_start_now: Option<bool>,
    /// Whether a job of the pool runs on this runner now; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
    /// Zone of the runner relative to the client that asked; absent from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<lr_core::Zone>,
    /// Details of an unmanaged runner; absent for the other kinds and from an older broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmanaged: Option<UnmanagedInfo>,
    /// The broker restarted a moment ago and this runner, which has a job, has not connected to
    /// it yet; absent from an older broker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reconnecting: bool,
    /// Speed of one core of the runner in thousandths of the speed of the machine of the hub
    /// that relays the answer, or the value set by hand there; absent for a runner without a
    /// measurement and in an answer that did not pass a hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_milli: Option<u32>,
    /// `speed_milli` was set by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub speed_manual: bool,
    /// The runner connects from another machine than that of its broker; absent for a runner
    /// of that machine and from an older broker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_machine: bool,
}

/// A pool: the budget its runners share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolInfo {
    /// Name of the pool.
    pub name: String,
    /// Memory of the pool in MB.
    pub mem_total_mb: u64,
    /// Memory not claimed by running jobs, MB.
    pub mem_free_mb: u64,
    /// CPU of the pool.
    pub cpu_total: u32,
    /// CPU not claimed by running jobs.
    pub cpu_free: u32,
    /// Tags held by running jobs; the job is empty for a reader who may not see it.
    pub held_tags: Vec<HeldTag>,
    /// Runners that draw on the pool.
    pub runners: Vec<String>,
    /// Reservations of load that does not run through the broker (a third-party runner on the
    /// machine), which the pool budget already excludes. Absent from older brokers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reserves: Vec<ReserveView>,
}

/// A reservation of the pool for load outside the broker, such as a job of the GitHub Actions
/// runner of the machine: it holds memory, cores and tags like a running job until it is
/// released or its time runs out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReserveView {
    /// Who holds it, as the holder named itself.
    pub name: String,
    /// Memory held, MB.
    pub mem_mb: u64,
    /// Cores held.
    pub cpu: u32,
    /// Tags it holds shared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Tags it holds exclusively.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive: Vec<String>,
    /// When it was taken, on the broker clock.
    pub taken_at: Timestamp,
    /// When it lapses if it is not released before, on the broker clock.
    pub expires_at: Timestamp,
}

/// The job id under which a broker shows its speed measurement in `status`, and by which it is
/// cancelled.
pub const MEASUREMENT_JOB: &str = "speed-measurement";

/// A runner that gets no measurement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRunner {
    /// Runner name as the broker lists it.
    pub name: String,
    /// It is connected and too old to measure; else it is offline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub older: bool,
}

/// The speed measurement of a broker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasurementState {
    /// A measurement waits or runs.
    #[serde(default)]
    pub pending: bool,
    /// The runners that are not measured yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// The machine of the broker is not measured yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unit_waiting: bool,
    /// The request cancelled a measurement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    /// The runners the request left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedRunner>,
}

/// Answers to read requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReadReply {
    /// Answer to `measurement`.
    Measurement(MeasurementState),
    /// Answer to `secret_access`.
    SecretAccess {
        /// The label of the asking client, which the policy compares with.
        label: String,
        /// The names asked about that the label may use; every other one is refused.
        allowed: BTreeSet<String>,
    },
    /// Answer to `status`; boxed so that the answers that carry an error stay small.
    Status(Box<StatusView>),
    /// Answer to `history`.
    History {
        /// Runs, newest first.
        jobs: Vec<JobSummary>,
        /// Token for the next page, `None` at the end.
        next: Option<String>,
        /// How many runs the filter matches in all, for the reader who pages (an older broker
        /// counts the newest 10 000 at most); absent from a still older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        /// How many of the `total` runs are records of orders the broker gave back (`moved`);
        /// absent from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved: Option<u64>,
        /// Whether `search` and `jobs` of the filter were applied; absent (`false`) without them
        /// and from an older broker, whose answer is not narrowed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        selected: bool,
    },
    /// Answer to `history_show`.
    Job(Box<JobDetail>),
    /// Answer to `history_details`.
    Details {
        /// Runs, newest first.
        jobs: Vec<JobDetail>,
        /// Token for the next page, `None` at the end.
        next: Option<String>,
        /// As in [`ReadReply::History`]; absent from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        /// As in [`ReadReply::History`]; absent from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved: Option<u64>,
        /// As in [`ReadReply::History`]; absent (`false`) from an older broker.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        selected: bool,
    },
    /// Answer to `explain`.
    Explain {
        /// The job.
        job: JobId,
        /// The explanation, naming the rule that fired.
        text: String,
        /// Who the order waits for and the upper bound of the wait, for an order that waits
        /// for capacity; absent otherwise and from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<Box<WaitDetail>>,
        /// The verdict of every runner known to the broker, except those offline for
        /// [`LONG_OFFLINE_S`] or longer; absent for a reader who may not see the fields of the
        /// order, for a finished job whose stored order is unreadable, and from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fits: Option<Vec<RunnerFit>>,
        /// The parts of the wait of a queued order; absent otherwise, for a reader who may not
        /// see the fields of the order, and from an older broker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<Box<WaitParts>>,
    },
    /// Answer to `stats`.
    Stats(StatsView),
    /// Answer to `load`; boxed so that the answers that carry an error stay small.
    Load(Box<LoadView>),
    /// Answer to `fits`: the verdict of every runner known to the broker, except those offline
    /// for [`LONG_OFFLINE_S`] or longer.
    Fits {
        /// The verdicts, by runner name.
        fits: Vec<RunnerFit>,
    },
    /// Answer to `runners`.
    Runners {
        /// The runners.
        runners: Vec<RunnerInfo>,
        /// The pools the runners draw on; absent from an older broker.
        #[serde(default)]
        pools: Vec<PoolInfo>,
    },
    /// A subscription is open.
    Subscribed {
        /// Subscription id.
        sub: u64,
    },
    /// A subscription (or a followed log, after `unfollow`) is closed.
    Unsubscribed {
        /// Subscription id, or the `req` of the followed log.
        sub: u64,
    },
    /// The job or log does not exist (or is not visible).
    NotFound {
        /// What was asked for.
        what: String,
    },
    /// The visibility policy or key rule refuses.
    Denied {
        /// Why.
        reason: String,
    },
    /// The broker could not answer.
    Failed {
        /// Why.
        message: String,
    },
    /// An answer of a newer minor version.
    #[serde(other)]
    Unknown,
}

/// A change delivered to subscribers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueEvent {
    /// An order entered the queue.
    JobQueued {
        /// The run.
        job: Box<JobSummary>,
    },
    /// A job started.
    JobStarted {
        /// The job.
        job: JobId,
        /// Its runner.
        runner: String,
    },
    /// A step changed.
    StepChanged {
        /// The job.
        job: JobId,
        /// The step.
        step: StepView,
    },
    /// A job reached its final state.
    JobFinished {
        /// The job.
        job: JobId,
        /// Final state.
        state: JobState,
        /// Reason code.
        reason: Option<ReasonCode>,
    },
    /// A runner came online.
    RunnerOnline {
        /// Runner name.
        name: String,
    },
    /// A runner went offline.
    RunnerOffline {
        /// Runner name.
        name: String,
    },
    /// A runner reported new capabilities.
    RunnerChanged {
        /// Runner name.
        name: String,
    },
    /// A service changed.
    ServiceChanged {
        /// Runner name.
        runner: String,
        /// The service.
        service: ServiceReport,
    },
    /// An event of a newer minor version.
    #[serde(other)]
    Unknown,
}

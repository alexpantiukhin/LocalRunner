use lr_core::{JobId, JobState, RanWith, StepState, Timestamp};
use std::collections::{BTreeMap, BTreeSet};

/// Mark appended once to a job log cut at its size limit (spec 8: 256 MB per job by default).
pub const LOG_TRUNCATED_MARK: &[u8] = b"\n[localrunner: log truncated at its size limit]\n";

/// Key of a run on the broker and its idempotency key: client key plus `JobId` (spec 2). The
/// client key of a network client is its machine name; of a local client the pair of local
/// record and OS user.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobKey {
    /// Client key.
    pub client: String,
    /// Job id issued by the hub.
    pub job: JobId,
}

impl JobKey {
    /// Builds a key.
    pub fn new(client: &str, job: &str) -> JobKey {
        JobKey {
            client: client.to_string(),
            job: JobId(job.to_string()),
        }
    }
}

/// Which side sent a message of a run to the broker; each is its own seq direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Inbound {
    /// The client hub (orders, cancels).
    Hub,
    /// The runner of the run (started, output, results).
    Runner,
}

/// Where the job came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// Terminal or agent session.
    Session,
    /// GitHub Actions job.
    Github,
}

/// Row of `job`: one run with everything known about it (spec 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    /// Client key and job id.
    pub key: JobKey,
    /// Project name.
    pub project: String,
    /// Source kind.
    pub source: SourceKind,
    /// Label `--as`.
    pub label: String,
    /// Note of the submitter.
    pub note: Option<String>,
    /// Working directory on the client.
    pub cwd: String,
    /// Profile name.
    pub profile: String,
    /// Platform; `None` for a same-machine job.
    pub platform: Option<String>,
    /// Runner the job was granted to.
    pub runner: Option<String>,
    /// MachineId of the client, from its key record.
    pub client_machine: String,
    /// Client label, from its key record.
    pub client_label: String,
    /// OS user of the submitter.
    pub os_user: String,
    /// Names (never values) of the secrets requested.
    pub secrets: Vec<String>,
    /// When the hub enqueued it.
    pub queued_at: Timestamp,
    /// `Started` on the broker clock.
    pub started_at: Option<Timestamp>,
    /// When it reached its final state.
    pub finished_at: Option<Timestamp>,
    /// Current state.
    pub state: JobState,
    /// Exit code of the run.
    pub exit_code: Option<i32>,
    /// Who cancelled it.
    pub cancelled_by: Option<String>,
    /// Why it was cancelled or ended (reason code and text).
    pub cancel_reason: Option<String>,
    /// Peak memory of the run's process tree in MB, as the runner reported it at the end.
    pub peak_mem_mb: Option<u64>,
    /// Peak size of the run's working and temporary directories in MB.
    pub peak_disk_mb: Option<u64>,
    /// How long the run was at its CPU quota, as the runner reported it at the end; `None` when
    /// it was not noticeable.
    pub cpu_held: Option<lr_core::CpuHeld>,
    /// Zone of the runner it was granted to, relative to the client; `None` for a run granted
    /// before the broker kept it and while it waits.
    pub zone: Option<String>,
    /// Priority the order had when it was granted.
    pub priority: Option<i64>,
    /// Name of the rule the priority came from; `None` when no rule set it.
    pub rule: Option<String>,
    /// Operating system the runner reported when the run was granted to it; `None` for a run
    /// granted before the broker kept it, while it waits, and when the runner reported none.
    pub runner_os: Option<String>,
    /// The values the run was granted with, for an order with formulas.
    pub ran_with: Option<RanWith>,
}

/// The code in `cancel_reason` of a run the broker gave back to its hub.
pub const MOVED_CODE: &str = "moved";

/// What the code in `cancel_reason` of a refused order starts with.
pub const REJECTED_PREFIX: &str = "rejected_";

/// What the job id of the hold of a slot carries: `<runner> (slot @<start in ms>)`.
pub const SLOT_MARK: &str = " (slot @";

impl JobRow {
    /// The code `cancel_reason` starts with (`code` or `code: text`).
    pub fn reason_code(&self) -> Option<&str> {
        self.cancel_reason.as_deref()?.split(": ").next()
    }

    /// Whether the broker gave the order back: it did not end here.
    pub fn is_moved(&self) -> bool {
        self.state.is_final() && self.reason_code() == Some(MOVED_CODE)
    }

    /// Whether the order was refused and never started.
    pub fn is_rejected(&self) -> bool {
        self.state == JobState::Cancelled
            && self
                .reason_code()
                .and_then(|code| code.strip_prefix(REJECTED_PREFIX))
                .is_some_and(|rest| !rest.is_empty())
    }

    /// When the run ended; the time it was queued when the end has no time.
    pub fn ended_at(&self) -> Timestamp {
        self.finished_at.unwrap_or(self.queued_at)
    }

    /// What [`crate::JobFilter::by_end`] orders by, the greatest first.
    pub fn end_order(&self) -> (Timestamp, &str, Timestamp, &str) {
        let (job, client) = (&self.key.job.0, &self.key.client);
        (self.ended_at(), job, self.queued_at, client)
    }
}

/// Where and why a run was granted, stored with the run by [`crate::BrokerStore::grant_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placement {
    /// Zone of the runner relative to the client.
    pub zone: Option<String>,
    /// Priority of the order.
    pub priority: Option<i64>,
    /// The rule the priority came from.
    pub rule: Option<String>,
    /// Operating system the runner reported.
    pub runner_os: Option<String>,
    /// The values computed for the speed of the runner, for an order with formulas.
    pub ran_with: Option<RanWith>,
}

/// Row of `step`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRow {
    /// Position from 0.
    pub ord: u32,
    /// Step name.
    pub name: String,
    /// Command line.
    pub command: String,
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

/// Row of `job_spec`: the resolved order the broker needs to queue the job again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpecRow {
    /// Resolved profile and order as JSON.
    pub resolved_json: String,
}

/// Row of `github_run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRunRow {
    /// `owner/repo`.
    pub repository: String,
    /// Workflow name.
    pub workflow: String,
    /// Job name.
    pub job_name: String,
    /// Run id.
    pub run_id: u64,
    /// Attempt.
    pub attempt: Option<u64>,
    /// Git ref.
    pub git_ref: String,
    /// Actor.
    pub actor: String,
    /// Link to the run.
    pub run_url: String,
}

/// Row of `job_log`: where the full log lies and how big it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobLogRow {
    /// Path of `logs/<job-id>.log`.
    pub path: String,
    /// Stored size in bytes.
    pub bytes: u64,
    /// Last append.
    pub updated_at: Timestamp,
}

/// Row of `order`: the queue before grant only; removed when the job is granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderRow {
    /// Client key and job id.
    pub key: JobKey,
    /// MachineId of the client.
    pub client_machine: String,
    /// The order as JSON.
    pub spec_json: String,
    /// Platform; `None` when the order names none.
    pub platform: Option<String>,
    /// Priority the order wishes.
    pub priority_hint: Option<i64>,
    /// When the hub enqueued it; kept on re-brokering.
    pub enqueued_at: Timestamp,
    /// Queue state as the engine names it; not interpreted by the store.
    pub state: String,
}

/// Everything stored when an order is accepted, in one atomic write; `Accepted` is sent only
/// after it (spec 3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intake {
    /// The run record, state `Queued`.
    pub job: JobRow,
    /// Its steps, state `Queued`.
    pub steps: Vec<StepRow>,
    /// Its resolved spec.
    pub spec: JobSpecRow,
    /// GitHub facts for a `github` job.
    pub github: Option<GithubRunRow>,
    /// The queue row; its key equals the job key.
    pub order: OrderRow,
}

/// A run with all its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    /// The run.
    pub job: JobRow,
    /// Its steps by `ord`.
    pub steps: Vec<StepRow>,
    /// Its resolved spec.
    pub spec: JobSpecRow,
    /// GitHub facts.
    pub github: Option<GithubRunRow>,
    /// Its log, if any was written and not pruned.
    pub log: Option<JobLogRow>,
}

/// Result of storing an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// Stored now.
    Accepted,
    /// The same client key and `JobId` were stored before; nothing changed.
    Duplicate,
}

/// Result of an update that may arrive late.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The row changed.
    Changed,
    /// The job already has its final state, or the step already ended; nothing changed.
    Ignored,
}

/// Whether a change from `from` to `to` ends a run that outlived a recorded cancel: it ends
/// passed, failed or by timeout without ever going `Cancelling`, so the canceller and reason
/// recorded by [`crate::BrokerStore::record_cancel`] are replaced by those of the change.
pub fn outlives_cancel(from: JobState, to: JobState) -> bool {
    from != JobState::Cancelling
        && matches!(to, JobState::Passed | JobState::Failed | JobState::Timeout)
}

/// A job state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    /// New state.
    pub state: JobState,
    /// When; becomes `started_at` for `Running` and `finished_at` for a final state.
    pub at: Timestamp,
    /// Exit code reported with a final state.
    pub exit_code: Option<i32>,
    /// Who cancelled, kept once set.
    pub cancelled_by: Option<String>,
    /// Reason, kept once set.
    pub cancel_reason: Option<String>,
    /// Peak memory in MB reported with a final state, kept when `None`.
    pub peak_mem_mb: Option<u64>,
    /// Peak disk use in MB reported with a final state, kept when `None`.
    pub peak_disk_mb: Option<u64>,
    /// How long the run was at its CPU quota, as the runner reported it at the end; `None` when
    /// it was not noticeable.
    pub cpu_held: Option<lr_core::CpuHeld>,
}

impl Transition {
    /// A change to `state` at `at` with nothing else.
    pub fn to(state: JobState, at: Timestamp) -> Transition {
        Transition {
            state,
            at,
            exit_code: None,
            cancelled_by: None,
            cancel_reason: None,
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
        }
    }
}

/// A step state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepUpdate {
    /// Step position.
    pub ord: u32,
    /// New state.
    pub state: StepState,
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Start, kept when `None`.
    pub started_at: Option<Timestamp>,
    /// End, kept when `None`.
    pub finished_at: Option<Timestamp>,
}

/// Result of appending to a job log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogAppend {
    /// Stored whole.
    Appended,
    /// The limit was reached now: the part that fits and [`LOG_TRUNCATED_MARK`] were stored.
    Truncated,
    /// The log was already cut; nothing stored.
    Dropped,
}

/// Kind of a registered participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MachineKind {
    /// A client hub.
    Hub,
    /// A runner.
    Runner,
}

/// Row of `machine`: a key record. Only public keys and labels; no tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRow {
    /// Unique name on the broker; also the client key of a hub.
    pub name: String,
    /// MachineId declared at join.
    pub machine_id: String,
    /// Kind.
    pub kind: MachineKind,
    /// Label set by the broker owner.
    pub label: String,
    /// Public key.
    pub public_key: String,
    /// When it joined.
    pub registered_at: Timestamp,
    /// Last heartbeat or connection.
    pub last_seen: Option<Timestamp>,
    /// When the key was revoked.
    pub revoked_at: Option<Timestamp>,
}

/// Row of `join_code`. Only the hash of the code is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinCodeRow {
    /// Hash of the code.
    pub code_hash: String,
    /// Who may join with it.
    pub kind: MachineKind,
    /// Client name fixed by `broker add --name`.
    pub name: Option<String>,
    /// Label given to the joining key.
    pub label: Option<String>,
    /// Joins left.
    pub uses_left: u32,
    /// Issue time.
    pub issued_at: Timestamp,
    /// The code is refused from this moment on.
    pub expires_at: Timestamp,
    /// When the last use was spent.
    pub redeemed_at: Option<Timestamp>,
    /// Machine of the latest join.
    pub machine_name: Option<String>,
}

/// Row of `reserve`: pool held for load that runs outside the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReserveRow {
    /// Who holds it; the key of the row.
    pub name: String,
    /// Memory held, MB.
    pub mem_mb: u64,
    /// Cores held.
    pub cpu: u32,
    /// Tags held shared.
    pub tags: Vec<String>,
    /// Tags held exclusively.
    pub exclusive: Vec<String>,
    /// When it was taken.
    pub taken_at: Timestamp,
    /// When it lapses unless released.
    pub expires_at: Timestamp,
    /// Whether it is the slot granted to an unmanaged runner of the same name; `false` for any
    /// other reservation.
    pub slot: bool,
}

/// Row of `unmanaged`: a runner started outside the broker that registered for lifecycle hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmanagedRow {
    /// Name of the runner; the key of the row.
    pub name: String,
    /// Kind of the runner.
    pub kind: String,
    /// Working directory it runs in, when known.
    pub dir: Option<String>,
    /// Seconds a registration lives without a hook.
    pub ttl_s: u64,
    /// When it registered.
    pub registered_at: Timestamp,
    /// When the last hook arrived.
    pub last_hook_at: Option<Timestamp>,
    /// Event of the last hook.
    pub last_hook: Option<String>,
    /// Client label its slots are planned with; `None` keeps the label of the hook's client.
    pub label: Option<String>,
    /// Whether it may be frozen while it must not take new work: `on`, `off` or `container`.
    pub freeze: String,
}

/// A join with a code, recorded atomically with spending one use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    /// Hash of the presented code.
    pub code_hash: String,
    /// When.
    pub at: Timestamp,
    /// The key record to create.
    pub machine: MachineRow,
}

/// What a revocation removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revoked {
    /// Runners of the machine now `Removed`.
    pub runners: Vec<String>,
    /// Entries of the machine's result outbox deleted.
    pub outbox_removed: usize,
}

/// State of a runner (spec 15.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunnerState {
    /// Joined, not connected.
    Registered,
    /// Heartbeats arrive.
    Online,
    /// Three heartbeats missed.
    Offline,
    /// Finishes its job, takes no new ones.
    Draining,
    /// Its key was revoked.
    Removed,
}

/// Row of `runner`: a registered runner and what it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerRow {
    /// Unique name on the broker.
    pub name: String,
    /// Machine (key record) it belongs to.
    pub machine_name: String,
    /// Programs found and checked.
    pub programs: BTreeSet<String>,
    /// Versions of the programs that declare one, in the order of the runner.
    pub program_versions: BTreeMap<String, Vec<String>>,
    /// Platform labels.
    pub platforms: BTreeSet<String>,
    /// Tags.
    pub tags: BTreeSet<String>,
    /// `max_job_timeout_s`.
    pub max_timeout_s: Option<u64>,
    /// Cache size limit.
    pub cache_max_mb: u64,
    /// Cache used.
    pub cache_used_mb: u64,
    /// Free disk.
    pub free_disk_mb: u64,
    /// Declared services and whether each is available.
    pub services: BTreeMap<String, bool>,
    /// `[accept] min_mem_mb`.
    pub accept_min_mem_mb: Option<u64>,
    /// `[accept] min_free_disk_mb`.
    pub accept_min_free_disk_mb: Option<u64>,
    /// How the runner enforces declared resources (`os` or `watcher`); `None` when unknown.
    pub enforcement: Option<String>,
    /// The `localrunner` version the runner registered with; `None` when unknown.
    pub version: Option<String>,
    /// Where the runner runs (`host`, `container` or `unknown`), as it reported; `None` when
    /// it did not report.
    pub environment: Option<String>,
    /// The operating system the runner reported; `None` when it did not report.
    pub os: Option<String>,
    /// Last heartbeat.
    pub last_seen: Option<Timestamp>,
    /// State.
    pub state: RunnerState,
    /// Speed of one core as the runner measured it; `None` when it did not report one.
    pub core_score: Option<u64>,
    /// Version of the benchmark that gave `core_score`.
    pub bench: Option<u16>,
}

/// History retention (spec 8): by age and total log size, whichever comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneLimits {
    /// Current time.
    pub now: Timestamp,
    /// Logs of jobs finished longer ago than this are removed (default 30 days).
    pub log_max_age_ms: u64,
    /// While all logs together are bigger, logs of the oldest finished jobs are removed
    /// (default 2 GB).
    pub log_max_bytes: u64,
    /// Rows of jobs finished longer ago than this are removed (default 365 days).
    pub row_max_age_ms: u64,
}

/// What a prune removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Jobs whose log was removed, by any rule.
    pub logs_removed: usize,
    /// Jobs removed with all their rows.
    pub rows_removed: usize,
    /// Log bytes freed.
    pub bytes_freed: u64,
    /// Log files without a row (left by an interrupted write or removal) that were swept.
    pub orphans_removed: usize,
    /// Files that should have been removed but could not be; they are retried by the next
    /// prune as orphans.
    pub files_failed: usize,
}

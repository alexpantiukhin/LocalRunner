use crate::api::{JobSummary, ReadReply, ReadRequest};
use crate::common::ProtocolError;
use crate::dashboard::DashboardEvent;
use crate::frame::message;
use crate::reason::ReasonCode;
use crate::runner::DrainReason;
use crate::version::Version;
use lr_core::{Identity, JobId, JobState, Timestamp, Zone};
use serde::{Deserialize, Serialize};

/// Which local channel a connection is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcChannel {
    /// CLI to hub.
    Cli,
    /// Administrative commands to a broker.
    Admin,
    /// Control channel of a running dashboard: a fresh link, or a stop.
    Dashboard,
    /// Control channel of a runner.
    RunnerControl,
}

/// What a command asks of the dashboard that runs for this user, on its local channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DashboardRequest {
    /// A link with a new one-time token.
    Link,
    /// Stop the dashboard.
    Stop,
}

/// The answer of a running dashboard to [`DashboardRequest`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DashboardReply {
    /// The link to open; it carries the one-time token, so it goes to the terminal only.
    Link {
        /// `http://127.0.0.1:<port>/?token=...`.
        url: String,
    },
    /// The dashboard is stopping.
    Stopping,
    /// The request could not be served.
    Failed {
        /// Why.
        message: String,
    },
}

impl std::fmt::Debug for DashboardReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DashboardReply::Link { .. } => f.write_str("Link { url: <hidden> }"),
            DashboardReply::Stopping => f.write_str("Stopping"),
            DashboardReply::Failed { message } => write!(f, "Failed {{ message: {message:?} }}"),
        }
    }
}

/// First message on a local IPC connection: the protocol version and the channel it is for, so
/// a client cannot talk to the wrong endpoint by accident.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcOpen {
    /// Open a channel.
    Hello {
        /// Protocol version of the client.
        version: Version,
        /// The channel wanted.
        channel: IpcChannel,
    },
}

/// Answer to [`IpcOpen`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcOpenReply {
    /// The channel is open at this version.
    Ready {
        /// The version agreed on.
        version: Version,
    },
    /// Wrong version or channel.
    Refused(ProtocolError),
}

/// The command that asks a role to stop, as the role writes it to its log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopSource {
    /// `down`, `restart`, `upgrade`, `uninstall` or `runner delete`.
    pub command: String,
    /// The OS user who runs it.
    pub user: String,
    /// Its process.
    pub pid: u32,
    /// The directory it was run in.
    pub dir: String,
}

/// The line a role writes when a command stops it; `source` is absent from older commands, of
/// which `older` names the command when the request tells it.
pub fn stopped_by(source: Option<&StopSource>, older: Option<&str>) -> String {
    match (source, older) {
        (Some(s), _) => format!(
            "stopped by localrunner {} (user {}, pid {}, directory {})",
            s.command, s.user, s.pid, s.dir
        ),
        (None, Some(command)) => format!("stopped by localrunner {command} of an older version"),
        (None, None) => "stopped by a localrunner command of an older version".to_string(),
    }
}

/// The CLI places an order through its hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitRequest {
    /// Collected by the CLI; not overridable by flags.
    pub identity: Identity,
    /// Profile name; the default profile when absent.
    pub profile: Option<String>,
    /// The single platform of the job.
    pub platform: Option<String>,
    /// `--timeout`.
    pub timeout_s: Option<u64>,
    /// `--mem` in MB: replaces the profile memory for this run; absent from older senders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<u64>,
    /// `--cpu`: replaces the profile CPU for this run; absent from older senders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u32>,
    /// `--arg name=value`, in the order given; absent from older senders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<(String, String)>,
    /// `--zones` (or `--max-zone`): the zones a runner may be in relative to the sender; absent
    /// from older senders and when the order names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zones: Option<std::collections::BTreeSet<lr_core::Zone>>,
    /// `--detach`: the order outlives the sender.
    pub detach: bool,
    /// `--wait`: stream output and end with the exit code.
    pub wait: bool,
    /// Seconds the hub may hold the `Submitted` answer until the broker has taken the order
    /// or refused it, so a refusal is the answer to the submit; absent from older senders, and
    /// then the answer comes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_wait_s: Option<u32>,
    /// `--dry-run`: build the order, ask the brokers whether they would take it and answer
    /// [`CliReply::DryRun`]; nothing is queued and no job id is allocated. Absent from older
    /// senders.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    /// `--repo-only`: the profile as the repository has it, without the hub layer. Absent from
    /// older senders.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repo_only: bool,
}

/// What the hub found out about an order that was not placed (`submit --dry-run`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum DryRunVerdict {
    /// The order would be taken by this broker.
    Accepted {
        /// The broker the hub would choose.
        broker: String,
    },
    /// No broker answered now: the order would wait in the hub outbox.
    Waits {
        /// Why.
        reason: String,
    },
    /// The order would be refused.
    Refused {
        /// The `rejected_*` code.
        code: ReasonCode,
        /// The text the submitter would get.
        detail: String,
    },
}

/// One runner a dry run looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunRunner {
    /// The broker that lists it.
    pub broker: String,
    /// Its name; absent for a line about the broker itself (it did not answer, or it would
    /// refuse the order).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Whether the order fits it.
    pub fits: bool,
    /// Why it does not fit, or what else is known.
    pub note: String,
    /// The steps a fitting runner would run: `common`, `zone <zone>` or `variant <name>`;
    /// absent for one that does not fit and from an older hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// What a cancel names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelTarget {
    /// One job.
    Job(JobId),
    /// All active jobs of the actor (`cancel --mine`).
    Mine,
}

/// The CLI cancels through its hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelRequest {
    /// Who cancels.
    pub actor: Identity,
    /// Which jobs.
    pub target: CancelTarget,
    /// `--force`.
    pub force: bool,
    /// `--reason`, written to the log.
    pub reason: Option<String>,
}

/// A read request relayed by the hub to one broker or to all it knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliRead {
    /// Broker name; all brokers when absent.
    pub broker: Option<String>,
    /// What is asked.
    pub request: ReadRequest,
}

/// A broker in the hub's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerStatus {
    /// Name in the hub's list.
    pub name: String,
    /// Last known zone.
    pub zone: Option<Zone>,
    /// Whether the broker is reachable.
    pub available: bool,
    /// Messages waiting in the outbox for it.
    pub outbox: u64,
    /// When `available` last changed; the hub start while it never connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    /// The release of the broker, as it told the hub when it connected; absent for one that
    /// never connected or is older.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// An active order of a hub (answer to [`CliRequest::Orders`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubOrder {
    /// Broker it went to; `None` while no broker is chosen.
    pub broker: Option<String>,
    /// No broker has accepted it yet: it waits in the outbox.
    pub outbox: bool,
    /// The job.
    pub summary: JobSummary,
    /// Log copy in the submitter's directory.
    pub log: Option<String>,
}

impl CliReply {
    /// [`CliReply::Orders`] with the oldest of `orders` that fit one frame of
    /// [`lr_core::MAX_FRAME_BYTES`] with room to spare; `truncated` when some were left out.
    pub fn orders_within_frame(orders: Vec<HubOrder>) -> CliReply {
        let budget = lr_core::MAX_FRAME_BYTES / 2;
        let mut used = 0;
        let total = orders.len();
        let kept: Vec<HubOrder> = orders
            .into_iter()
            .take_while(|o| {
                used += serde_json::to_vec(o).map_or(usize::MAX / 2, |b| b.len() + 1);
                used <= budget
            })
            .collect();
        CliReply::Orders {
            truncated: kept.len() < total,
            orders: kept,
        }
    }
}

/// Messages from the CLI to its hub over local IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CliRequest {
    /// Place an order.
    Submit(SubmitRequest),
    /// `submit` got its JobId and ends; the hub remembers the sender process. Not the same as
    /// the network `bye` of a runner or hub.
    Done {
        /// The job.
        job: JobId,
    },
    /// Watch a job on this connection.
    Wait {
        /// The job.
        job: JobId,
    },
    /// Cancel.
    Cancel(CancelRequest),
    /// Read state, history, log and the rest.
    Read(CliRead),
    /// A `profile` command ran for this project: the hub remembers it; answered with
    /// [`CliReply::Seen`].
    SeeProject {
        /// The key of the project.
        project: String,
        /// The folder its profiles are read from.
        root: String,
    },
    /// The projects this hub remembers; answered with [`CliReply::Projects`].
    Projects,
    /// Forgets a project with every folder it was seen in; answered with
    /// [`CliReply::Forgotten`]. A hub of 0.41.0 and older skips it without an answer.
    ForgetProject {
        /// The key of the project.
        project: String,
    },
    /// List the known brokers.
    Brokers,
    /// `jobs --mine`: the caller's jobs this hub knows (same OS user and label `--as`).
    Jobs {
        /// Label `--as` of the caller.
        label: String,
        /// `--active`: only queued and running jobs.
        active: bool,
    },
    /// The active orders of this hub (dashboard): those waiting in its outbox and those a broker
    /// accepted, each with its log copy.
    Orders,
    /// `down`: stop the hub. Only its owner reaches the CLI channel; answered with
    /// [`CliReply::Stopping`] before the hub ends.
    Shutdown {
        /// Who asks; absent from older commands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<StopSource>,
    },
    /// `logging reload`: reread the hub's `logging.toml`; answered with
    /// [`CliReply::Reloaded`] or an error naming why the file was refused.
    LoggingReload,
    /// `reload`: reread `hub-policy.toml`; answered with [`CliReply::Reloaded`], or an error
    /// naming why the file was refused (the old policy keeps working).
    PolicyReload,
    /// The dashboard's live stream: the hub answers [`CliReply::Watching`], then relays every
    /// event of its brokers' subscriptions as [`CliReply::Event`] until the connection closes.
    /// Each broker has already masked the events by its visibility policy for this hub's key.
    /// Repeated on the same connection it is answered [`CliReply::Watching`] again and opens
    /// no second stream.
    Events,
}

/// Messages from a hub to its CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CliReply {
    /// The project was remembered.
    Seen,
    /// The project was forgotten, or was not known.
    Forgotten,
    /// The remembered projects, the newest first.
    Projects {
        /// The projects.
        projects: Vec<lr_core::SeenProject>,
    },
    /// The JobId of a placed order.
    Submitted {
        /// The job.
        job: JobId,
        /// Warnings for the submitter (uncommitted changes of a commit order); absent from
        /// older hubs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    /// The answer to a `--dry-run` submit: the order as it would be placed, the brokers'
    /// verdict and the runners looked at.
    DryRun {
        /// The order as built from the profile and the arguments.
        spec: Box<crate::job::OrderSpec>,
        /// Whether it would be taken.
        verdict: DryRunVerdict,
        /// The runners of the allowed brokers and whether the order fits them.
        runners: Vec<DryRunRunner>,
        /// The warnings a real submit would print.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
    },
    /// The order was refused.
    Rejected {
        /// A `rejected_*` code.
        code: ReasonCode,
        /// Text with the cause and a hint.
        detail: String,
    },
    /// Output of a watched job.
    Output {
        /// The job.
        job: JobId,
        /// Text.
        text: String,
    },
    /// A watched job ended.
    Exit {
        /// The job.
        job: JobId,
        /// Final state.
        state: JobState,
        /// Exit code.
        exit_code: Option<i32>,
        /// Reason code.
        reason: Option<ReasonCode>,
        /// How long the job was at its CPU quota, when that was noticeable; absent from older
        /// hubs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cpu_held: Option<lr_core::CpuHeld>,
    },
    /// Jobs a cancel touched.
    Cancelled {
        /// The jobs.
        jobs: Vec<JobId>,
    },
    /// Answer to a read request.
    Read {
        /// Broker that answered.
        broker: String,
        /// The answer.
        reply: ReadReply,
    },
    /// The known brokers.
    Brokers {
        /// The list.
        brokers: Vec<BrokerStatus>,
    },
    /// Answer to `jobs --mine`.
    Jobs {
        /// The jobs, oldest first.
        jobs: Vec<JobSummary>,
    },
    /// Answer to [`CliRequest::Orders`].
    Orders {
        /// The orders, oldest first.
        orders: Vec<HubOrder>,
        /// Newer orders were left out so the answer fits one frame.
        #[serde(default)]
        truncated: bool,
    },
    /// A piece of the log a `log` read asked for, relayed from the broker in order; `end`
    /// closes the stream. A refusal comes as [`CliReply::Read`] instead.
    LogChunk {
        /// Broker that sent it.
        broker: String,
        /// Text.
        text: String,
        /// No more text follows.
        end: bool,
    },
    /// The hub stops (answer to [`CliRequest::Shutdown`]).
    Stopping,
    /// The new `logging.toml` applies (answer to [`CliRequest::LoggingReload`]).
    Reloaded,
    /// The event stream is open (answer to [`CliRequest::Events`]).
    Watching,
    /// An event of a broker as that broker masked it for this hub's key. An event
    /// [`crate::QueueEvent::Unknown`] says events may be missing, so the reader rereads the
    /// state: from a broker when its connection came or went, from broker `hub` when this
    /// connection fell behind.
    Event(DashboardEvent),
    /// A refusal.
    Error(ProtocolError),
}

/// Administrative commands of a broker; accepted only on local IPC from an OS user with rights
/// on the broker's state directory (spec 3.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminRequest {
    /// Check and apply `policy.toml`.
    PolicyReload,
    /// Check `policy.toml` without applying.
    PolicyCheck,
    /// Reread `logging.toml`.
    LoggingReload,
    /// Issue a join code.
    BrokerAdd {
        /// Client name.
        name: Option<String>,
        /// Client label.
        label: Option<String>,
        /// Number of joins the code serves.
        runners: Option<u32>,
        /// Address to print when several are listened on.
        address: Option<String>,
    },
    /// Remove a runner and revoke its key.
    RunnerRemove {
        /// Runner name.
        name: String,
    },
    /// Remove a client and revoke its key.
    ClientRemove {
        /// Client name.
        name: String,
    },
    /// List runners.
    RunnerList,
    /// List clients.
    ClientList,
    /// `down`: stop a broker started by hand; a broker under the OS service manager stays and
    /// says so in a warning.
    Shutdown {
        /// Who asks; absent from older commands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<StopSource>,
    },
}

/// Answers to administrative commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminReply {
    /// Done, with warnings that do not stop it.
    Ok {
        /// Warnings, such as shadowed rules.
        warnings: Vec<String>,
    },
    /// The answer to `PolicyCheck`: the file the broker uses, and what is wrong with it.
    Policy {
        /// The `policy.toml` the broker loads and `policy reload` rereads.
        path: String,
        /// Warnings, such as shadowed rules.
        warnings: Vec<String>,
        /// One line per rule, as `policy check` prints them; absent from older brokers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<String>,
    },
    /// A join code.
    JoinCode {
        /// Address to join.
        address: String,
        /// The one-time code.
        code: String,
        /// Certificate fingerprint of the broker.
        fingerprint: String,
        /// When the code expires.
        expires_at: Timestamp,
    },
    /// Names of runners or clients.
    Names {
        /// The names.
        names: Vec<String>,
        /// The label of each name, in the same order; empty from a broker that does not send it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        /// The secret names the label of each name may request, in the same order, names only;
        /// empty when the policy cannot be read or the list is of runners.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secrets: Vec<Vec<String>>,
    },
    /// Refused or failed.
    Failed {
        /// Why.
        message: String,
    },
}

/// How `down` stops a runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownMode {
    /// Finish the current job, stop services, say `bye` (the default).
    Drain,
    /// Cancel the job with `runner_stopped`, then `bye`.
    Cancel,
}

/// Commands on a runner's local control channel (spec 3.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerControl {
    /// Stop the runner.
    Down {
        /// How.
        mode: DownMode,
        /// Why a drain is asked; absent means a plain `down`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<DrainReason>,
        /// Who asks; absent from older commands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<StopSource>,
    },
    /// Reread the runner's `logging.toml`.
    LoggingReload,
    /// `reload`: reread `runner.toml` and apply what can change while the runner runs.
    Reload,
    /// `runner outbox drop`: close the pending outbox entries of a job that is no longer run;
    /// answered with [`ControlReply::Dropped`], or refused while the job runs.
    DropOutbox {
        /// The job whose entries are closed.
        job: String,
    },
    /// `runner cache clean`: remove the named caches unused for longer than `older_than_days`
    /// (all of them when absent) that no job uses; with `dry_run` only count them. Answered
    /// with [`ControlReply::Cleaned`].
    CleanCache {
        /// Age in days.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        older_than_days: Option<u64>,
        /// Count, do not remove.
        #[serde(default)]
        dry_run: bool,
    },
    /// Ask for the names of the environment variables of the runner process that have a value
    /// (never the values); answered with [`ControlReply::Variables`].
    Environment,
    /// Ask whether the runner is connected to its broker.
    Status,
}

/// Answer of a runner's control channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlReply {
    /// Done.
    Ok,
    /// Failed.
    Failed {
        /// Why.
        message: String,
    },
    /// `runner.toml` applies; what cannot change without a restart is named and keeps its old
    /// value.
    Reloaded {
        /// Names of the settings that differ and need a restart.
        restart_required: Vec<String>,
    },
    /// The outbox entries of a job were closed (answer to [`RunnerControl::DropOutbox`]).
    Dropped {
        /// How many pending entries were closed.
        closed: u64,
    },
    /// The caches removed, or with `dry_run` found, by [`RunnerControl::CleanCache`].
    Cleaned {
        /// How many cache entries.
        entries: u64,
        /// Their size in bytes.
        bytes: u64,
    },
    /// The names of the non-empty environment variables of the runner process (answer to
    /// [`RunnerControl::Environment`]).
    Variables {
        /// Names, sorted.
        names: Vec<String>,
    },
    /// The state of the link to the broker.
    Link {
        /// Whether the runner has a welcomed session.
        connected: bool,
        /// Start of the current break; `None` while connected.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<Timestamp>,
        /// Lowercase SHA-256 of the `runner.toml` text the runner applied; absent from older
        /// runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_hash: Option<String>,
        /// The job the runner runs now, read by `upgrade` on a node without a hub; absent when
        /// it runs none and from older runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running_job: Option<String>,
        /// The profile of `running_job`; absent when the broker did not name it and from older
        /// runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running_profile: Option<String>,
        /// The client label of `running_job`; absent when the broker did not name it and from
        /// older runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running_client_label: Option<String>,
        /// When the runner took `running_job`, on its clock; absent from older runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        running_since: Option<Timestamp>,
        /// The `localrunner` version of the runner, read by `upgrade` on a node without a
        /// hub; absent from older runners.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// What the runner knows of its `[secret.*]` sources (names, kinds and whether each
        /// gives a value, never the value), read by `upgrade` on a node without a hub; absent
        /// from older runners.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        secrets: std::collections::BTreeMap<String, crate::WireSecret>,
    },
}

message!(
    CliRequest,
    local: true,
    [
        "submit",
        "done",
        "wait",
        "cancel",
        "read",
        "see_project",
        "forget_project",
        "projects",
        "brokers",
        "jobs",
        "orders",
        "shutdown",
        "logging_reload",
        "policy_reload",
        "events"
    ]
);
message!(
    CliReply,
    local: true,
    [
        "submitted",
        "dry_run",
        "rejected",
        "output",
        "exit",
        "cancelled",
        "read",
        "brokers",
        "jobs",
        "orders",
        "log_chunk",
        "stopping",
        "reloaded",
        "watching",
        "seen",
        "forgotten",
        "projects",
        "event",
        "error"
    ]
);
message!(
    AdminRequest,
    local: true,
    [
        "policy_reload",
        "policy_check",
        "logging_reload",
        "broker_add",
        "runner_remove",
        "client_remove",
        "runner_list",
        "client_list",
        "shutdown"
    ]
);
message!(
    AdminReply,
    local: true,
    ["ok", "policy", "join_code", "names", "failed"]
);
message!(RunnerControl, local: true, ["down", "logging_reload", "reload", "drop_outbox", "clean_cache", "environment", "status"]);
message!(DashboardRequest, local: true, ["link", "stop"]);
message!(DashboardReply, local: true, ["link", "stopping", "failed"]);
message!(IpcOpen, local: true, ["hello"]);
message!(IpcOpenReply, local: true, ["ready", "refused"]);
message!(ControlReply, local: true, ["ok", "failed", "reloaded", "dropped", "cleaned", "variables", "link"]);

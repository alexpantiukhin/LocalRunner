use crate::api::{FreezeMode, UnmanagedKind};
use crate::api::{QueueEvent, ReadReply, ReadRequest};
use crate::caps::WireCapabilities;
use crate::common::{Ack, Bye, Hello, Join, Joined, ProtocolError, Resume, Welcome};
use crate::frame::message;
use crate::job::{
    check_chunk, Accepted, CancelAck, CancelOutcome, Chunk, HubCancel, JobResult, NotWaiting,
    Order, OrderSpec, Rejected, Returned, StartedNotice, StepResult, Withdraw, CHUNK_TEXT_LIMIT,
};
use crate::seq::{final_result, seq_from_one, Direction, Sequenced};
use lr_core::{JobId, Leftover, Timestamp, Zone};
use serde::{Deserialize, Serialize};

/// The hub asks which runners a broker has (spec 3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesQuery {
    /// Correlation id echoed in the reply.
    pub req: u64,
    /// The order the hub is about to place: the broker then also says whether it would start
    /// now. Absent from senders of an earlier minor version and when the hub only asks for
    /// capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<Box<OrderSpec>>,
    /// The window in seconds over which the broker is to report its load; absent when the hub
    /// does not ask for it and from senders of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_window_s: Option<u64>,
    /// Further windows the load is wanted for, answered in `more_loads`. Absent when one window
    /// is enough and from senders of an earlier minor version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_windows_s: Vec<u64>,
}

/// The largest number of load windows of one [`CapabilitiesQuery`], `load_window_s` included:
/// each one makes the broker read its stored runs. A hub policy that needs more is refused, and a
/// broker leaves the windows above it unanswered.
pub const MAX_LOAD_WINDOWS: usize = 8;

/// One runner in a capabilities reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerCaps {
    /// Runner name.
    pub name: String,
    /// Whether it is online.
    pub online: bool,
    /// Zone of this runner relative to the asking hub (spec 3.7).
    pub zone: Zone,
    /// What it offers.
    pub caps: WireCapabilities,
}

/// The broker's runners, with the zone relative to the asking hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesReply {
    /// Correlation id of the query.
    pub req: u64,
    /// Zone of the broker relative to the hub.
    pub zone: Zone,
    /// The runners.
    pub runners: Vec<RunnerCaps>,
    /// Whether the order of the query would be assigned to a runner right now, by the real
    /// planning pass: queue, priority, quotas, reserves, memory, cores, tags and exclusivity
    /// count. Absent when the query carried no order or the broker is of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_now: Option<bool>,
    /// Set when the query carried an order and the broker would refuse it at intake (policy:
    /// secrets, services, command names, limits; a runner that fits does not help). The hub
    /// does not place the order here. Absent when the broker would take the order and from
    /// brokers of an earlier minor version, which refuse only when the order arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<IntakeRefusal>,
    /// The broker's load, when the query named a window. Absent from brokers of an earlier
    /// minor version and when the broker could not read its history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<BrokerLoad>,
    /// The loads over `more_windows_s`. Absent from brokers of an earlier minor version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_loads: Vec<WindowLoad>,
    /// What is left once the order of the query runs: on the runner that would start it now, or,
    /// when none would, on the runner the broker prefers for it, with an idle pool. Absent
    /// without an order, when no connected runner suits it and from brokers of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leftover: Option<Leftover>,
    /// Why the order of the query would not start now: what it would wait for. Absent when it
    /// would start, without an order and from brokers of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<String>,
}

/// The load of a broker over one of the further windows of a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLoad {
    /// The window, s.
    pub window_s: u64,
    /// The load.
    pub load: BrokerLoad,
}

/// What a broker is doing now and did over the window of the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerLoad {
    /// Running jobs and granted slots of the broker, of all clients. A job assigned to a runner
    /// counts from the assignment, before it starts.
    pub running: u32,
    /// The running jobs of the asking client.
    pub own_running: Vec<JobId>,
    /// Time the runs of the window held a runner, ms.
    pub busy_ms: u64,
    /// Runs of the window.
    pub runs: u64,
    /// The larger of memory and CPU fill over the window, hundredths of a percent; 0 when
    /// unknown.
    pub fill_bp: u32,
    /// How much of the window the history of the broker covers, s.
    pub covered_s: u64,
}

/// What a broker would answer to an order at intake, as it would send in `Rejected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeRefusal {
    /// A `rejected_*` code.
    pub code: crate::ReasonCode,
    /// Text with the figures.
    pub detail: String,
}

impl RunnerCaps {
    /// The scheduling view, with the runner's own zone.
    pub fn into_capabilities(self) -> lr_core::Capabilities {
        self.caps.into_capabilities(self.zone)
    }
}

/// A read request with its correlation id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadCall {
    /// Correlation id echoed in the answer.
    pub req: u64,
    /// What is asked.
    pub request: ReadRequest,
}

/// The answer to a read request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadAnswer {
    /// Correlation id of the request.
    pub req: u64,
    /// The answer.
    pub reply: ReadReply,
}

/// A piece of a followed log, for the request `req`; `text` is at most `CHUNK_TEXT_LIMIT` bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogChunk {
    /// Correlation id of the log request.
    pub req: u64,
    /// Log text.
    pub text: String,
    /// No more text follows.
    pub end: bool,
}

/// An event of a subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMsg {
    /// Subscription id.
    pub sub: u64,
    /// What happened.
    pub event: QueueEvent,
}

/// A request for the slot of an unmanaged runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotAcquire {
    /// Name of the unmanaged runner.
    pub name: String,
    /// The hook wants `SlotWaiting` messages while it waits. Absent from older hooks, which
    /// are never sent one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub progress: bool,
    /// The job the request is made for, an opaque text that is the same in the release of that
    /// job. Absent from older hooks and when the hook knows none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

/// What a waiting slot waits for, sent to a hook that asked for it whenever it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotWaiting {
    /// Name of the unmanaged runner.
    pub name: String,
    /// Place in the broker's waiting list, from 1: orders and slots together, in the order the
    /// planner will serve them.
    pub position: u32,
    /// How many wait in all.
    pub of: u32,
    /// How long the slot has waited, in seconds.
    pub waited_s: u64,
    /// Why it waits, as the wait reason of an order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who holds the pool, one text each: a running job (client label and time) or a held slot.
    #[serde(default)]
    pub holders: Vec<String>,
}

/// The unmanaged runner gives its slot back or stops waiting for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotRelease {
    /// Name of the unmanaged runner.
    pub name: String,
    /// The job that ends, as its `SlotAcquire` named it: the requests and the hold of that job end
    /// and those that arrived before it, never those of a newer job. Absent, all requests of the
    /// name and its hold end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
}

/// The slot is held; it is taken back at `expires_at` unless released.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotGranted {
    /// Name of the unmanaged runner.
    pub name: String,
    /// When the broker takes the slot back.
    pub expires_at: Timestamp,
}

/// The slot is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotDenied {
    /// Name of the unmanaged runner.
    pub name: String,
    /// Why.
    pub message: String,
    /// The request waited and a release from another connection ended it. Absent from older
    /// brokers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub released: bool,
}

/// Answer to a release: whether the slot was held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotReleased {
    /// Name of the unmanaged runner.
    pub name: String,
    /// Whether the slot was held when the release arrived.
    pub held: bool,
}

/// Register an unmanaged runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmanagedAdd {
    /// Name of the runner.
    pub name: String,
    /// Its kind.
    pub kind: UnmanagedKind,
    /// Its directory on the machine.
    pub dir: Option<String>,
    /// Seconds after which a held slot is taken back.
    pub ttl_s: u64,
    /// Client label the slots of the runner are planned with, so a `[[rule]]` can match them; absent keeps the label of the OS user that runs the hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether the runner may be frozen while it must not take new work; absent keeps what the registration says, and a new one may be frozen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze: Option<FreezeMode>,
}

/// Remove an unmanaged runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmanagedRemove {
    /// Name of the runner.
    pub name: String,
}

/// Set or clear the client label the slots of an unmanaged runner are planned with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmanagedLabel {
    /// Name of the runner.
    pub name: String,
    /// The new label; `None` clears it, so the slots carry the label of the hook's client again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// An unmanaged runner was added or removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmanagedDone {
    /// Name of the runner.
    pub name: String,
    /// Things the user should know about, such as a hook that could not be set.
    pub warnings: Vec<String>,
    /// For a removal: the directory the removed registration was stored with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// A registered runner that must not take new work now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedRunner {
    /// Name of the runner.
    pub name: String,
    /// Its kind.
    pub kind: UnmanagedKind,
    /// Its directory on the machine.
    pub dir: String,
}

/// The registered runners with a directory that must not take new work now: while a slot is held,
/// all that neither hold a slot nor wait for one, but for those that may not be frozen. Always the
/// whole set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedRunners {
    /// The runners, by name.
    pub runners: Vec<PausedRunner>,
    /// All registered runners with a directory that may be frozen, also while none must stop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freezable: Vec<PausedRunner>,
}

/// A runner the sender can freeze.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Freezable {
    /// Name of the runner.
    pub name: String,
    /// Whether it is frozen now.
    pub frozen: bool,
}

/// What a client that watches the paused runners can freeze. Always the whole set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Freezing {
    /// The runners, by name.
    pub runners: Vec<Freezable>,
}

/// Messages a hub sends to a broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToBroker {
    /// Connect with an existing key.
    Hello(Hello),
    /// Join the broker with a one-time code.
    Join(Join),
    /// Ask for the runners and their capabilities.
    CapabilitiesQuery(CapabilitiesQuery),
    /// Place an order.
    Order(Order),
    /// Cancel a job.
    Cancel(HubCancel),
    /// Give a not yet started order back.
    Withdraw(Withdraw),
    /// Last accepted seq of broker messages per job after a reconnect.
    Resume(Resume),
    /// Confirms broker messages up to `seq`.
    Ack(Ack),
    /// Every 15 seconds.
    Heartbeat,
    /// The hub leaves in an orderly way.
    Bye(Bye),
    /// Read state, history, explain, log, stats or subscribe.
    Read(ReadCall),
    /// Ask for the slot of an unmanaged runner.
    SlotAcquire(SlotAcquire),
    /// Give the slot back.
    SlotRelease(SlotRelease),
    /// Register an unmanaged runner.
    UnmanagedAdd(UnmanagedAdd),
    /// Remove an unmanaged runner.
    UnmanagedRemove(UnmanagedRemove),
    /// Set or clear the client label of an unmanaged runner.
    UnmanagedLabel(UnmanagedLabel),
    /// Ask to be told, now and on every change, which registered runners must not take new work.
    /// An older broker does not answer.
    WatchPaused,
    /// Tell which runners the sender can freeze and which are frozen; sent after `watch_paused` and
    /// on every change. Not answered.
    Freezing(Freezing),
    /// A refusal.
    Error(ProtocolError),
}

/// The score of one core measured by a runner, or by the broker on its own machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedScore {
    /// Runner name as the broker lists it; absent for the machine of the broker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Score of one core.
    pub score: u64,
    /// Version of the benchmark that gave the score.
    pub bench: u16,
}

/// The scores a broker has measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedScores {
    /// The scores.
    pub scores: Vec<SpeedScore>,
}

/// Messages a broker sends to a hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerToHub {
    /// Answer to `hello`, with the zone of the hub.
    Welcome(Welcome),
    /// Answer to `join`.
    Joined(Joined),
    /// Reply to the capabilities query.
    CapabilitiesReply(CapabilitiesReply),
    /// The order is stored.
    Accepted(Accepted),
    /// The order is refused.
    Rejected(Rejected),
    /// The job started.
    Started(StartedNotice),
    /// A piece of output.
    Chunk(Chunk),
    /// Result of a step.
    StepResult(StepResult),
    /// Final result of a job.
    JobResult(JobResult),
    /// A cancel is confirmed.
    CancelAck(CancelAck),
    /// An accepted order that did not start is given back.
    Returned(Returned),
    /// The answer to a `withdraw` of an order that is not queued here and not running.
    NotWaiting(NotWaiting),
    /// Answer to a read request.
    ReadReply(ReadAnswer),
    /// A piece of a followed log.
    LogChunk(LogChunk),
    /// An event of a subscription.
    Event(EventMsg),
    /// Last accepted seq of hub messages per job after a reconnect.
    Resume(Resume),
    /// Confirms hub messages up to `seq`.
    Ack(Ack),
    /// Every 15 seconds.
    Heartbeat,
    /// The broker closes in an orderly way.
    Bye(Bye),
    /// The slot is held.
    SlotGranted(SlotGranted),
    /// The slot is refused.
    SlotDenied(SlotDenied),
    /// A waiting slot's position and what it waits for; sent only to a hook that asked.
    SlotWaiting(SlotWaiting),
    /// The slot was released.
    SlotReleased(SlotReleased),
    /// An unmanaged runner was added or removed.
    UnmanagedDone(UnmanagedDone),
    /// The registered runners that must not take new work; sent only to a client that asked.
    Paused(PausedRunners),
    /// Scores of a speed measurement, sent to every hub as they arrive and after its hello; an
    /// older hub ignores it.
    SpeedScores(SpeedScores),
    /// A refusal.
    Error(ProtocolError),
}

message!(
    HubToBroker,
    local: false,
    [
        "hello",
        "join",
        "capabilities_query",
        "order",
        "cancel",
        "withdraw",
        "resume",
        "ack",
        "heartbeat",
        "bye",
        "read",
        "slot_acquire",
        "slot_release",
        "unmanaged_add",
        "unmanaged_remove",
        "unmanaged_label",
        "watch_paused",
        "freezing",
        "error"
    ],
    check: |m: &HubToBroker| match m {
        HubToBroker::Order(o) => seq_from_one(o.seq),
        HubToBroker::Cancel(c) => seq_from_one(c.seq),
        _ => Ok(()),
    }
);

message!(
    BrokerToHub,
    local: false,
    [
        "welcome",
        "joined",
        "capabilities_reply",
        "accepted",
        "rejected",
        "started",
        "chunk",
        "step_result",
        "job_result",
        "cancel_ack",
        "returned",
        "not_waiting",
        "read_reply",
        "log_chunk",
        "event",
        "resume",
        "ack",
        "heartbeat",
        "bye",
        "slot_granted",
        "slot_denied",
        "slot_waiting",
        "slot_released",
        "unmanaged_done",
        "paused",
        "speed_scores",
        "error"
    ],
    check: |m: &BrokerToHub| match m {
        BrokerToHub::Started(s) => seq_from_one(s.seq),
        BrokerToHub::Chunk(c) => check_chunk(c),
        BrokerToHub::LogChunk(l) if l.text.len() > CHUNK_TEXT_LIMIT => Err(format!(
            "log chunk text of {} bytes exceeds {CHUNK_TEXT_LIMIT}",
            l.text.len()
        )),
        BrokerToHub::StepResult(s) => seq_from_one(s.seq),
        BrokerToHub::JobResult(r) => final_result(r),
        BrokerToHub::CancelAck(c) if c.seq == 0 && c.outcome == CancelOutcome::Denied => Ok(()),
        BrokerToHub::CancelAck(c) => seq_from_one(c.seq),
        BrokerToHub::Returned(r) => seq_from_one(r.seq),
        BrokerToHub::Rejected(r) if !r.code.is_rejection() => {
            Err(format!("rejection with code `{}`", r.code))
        }
        _ => Ok(()),
    }
);

impl Sequenced for HubToBroker {
    const DIRECTION: Direction = Direction::HubToBroker;

    fn sequence(&self) -> Option<(&JobId, u64)> {
        match self {
            HubToBroker::Order(m) => Some((&m.job, m.seq)),
            HubToBroker::Cancel(m) => Some((&m.job, m.seq)),
            _ => None,
        }
    }
}

impl Sequenced for BrokerToHub {
    const DIRECTION: Direction = Direction::BrokerToHub;

    fn sequence(&self) -> Option<(&JobId, u64)> {
        match self {
            BrokerToHub::Started(m) => Some((&m.job, m.seq)),
            BrokerToHub::Chunk(m) => Some((&m.job, m.seq)),
            BrokerToHub::StepResult(m) => Some((&m.job, m.seq)),
            BrokerToHub::JobResult(m) => Some((&m.job, m.seq)),
            BrokerToHub::CancelAck(m) if m.seq == 0 => None,
            BrokerToHub::CancelAck(m) => Some((&m.job, m.seq)),
            BrokerToHub::Returned(m) => Some((&m.job, m.seq)),
            _ => None,
        }
    }
}

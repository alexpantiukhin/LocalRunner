use crate::secrets::SecretValue;
use async_trait::async_trait;
use lr_core::{JobId, JobState, StepSpec, StepState, Timestamp};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::watch;

/// Grace between the soft stop signal of a cancel and killing the tree (spec 7.3).
pub const DEFAULT_CANCEL_GRACE: Duration = Duration::from_secs(10);

/// Replacement for a secret value found in job output (spec 3.13).
pub const MASK: &str = "***";

/// One step of a job as the runner executes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStep {
    /// The step from the order.
    pub spec: StepSpec,
    /// Secrets this step requested, as environment variable name and value; only this step's
    /// processes see them (spec 3.13).
    pub secrets: Vec<(String, SecretValue)>,
}

impl From<StepSpec> for JobStep {
    fn from(spec: StepSpec) -> JobStep {
        JobStep {
            spec,
            secrets: Vec::new(),
        }
    }
}

/// What the owner does when a job exceeds a resource ceiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Enforce {
    /// Only the peaks are measured; no limit is applied.
    #[default]
    Off,
    /// A warning line goes into the step output and the job keeps running.
    Warn,
    /// The OS holds the memory of the tree at the ceiling where it can (allocations beyond it
    /// fail or are throttled) and nothing is killed for it; where the OS cannot, this acts as
    /// [`Enforce::Warn`]. Disk acts as [`Enforce::Warn`]. A job that fails after the OS limit was
    /// reached ends with [`JobOutcome::exceeded`] set.
    Limit,
    /// The whole tree is killed and the job ends failed with [`JobOutcome::exceeded`] set.
    Kill,
}

/// Resource ceilings for the processes of one job. The memory and disk values are already the
/// ceiling (declared value times the owner's margin), computed by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Memory ceiling of the whole process tree, MB.
    pub mem_mb: Option<u64>,
    /// Share of CPU time in thousandths of one core (1000 is one core of CPU time, not core
    /// pinning). Applied as a hard cap by the OS where it can, else by lowering priority.
    pub cpu_millis: Option<u32>,
    /// Maximum number of processes of the job.
    pub procs: Option<u32>,
    /// Ceiling of the bytes occupied under [`ResourceLimits::disk_dirs`], MB.
    pub disk_mb: Option<u64>,
    /// Workspace and temporary directories whose size is measured.
    pub disk_dirs: Vec<PathBuf>,
    /// What happens on exceeding; with [`Enforce::Off`] no limit is applied at all.
    pub mode: Enforce,
    /// The declared memory, for messages.
    pub declared_mem_mb: Option<u64>,
    /// The declared disk, for messages.
    pub declared_disk_mb: Option<u64>,
}

/// Which resource a ceiling was exceeded for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitedResource {
    /// Memory of the process tree.
    Memory,
    /// Disk space of the job directories.
    Disk,
}

/// A ceiling a job exceeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exceeded {
    /// The resource.
    pub resource: LimitedResource,
    /// The ceiling, MB.
    pub limit_mb: u64,
    /// The declared amount, MB, when known.
    pub declared_mb: Option<u64>,
    /// The peak seen, MB.
    pub peak_mb: u64,
}

/// How the ceiling follows from the declared value of `key`, as `ceiling = mem_mb × 1.25`; the
/// factor is the ratio of the two values to hundredths, and the text reads
/// `ceiling ≈ mem_mb × 1.25 (rounded)` when that factor does not give the ceiling exactly.
pub fn ceiling_rule(key: &str, declared_mb: u64, ceiling_mb: u64) -> String {
    let declared = declared_mb.max(1);
    let pct = ceiling_mb.saturating_mul(100) / declared;
    let factor = format!("{}.{:02}", pct / 100, pct % 100);
    match declared.saturating_mul(pct) == ceiling_mb.saturating_mul(100) {
        true => format!("ceiling = {key} × {factor}"),
        false => format!("ceiling ≈ {key} × {factor} (rounded)"),
    }
}

/// Peaks measured over a job; `None` when nothing was measured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Peak memory of the process tree, MB.
    pub peak_mem_mb: Option<u64>,
    /// Peak size of the job directories, MB.
    pub peak_disk_mb: Option<u64>,
    /// How long the job ran against its CPU quota, as measured; whether it is worth reporting is
    /// judged once over the whole job ([`lr_core::CpuHeld::noticeable`]).
    pub cpu_held: Option<lr_core::CpuHeld>,
}

/// Everything a [`ProcessRunner`] needs to run one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    /// The job.
    pub job: JobId,
    /// Steps in order.
    pub steps: Vec<JobStep>,
    /// Job timeout: no step runs past it.
    pub timeout_s: u64,
    /// Working directory of every step (prepared by the `source` step).
    pub cwd: PathBuf,
    /// The complete environment of the job, built from scratch by the runner: nothing of the
    /// runner process environment is inherited (spec 3.13).
    pub env: Vec<(String, String)>,
    /// Grace between the soft signal and the kill on [`Stop::Cancel`].
    pub cancel_grace: Duration,
    /// Name and value pairs written in the log header of each step (project, source, label,
    /// note, cwd, cancel reason).
    pub header: Vec<(String, String)>,
    /// Resource ceilings; the default sets none.
    pub limits: ResourceLimits,
}

impl JobSpec {
    /// A job in the current directory with an empty environment and the default grace.
    pub fn new(job: JobId, timeout_s: u64, steps: Vec<StepSpec>) -> JobSpec {
        JobSpec {
            job,
            steps: steps.into_iter().map(JobStep::from).collect(),
            timeout_s,
            cwd: PathBuf::from("."),
            env: Vec::new(),
            cancel_grace: DEFAULT_CANCEL_GRACE,
            header: Vec::new(),
            limits: ResourceLimits::default(),
        }
    }

    /// Every secret value of every step, for masking.
    pub fn secret_values(&self) -> Vec<&SecretValue> {
        self.steps
            .iter()
            .flat_map(|s| s.secrets.iter().map(|(_, v)| v))
            .collect()
    }
}

/// How one step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    /// Step name.
    pub name: String,
    /// Final step state.
    pub state: StepState,
    /// Exit code when the process exited by itself.
    pub exit_code: Option<i32>,
    /// When the step started; `None` when it never started.
    pub started_at: Option<Timestamp>,
    /// When the step ended; `None` when it never started.
    pub finished_at: Option<Timestamp>,
}

/// How a job ended, as the runner reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobOutcome {
    /// `Passed`, `Failed`, `Timeout` or `Cancelled`.
    pub state: JobState,
    /// Exit code of the last step that exited by itself.
    pub exit_code: Option<i32>,
    /// One outcome per step, in order.
    pub steps: Vec<StepOutcome>,
    /// Peaks measured over the job.
    pub usage: Usage,
    /// The ceiling that ended the job, when it was killed for exceeding one; the state is then
    /// `Failed` and the job is not an ordinary non-zero exit.
    pub exceeded: Option<Exceeded>,
}

/// The source of a piece of job output. A receiver that decodes text keeps its state per
/// source, since the pieces of two sources arrive interleaved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OutputStream {
    /// Standard output of a step.
    Stdout,
    /// Standard error of a step.
    Stderr,
    /// Lines localrunner itself writes, in UTF-8.
    Note,
}

/// Progress of a running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    /// Step `index` started.
    StepStarted {
        /// Step index.
        index: usize,
        /// Step name.
        name: String,
        /// Start time.
        at: Timestamp,
    },
    /// The root process of step `index` runs: its pid and start fingerprint, which the runner
    /// keeps so that after its own crash it can kill what the step left behind (spec 3.11).
    StepProcess {
        /// Step index.
        index: usize,
        /// The root process of the step.
        process: ProcessRef,
    },
    /// Raw output of step `index`, secrets already masked.
    Output {
        /// Step index.
        index: usize,
        /// Where the bytes come from.
        stream: OutputStream,
        /// Output bytes, not necessarily UTF-8 or line aligned.
        data: Vec<u8>,
    },
    /// Step `index` ended.
    StepFinished {
        /// Step index.
        index: usize,
        /// Its outcome.
        outcome: StepOutcome,
    },
}

/// Receives the output and step boundaries of a job. This is job data (spec 8), not
/// diagnostics: it never goes to a [`crate::LogSink`] (spec 12). A slow receiver
/// back-pressures the job.
///
/// `emit` must be cancel safe: after a stop or a timeout the runner waits for an event only a
/// bounded time and then drops the unfinished `emit` future, so dropping it must leave the
/// receiver consistent (the event is either taken whole or not at all).
#[async_trait]
pub trait JobOutput: Send + Sync {
    /// Takes one event.
    async fn emit(&self, event: JobEvent);
}

/// What stopping a job asks for; `Kill` is stronger than `Cancel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
    /// Soft signal (Ctrl+Break on Windows, SIGTERM elsewhere), then kill the tree after the
    /// job's `cancel_grace` (spec 7.3).
    Cancel,
    /// Kill the tree at once (authorization refused, broker gone past its grace).
    Kill,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StopState {
    stop: Option<Stop>,
    reason: Option<String>,
}

/// Requests a stop of a running job.
#[derive(Debug)]
pub struct StopHandle(watch::Sender<StopState>);

/// Watched by a running job for stop requests.
#[derive(Debug, Clone)]
pub struct StopSignal(watch::Receiver<StopState>);

/// A connected stop handle and signal.
pub fn stop_signal() -> (StopHandle, StopSignal) {
    let (tx, rx) = watch::channel(StopState::default());
    (StopHandle(tx), StopSignal(rx))
}

impl StopHandle {
    /// Requests `stop`; a weaker request never replaces a stronger one.
    pub fn stop(&self, stop: Stop) {
        self.request(stop, None);
    }

    /// Requests `stop` with the cancel reason for the job log (who, when and `--reason`,
    /// spec 7.3). The first reason given is kept; a weaker request still never replaces a
    /// stronger stop.
    pub fn stop_with_reason(&self, stop: Stop, reason: &str) {
        self.request(stop, Some(reason.to_string()));
    }

    fn request(&self, stop: Stop, reason: Option<String>) {
        self.0.send_if_modified(|cur| {
            let mut changed = false;
            if cur.stop.is_none_or(|c| stop > c) {
                cur.stop = Some(stop);
                changed = true;
            }
            if cur.reason.is_none() && reason.is_some() {
                cur.reason = reason;
                changed = true;
            }
            changed
        });
    }
}

impl StopSignal {
    /// The strongest stop requested so far.
    pub fn current(&self) -> Option<Stop> {
        self.0.borrow().stop
    }

    /// The reason given with a stop request, if any.
    pub fn reason(&self) -> Option<String> {
        self.0.borrow().reason.clone()
    }

    /// Completes once a stop at least as strong as `level` is requested; never completes when
    /// the handle is dropped without one.
    pub async fn reached(&mut self, level: Stop) -> Stop {
        loop {
            if let Some(stop) = self.0.borrow_and_update().stop {
                if stop >= level {
                    return stop;
                }
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// A process on this machine, identified by pid and its per-OS start fingerprint, so a reused
/// pid is never mistaken for the original process (spec 7.3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessRef {
    /// Process id.
    pub pid: u32,
    /// Start fingerprint as the OS reports it; `None` when it could not be obtained.
    pub start: Option<u64>,
}

/// A long-lived process started outside a job: a runner service (spec 3.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Command line.
    pub command: String,
    /// Working directory.
    pub cwd: PathBuf,
    /// Complete environment.
    pub env: Vec<(String, String)>,
    /// Secrets explicitly requested by the service.
    pub secrets: Vec<(String, SecretValue)>,
}

impl SpawnSpec {
    /// A command with an empty environment.
    pub fn new(command: &str, cwd: PathBuf) -> SpawnSpec {
        SpawnSpec {
            command: command.to_string(),
            cwd,
            env: Vec::new(),
            secrets: Vec::new(),
        }
    }
}

/// Why a process operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessError {
    /// The process could not be started.
    Spawn(String),
    /// The process has no start fingerprint, so killing by pid could hit a reused pid.
    Unverifiable(u32),
    /// Any other failure.
    Io(String),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessError::Spawn(e) => write!(f, "spawn failed: {e}"),
            ProcessError::Unverifiable(pid) => {
                write!(f, "process {pid} has no start time, not killed")
            }
            ProcessError::Io(e) => write!(f, "i/o: {e}"),
        }
    }
}

impl std::error::Error for ProcessError {}

/// Runs jobs and kills process trees (implemented by `lr-exec`).
///
/// Contract of `run_job`: steps run in order in `cwd`; each step is killed at the earlier of
/// its own `timeout_s` and the time left of the job's `timeout_s`, at once and without a soft
/// signal, and ends `timeout`; a step reached with no time left is `timeout` without starting.
/// A failed step skips the rest unless it has `continue_on_failure`; the job is then still
/// `failed`. On [`Stop::Cancel`] the running step gets the soft signal and is killed after
/// `cancel_grace`; on [`Stop::Kill`] it is killed at once; it ends `cancelled`, later steps
/// `skipped`, the job `cancelled`, and `run_job` returns only when the tree is dead. Output
/// is passed to `output` with every secret value of the job replaced by [`MASK`], also when a
/// value is split across reads of the process output: [`mask_secrets`] works on one buffer
/// only, so the implementation buffers output (for example up to a line end, or keeps the
/// last `max secret length - 1` bytes back) before masking and emitting. A step that cannot be
/// spawned is `failed` without an exit code. All times come from the runner's clock.
#[async_trait]
pub trait ProcessRunner: Send + Sync {
    /// Runs `spec` to its end and reports how it ended.
    async fn run_job(&self, spec: JobSpec, output: &dyn JobOutput, stop: StopSignal) -> JobOutcome;

    /// Starts a long-lived process inside its own process container (Job Object, cgroup or
    /// process group) and returns it with its start fingerprint.
    async fn spawn(&self, spec: SpawnSpec) -> Result<ProcessRef, ProcessError>;

    /// Kills the whole tree of `process` if it is still the same process (same start
    /// fingerprint); a process already gone is not an error. When it is gone, an
    /// implementation may kill what it left behind (on Unix its process group) only if the
    /// fingerprint shows it started in the current boot of the OS. Refuses a reference without
    /// a fingerprint.
    async fn kill_tree(&self, process: &ProcessRef) -> Result<(), ProcessError>;

    /// Kills what runs of an earlier, crashed runner process left in containers that outlive
    /// their root process (Linux: `lr-<pid>-<n>` cgroup scopes whose runner pid is gone).
    /// Nothing to do where the container dies with the runner (Windows Job Object).
    async fn sweep_orphans(&self) {}

    /// An id of the current boot of the OS, the same until the machine starts again; `None`
    /// where it cannot be read.
    fn boot_id(&self) -> Option<String> {
        None
    }
}

/// Whether a process recorded earlier still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// A process with this pid and this start fingerprint runs.
    Alive,
    /// No process with this pid, or its start fingerprint differs (the pid was reused).
    Dead,
    /// The start fingerprint could not be read, or the pid is 0: never treated as dead; the
    /// caller logs a warning instead of killing (spec 7.3).
    Unknown,
}

/// Checks processes of this machine by pid and start fingerprint (hub reaper, runner orphan
/// search).
pub trait ProcessInspector: Send + Sync {
    /// Liveness of the process recorded as `pid` started at `start`.
    fn liveness(&self, pid: u32, start: u64) -> Liveness;
}

/// Replaces every occurrence of each non-empty secret value in `data` with [`MASK`]. It sees
/// only this buffer: a value split between two chunks is not found, so callers mask buffered
/// output, never raw reads (see [`ProcessRunner`]).
pub fn mask_secrets(data: &[u8], secrets: &[&SecretValue]) -> Vec<u8> {
    let mut out = data.to_vec();
    for secret in secrets {
        let needle = secret.expose().as_bytes();
        if needle.is_empty() {
            continue;
        }
        let mut masked = Vec::with_capacity(out.len());
        let mut i = 0;
        while i < out.len() {
            if out[i..].starts_with(needle) {
                masked.extend_from_slice(MASK.as_bytes());
                i += needle.len();
            } else {
                masked.push(out[i]);
                i += 1;
            }
        }
        out = masked;
    }
    out
}

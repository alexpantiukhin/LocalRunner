#[cfg(unix)]
use crate::os_unix as os;
#[cfg(windows)]
use crate::os_windows as os;
use crate::probe::{probe, Probe};
use std::fmt;
use std::path::PathBuf;

/// A running process of this machine and the program it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningProcess {
    /// Its pid.
    pub pid: u32,
    /// Its start fingerprint, see [`crate::process_start`].
    pub start: u64,
    /// The file it runs, with links resolved by the OS.
    pub exe: PathBuf,
}

/// Whether a process runs or is suspended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// It runs.
    Running,
    /// It is suspended as a whole.
    Suspended,
    /// No process with this pid and start fingerprint.
    Gone,
    /// The state cannot be read, or only some of its threads are suspended (Windows).
    Unknown,
}

/// Why a process was not suspended, resumed or killed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// No process with this pid and start fingerprint.
    Gone,
    /// The OS refused; the reason.
    Failed(String),
    /// Only from [`suspend_process`]: the process may stay suspended, since neither its stop nor
    /// its resume could be confirmed; the reason.
    MaybeSuspended(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControlError::Gone => f.write_str("the process is gone"),
            ControlError::Failed(why) | ControlError::MaybeSuspended(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ControlError {}

fn not_this_process(pid: u32) -> Result<(), ControlError> {
    if pid == 0 || pid == std::process::id() {
        return Err(ControlError::Failed(format!(
            "process {pid} is not to be controlled from here"
        )));
    }
    Ok(())
}

/// The processes whose program this user can read.
pub fn running_processes() -> Vec<RunningProcess> {
    os::parents()
        .into_keys()
        .filter_map(|pid| {
            let Probe::Alive(start) = probe(pid) else {
                return None;
            };
            let exe = os::exe(pid)?;
            Some(RunningProcess { pid, start, exe })
        })
        .collect()
}

/// Whether the process `pid` started at `start` runs or is suspended.
pub fn run_state(pid: u32, start: u64) -> RunState {
    match probe(pid) {
        Probe::Alive(now) if now == start => match os::stopped(pid) {
            Some(true) => RunState::Suspended,
            Some(false) => RunState::Running,
            None => RunState::Unknown,
        },
        Probe::Alive(_) | Probe::Gone => RunState::Gone,
        Probe::Unreadable => RunState::Unknown,
    }
}

/// Suspends the process `pid` started at `start`, not its children, and returns when it has
/// stopped; a process that is suspended already stays as it is, so one [`resume_process`] undoes
/// any number of calls. After an error the process is not left suspended by this call, except after
/// [`ControlError::MaybeSuspended`].
pub fn suspend_process(pid: u32, start: u64) -> Result<(), ControlError> {
    not_this_process(pid)?;
    os::suspend(pid, start)
}

/// Lets the process `pid` started at `start` run again; nothing happens to one that runs.
pub fn resume_process(pid: u32, start: u64) -> Result<(), ControlError> {
    not_this_process(pid)?;
    os::resume(pid, start)
}

/// Kills the process `pid` started at `start`, suspended or not, and not its children. On Windows
/// its exit code is 137, as a shell reports a kill elsewhere.
pub fn kill_process(pid: u32, start: u64) -> Result<(), ControlError> {
    not_this_process(pid)?;
    os::kill(pid, start)
}

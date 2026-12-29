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
    /// The state cannot be read.
    Unknown,
}

/// Why a process was not suspended, resumed or killed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// No process with this pid and start fingerprint.
    Gone,
    /// The OS refused; the reason.
    Failed(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControlError::Gone => f.write_str("the process is gone"),
            ControlError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ControlError {}

pub fn running_processes() -> Vec<RunningProcess> {
    Vec::new()
}
pub fn run_state(_: u32, _: u64) -> RunState {
    RunState::Unknown
}
pub fn suspend_process(_: u32, _: u64) -> Result<(), ControlError> {
    Ok(())
}
pub fn resume_process(_: u32, _: u64) -> Result<(), ControlError> {
    Ok(())
}
pub fn kill_process(_: u32, _: u64) -> Result<(), ControlError> {
    Ok(())
}

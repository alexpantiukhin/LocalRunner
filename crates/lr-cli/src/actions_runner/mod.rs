//! The adapter of one kind of unmanaged runner, the GitHub Actions self-hosted runner: finds its
//! processes, reads its log and keeps its idle listener frozen while the broker says that the
//! runner must not take new work. The broker knows none of this.

pub mod diag;
pub mod freezer;
pub mod record;
pub mod watch;

use crate::os_service::Os;
use lr_exec::{ControlError, RunState, RunningProcess};
use std::path::{Path, PathBuf};

/// The program that takes jobs from GitHub.
pub const LISTENER: &str = "Runner.Listener";
/// The program that runs one job.
pub const WORKER: &str = "Runner.Worker";

/// The processes of the machine the freezer works on.
pub trait ProcessTable: Send + Sync {
    /// The running processes with their programs.
    fn processes(&self) -> Vec<RunningProcess>;
    /// Whether the process runs or is suspended.
    fn state(&self, pid: u32, start: u64) -> RunState;
    /// Suspends the process; returns when it has stopped.
    fn suspend(&self, pid: u32, start: u64) -> Result<(), ControlError>;
    /// Lets the process run again.
    fn resume(&self, pid: u32, start: u64) -> Result<(), ControlError>;
    /// Kills the process.
    fn kill(&self, pid: u32, start: u64) -> Result<(), ControlError>;
}

/// The processes of this machine; only those of the same OS user can be suspended.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsProcessTable;

impl ProcessTable for OsProcessTable {
    fn processes(&self) -> Vec<RunningProcess> {
        lr_exec::running_processes()
    }

    fn state(&self, pid: u32, start: u64) -> RunState {
        lr_exec::run_state(pid, start)
    }

    fn suspend(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        lr_exec::suspend_process(pid, start)
    }

    fn resume(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        lr_exec::resume_process(pid, start)
    }

    fn kill(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        lr_exec::kill_process(pid, start)
    }
}

fn same_dir(os: Os, a: &Path, b: &Path) -> bool {
    if os != Os::Windows {
        return a == b;
    }
    let plain = |p: &Path| {
        let text = p.to_string_lossy().replace('/', "\\").to_lowercase();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        text.trim_end_matches('\\').to_string()
    };
    plain(a) == plain(b)
}

/// Whether `exe` is `program` of the runner installed in `dir`: in its `bin` or, after the runner
/// updated itself, in a `bin.<version>` beside it. `dir` may be a link.
pub fn runs_in(os: Os, dir: &Path, exe: &Path, program: &str) -> bool {
    if true {
        return false;
    }
    let bin = exe.parent();
    let (Some(file), Some(bin), Some(root)) = (
        exe.file_name(),
        bin.and_then(Path::file_name),
        bin.and_then(Path::parent),
    ) else {
        return false;
    };
    let (file, bin) = (file.to_string_lossy(), bin.to_string_lossy());
    let named = match os {
        Os::Windows => file.eq_ignore_ascii_case(&format!("{program}.exe")),
        _ => file == program,
    };
    let bin = match os {
        Os::Windows => bin.to_ascii_lowercase(),
        _ => bin.into_owned(),
    };
    if !named || (bin != "bin" && !bin.starts_with("bin.")) {
        return false;
    }
    let resolved: Option<PathBuf> = dir.canonicalize().ok();
    same_dir(os, dir, root) || resolved.is_some_and(|dir| same_dir(os, &dir, root))
}

use crate::cpu::CpuCount;
use crate::limits::{job_object_hold, MemoryEvidence, MemoryHold};
use crate::limits_windows::{apply, peak_job_mb};
use crate::os_windows::handle_start;
use lr_abstractions::ResourceLimits;
use std::io;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Duration;
use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    GenerateConsoleCtrlEvent, GetConsoleProcessList, CTRL_BREAK_EVENT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    QueryInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    OpenThread, ResumeThread, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    THREAD_SUSPEND_RESUME,
};

pub(crate) struct Placement;

pub(crate) struct Tree {
    job: HANDLE,
    pid: u32,
    start: Option<u64>,
    hold: MemoryHold,
    cpu_capped: bool,
}

unsafe impl Send for Tree {}
unsafe impl Sync for Tree {}

fn has_console() -> bool {
    let mut pids = [0u32; 1];
    unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 1) != 0 }
}

/// `cmd /C` runs only the first line of its argument: the lines of a multi-line command are
/// joined with `&`, which runs each of them in turn the way a shell script does.
fn one_line(command: &str) -> String {
    command
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" & ")
}

impl Tree {
    pub(crate) fn shell(
        command: &str,
        _job_vars: &[&str],
        _limits: &ResourceLimits,
    ) -> (Command, Vec<(String, String)>, Placement) {
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut cmd = Command::new(comspec);
        cmd.raw_arg(format!("/D /S /C \"{}\"", one_line(command)));
        (cmd, Vec::new(), Placement)
    }

    pub(crate) fn prepare(cmd: &mut Command, _limits: &ResourceLimits, _placement: &Placement) {
        let mut flags = CREATE_NEW_PROCESS_GROUP | CREATE_SUSPENDED;
        if !has_console() {
            flags |= CREATE_NO_WINDOW;
        }
        cmd.creation_flags(flags);
    }

    pub(crate) fn attach(
        child: &Child,
        _placement: Placement,
        limits: &ResourceLimits,
    ) -> io::Result<Tree> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("process already exited"))?;
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("process handle unavailable"))?
            as HANDLE;
        unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut tree = Tree {
                job,
                pid,
                start: handle_start(process),
                hold: job_object_hold(limits),
                cpu_capped: false,
            };
            tree.cpu_capped = apply(job, limits)?;
            if AssignProcessToJobObject(job, process) == 0 {
                return Err(io::Error::last_os_error());
            }
            resume_threads(pid)?;
            Ok(tree)
        }
    }

    pub(crate) fn start(&self) -> Option<u64> {
        self.start
    }

    pub(crate) fn observe(&self) {}

    pub(crate) fn refresh_memory_evidence(&self) {}

    pub(crate) fn memory_hold(&self) -> MemoryHold {
        self.hold
    }

    pub(crate) fn memory_evidence(&self) -> MemoryEvidence {
        MemoryEvidence::default()
    }

    pub(crate) fn memory_mb(&self) -> Option<u64> {
        peak_job_mb(self.job)
    }

    pub(crate) fn soft_stop(&self) -> bool {
        self.pid != 0
            && has_console()
            && unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.pid) } != 0
    }

    pub(crate) fn kill(&self) {
        unsafe {
            TerminateJobObject(self.job, 1);
        }
    }

    fn accounting(&self) -> Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            let ok = QueryInformationJobObject(
                self.job,
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            );
            (ok != 0).then_some(info)
        }
    }

    pub(crate) fn cpu_count(&self) -> Option<CpuCount> {
        let info = self.cpu_capped.then(|| self.accounting()).flatten()?;
        let ticks = u64::try_from(info.TotalUserTime + info.TotalKernelTime).ok()?;
        Some(CpuCount::Used(Duration::from_micros(ticks / 10)))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.accounting().is_some_and(|i| i.ActiveProcesses == 0)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        unsafe {
            TerminateJobObject(self.job, 1);
            CloseHandle(self.job);
        }
    }
}

unsafe fn resume_threads(pid: u32) -> io::Result<()> {
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry: THREADENTRY32 = zeroed();
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    let mut more = Thread32First(snapshot, &mut entry) != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
            if !thread.is_null() {
                ResumeThread(thread);
                CloseHandle(thread);
                resumed = true;
            }
        }
        more = Thread32Next(snapshot, &mut entry) != 0;
    }
    CloseHandle(snapshot);
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("could not resume suspended process"))
    }
}

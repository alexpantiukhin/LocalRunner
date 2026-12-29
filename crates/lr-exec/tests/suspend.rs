mod common;

use common::helper::helper_process;
use common::{exited, Helper, Link, Links};
use lr_exec::{
    kill_process, process_start, resume_process, run_state, running_processes, suspend_process,
    ControlError, RunState,
};
use std::process::Child;

struct Started {
    child: Child,
    link: Link,
    pid: u32,
    start: u64,
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn pong() -> Started {
    let links = Links::new().await;
    let child = helper_process(&Helper::new("pong").link(&links))
        .spawn()
        .unwrap();
    let link = links.next().await;
    let pid = child.id();
    assert_eq!(link.pid, pid);
    let start = process_start(pid).expect("the helper runs");
    Started {
        child,
        link,
        pid,
        start,
    }
}

#[tokio::test]
async fn a_process_suspended_twice_runs_again_after_one_resume() {
    let mut p = pong().await;
    assert_eq!(run_state(p.pid, p.start), RunState::Running);
    suspend_process(p.pid, p.start).unwrap();
    assert_eq!(run_state(p.pid, p.start), RunState::Suspended);
    suspend_process(p.pid, p.start).unwrap();
    assert_eq!(run_state(p.pid, p.start), RunState::Suspended);
    resume_process(p.pid, p.start).unwrap();
    assert!(p.link.ping().await, "the process answers again");
    assert_eq!(run_state(p.pid, p.start), RunState::Running);
    resume_process(p.pid, p.start).unwrap();
    assert!(
        p.link.ping().await,
        "a resume of a running process is harmless"
    );
}

#[tokio::test]
async fn a_reused_pid_is_not_touched() {
    let mut p = pong().await;
    let other = p.start ^ 1;
    assert_eq!(run_state(p.pid, other), RunState::Gone);
    assert_eq!(suspend_process(p.pid, other), Err(ControlError::Gone));
    assert_eq!(resume_process(p.pid, other), Err(ControlError::Gone));
    assert_eq!(kill_process(p.pid, other), Err(ControlError::Gone));
    assert!(p.link.ping().await);
}

#[tokio::test]
async fn a_suspended_process_can_be_killed() {
    let mut p = pong().await;
    suspend_process(p.pid, p.start).unwrap();
    kill_process(p.pid, p.start).unwrap();
    exited(p.pid).await;
    let status = p.child.wait().unwrap();
    #[cfg(windows)]
    assert_eq!(status.code(), Some(137));
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }
    assert_eq!(run_state(p.pid, p.start), RunState::Gone);
}

#[tokio::test]
async fn the_list_of_processes_names_the_program_of_each() {
    let p = pong().await;
    let found = running_processes()
        .into_iter()
        .find(|found| found.pid == p.pid)
        .expect("the helper is listed");
    assert_eq!(found.start, p.start);
    assert_eq!(
        found.exe.canonicalize().unwrap(),
        std::env::current_exe().unwrap().canonicalize().unwrap()
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_process_is_suspended_only_with_all_its_threads_and_a_resume_leaves_none_behind() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, SuspendThread, THREAD_SUSPEND_RESUME,
    };
    let mut p = pong().await;
    let mut threads = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        assert_ne!(snapshot, INVALID_HANDLE_VALUE);
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == p.pid {
                threads.push(entry.th32ThreadID);
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        for id in &threads[1..] {
            let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, *id);
            if !thread.is_null() {
                SuspendThread(thread);
                CloseHandle(thread);
            }
        }
    }
    assert!(threads.len() > 1);
    assert_eq!(run_state(p.pid, p.start), RunState::Running);
    suspend_process(p.pid, p.start).unwrap();
    assert_eq!(run_state(p.pid, p.start), RunState::Suspended);
    resume_process(p.pid, p.start).unwrap();
    assert!(p.link.ping().await, "no thread stays suspended");
}

#[test]
fn a_process_does_not_suspend_itself() {
    let pid = std::process::id();
    let start = process_start(pid).unwrap();
    assert!(matches!(
        suspend_process(pid, start),
        Err(ControlError::Failed(_))
    ));
}

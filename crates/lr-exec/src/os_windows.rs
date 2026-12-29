use crate::probe::Probe;
use crate::suspend::ControlError;
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;
use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadSuspendCount};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
#[cfg(target_arch = "x86_64")]
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_AMD64;
#[cfg(target_arch = "aarch64")]
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_ARM64;
use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, CONTEXT};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenThread, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, THREAD_GET_CONTEXT,
    THREAD_QUERY_LIMITED_INFORMATION,
};

pub(crate) fn boot_id() -> Option<String> {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let key = wide(
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters",
    );
    let value = wide("BootId");
    let mut id: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(id).cast(),
            &mut size,
        )
    };
    (status == 0).then(|| id.to_string())
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn open(pid: u32, access: u32) -> Result<Owned, u32> {
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        Err(unsafe { GetLastError() })
    } else {
        Ok(Owned(handle))
    }
}

pub(crate) fn handle_start(handle: HANDLE) -> Option<u64> {
    unsafe {
        let mut created: FILETIME = zeroed();
        let mut exited: FILETIME = zeroed();
        let mut kernel: FILETIME = zeroed();
        let mut user: FILETIME = zeroed();
        if GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
            return None;
        }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

enum Exit {
    Running,
    Exited,
    Unknown,
}

fn exit_state(handle: HANDLE, synchronize: bool) -> Exit {
    unsafe {
        if synchronize {
            return match WaitForSingleObject(handle, 0) {
                WAIT_OBJECT_0 => Exit::Exited,
                WAIT_TIMEOUT => Exit::Running,
                _ => Exit::Unknown,
            };
        }
        let mut code = 0u32;
        if GetExitCodeProcess(handle, &mut code) == 0 || code == STILL_ACTIVE as u32 {
            Exit::Unknown
        } else {
            Exit::Exited
        }
    }
}

pub(crate) fn probe(pid: u32) -> Probe {
    if pid == 0 {
        return Probe::Unreadable;
    }
    let (handle, synchronize) =
        match open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) {
            Ok(h) => (h, true),
            Err(ERROR_INVALID_PARAMETER) => return Probe::Gone,
            Err(_) => match open(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
                Ok(h) => (h, false),
                Err(ERROR_INVALID_PARAMETER) => return Probe::Gone,
                Err(_) => return Probe::Unreadable,
            },
        };
    match (exit_state(handle.0, synchronize), handle_start(handle.0)) {
        (Exit::Exited, _) => Probe::Gone,
        (Exit::Running, Some(start)) => Probe::Alive(start),
        _ => Probe::Unreadable,
    }
}

pub(crate) fn terminate(pid: u32, start: u64) {
    let Ok(handle) = open(pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION) else {
        return;
    };
    if handle_start(handle.0) == Some(start) {
        unsafe {
            TerminateProcess(handle.0, 1);
        }
    }
}

pub(crate) fn parents() -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return map;
        }
        let snapshot = Owned(snapshot);
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.0, &mut entry) != 0;
        while more {
            map.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            more = Process32NextW(snapshot.0, &mut entry) != 0;
        }
    }
    map
}

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

const MOST_SUSPENDS: u32 = 127;
const OWN_SUSPEND: Duration = Duration::from_millis(1);
const KILLED_EXIT: u32 = 137;
#[cfg(target_arch = "x86_64")]
const CONTROL_REGISTERS: u32 = CONTEXT_CONTROL_AMD64;
#[cfg(target_arch = "aarch64")]
const CONTROL_REGISTERS: u32 = CONTEXT_CONTROL_ARM64;

#[repr(C, align(16))]
struct Registers(CONTEXT);

fn os_error(code: u32) -> ControlError {
    ControlError::Failed(std::io::Error::from_raw_os_error(code as i32).to_string())
}

fn open_started(pid: u32, start: u64, access: u32) -> Result<Owned, ControlError> {
    let handle =
        open(pid, access | PROCESS_QUERY_LIMITED_INFORMATION).map_err(|code| match code {
            ERROR_INVALID_PARAMETER => ControlError::Gone,
            code => os_error(code),
        })?;
    match handle_start(handle.0) {
        Some(now) if now == start => Ok(handle),
        Some(_) => Err(ControlError::Gone),
        None => Err(ControlError::Failed(format!(
            "the start time of process {pid} cannot be read"
        ))),
    }
}

fn checked(pid: u32, start: u64, status: i32) -> Result<(), ControlError> {
    if status >= 0 {
        return Ok(());
    }
    match probe(pid) {
        Probe::Alive(now) if now == start => {
            Err(ControlError::Failed(format!("NTSTATUS {status:#010x}")))
        }
        Probe::Unreadable => Err(ControlError::Failed(format!("NTSTATUS {status:#010x}"))),
        _ => Err(ControlError::Gone),
    }
}

fn threads(pid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let snapshot = Owned(snapshot);
        let mut entry: THREADENTRY32 = zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot.0, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                found.push(entry.th32ThreadID);
            }
            more = Thread32Next(snapshot.0, &mut entry) != 0;
        }
    }
    found
}

fn open_thread(id: u32, access: u32) -> Option<Owned> {
    let handle = unsafe { OpenThread(access, 0, id) };
    (!handle.is_null()).then_some(Owned(handle))
}

fn suspend_count(thread: u32) -> Option<u32> {
    let handle = open_thread(thread, THREAD_QUERY_LIMITED_INFORMATION)?;
    let mut count = 0u32;
    let status = unsafe {
        NtQueryInformationThread(
            handle.0,
            ThreadSuspendCount,
            std::ptr::addr_of_mut!(count).cast(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some(count)
}

fn suspend_counts(pid: u32) -> Vec<u32> {
    threads(pid).into_iter().filter_map(suspend_count).collect()
}

pub(crate) fn stopped(pid: u32) -> Option<bool> {
    let counts = suspend_counts(pid);
    let held = counts.iter().filter(|count| **count > 0).count();
    match held {
        _ if counts.is_empty() => None,
        0 => Some(false),
        held if held == counts.len() => Some(true),
        _ => None,
    }
}

fn wait_until_stopped(pid: u32) {
    for id in threads(pid) {
        if let Some(thread) = open_thread(id, THREAD_GET_CONTEXT) {
            unsafe {
                let mut registers: Registers = zeroed();
                registers.0.ContextFlags = CONTROL_REGISTERS;
                GetThreadContext(thread.0, &mut registers.0);
            }
        }
    }
}

pub(crate) fn suspend(pid: u32, start: u64) -> Result<(), ControlError> {
    let handle = open_started(pid, start, PROCESS_SUSPEND_RESUME)?;
    if stopped(pid) != Some(true) {
        checked(pid, start, unsafe { NtSuspendProcess(handle.0) })?;
    }
    wait_until_stopped(pid);
    Ok(())
}

pub(crate) fn resume(pid: u32, start: u64) -> Result<(), ControlError> {
    let handle = open_started(pid, start, PROCESS_SUSPEND_RESUME)?;
    if suspend_counts(pid).is_empty() {
        return checked(pid, start, unsafe { NtResumeProcess(handle.0) });
    }
    for _ in 0..MOST_SUSPENDS {
        let counts = suspend_counts(pid);
        if counts.iter().all(|count| *count == 0) {
            return Ok(());
        }
        if counts.contains(&0) {
            std::thread::sleep(OWN_SUSPEND);
            if suspend_counts(pid).iter().all(|count| *count == 0) {
                return Ok(());
            }
        }
        checked(pid, start, unsafe { NtResumeProcess(handle.0) })?;
    }
    match suspend_counts(pid).iter().all(|count| *count == 0) {
        true => Ok(()),
        false => Err(ControlError::Failed(format!(
            "threads of process {pid} stay suspended after {MOST_SUSPENDS} resumes"
        ))),
    }
}

pub(crate) fn kill(pid: u32, start: u64) -> Result<(), ControlError> {
    let handle = open_started(pid, start, PROCESS_TERMINATE)?;
    if unsafe { TerminateProcess(handle.0, KILLED_EXIT) } == 0 {
        let error = os_error(unsafe { GetLastError() });
        return match probe(pid) {
            Probe::Gone => Err(ControlError::Gone),
            _ => Err(error),
        };
    }
    Ok(())
}

pub(crate) fn exe(pid: u32) -> Option<PathBuf> {
    let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut name = vec![0u16; 32 * 1024];
    let mut len = name.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(handle.0, 0, name.as_mut_ptr(), &mut len) };
    (read != 0).then(|| std::ffi::OsString::from_wide(&name[..len as usize]).into())
}

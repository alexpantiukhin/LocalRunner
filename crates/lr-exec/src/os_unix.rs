use crate::boot::may_kill_left_group;
use crate::probe::Probe;
use crate::suspend::ControlError;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

#[cfg(target_os = "macos")]
pub(crate) fn boot_id() -> Option<String> {
    let mut id = [0u8; 64];
    let mut len = id.len();
    let read = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            id.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    let text = std::ffi::CStr::from_bytes_until_nul(&id)
        .ok()?
        .to_str()
        .ok()?;
    Some(text.to_string()).filter(|id| !id.is_empty())
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub(crate) fn boot_id() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn in_scope() -> bool {
    matches!(
        crate::containment(),
        crate::Containment::CgroupScope | crate::Containment::DelegatedCgroup
    )
}

#[cfg(not(target_os = "linux"))]
fn in_scope() -> bool {
    false
}

pub(crate) fn signal(pid: u32, start: u64, signal: libc::c_int) {
    if pid == 0 || pid > i32::MAX as u32 {
        return;
    }
    if probe(pid) == Probe::Alive(start) {
        unsafe {
            libc::kill(pid as libc::pid_t, signal);
        }
    }
}

pub(crate) fn kill_left_group(pgid: u32, start: u64) {
    if pgid <= 1 || pgid > i32::MAX as u32 || probe(pgid) != Probe::Gone {
        return;
    }
    if !may_kill_left_group(start, imp::boot(), in_scope) {
        return;
    }
    unsafe {
        libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    use super::Probe;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    struct Stat {
        state: char,
        ppid: u32,
        start_ticks: u64,
    }

    fn parse(text: &str) -> Option<Stat> {
        let rest = &text[text.rfind(')')? + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();
        Some(Stat {
            state: fields.first()?.chars().next()?,
            ppid: fields.get(1)?.parse().ok()?,
            start_ticks: fields.get(19)?.parse().ok()?,
        })
    }

    use crate::boot::{tag_of, Boot, TICK_BITS};

    pub(crate) fn boot() -> Boot {
        boot_tag().map_or(Boot::Unknown, Boot::Tag)
    }

    fn boot_tag() -> Option<u64> {
        static CACHE: OnceLock<Option<u64>> = OnceLock::new();
        *CACHE.get_or_init(|| {
            let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok();
            tag_of(id.as_deref())
        })
    }

    pub(crate) fn probe(pid: u32) -> Probe {
        if pid == 0 {
            return Probe::Unreadable;
        }
        let text = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Probe::Gone,
            Err(_) => return Probe::Unreadable,
        };
        let Some(stat) = parse(&text) else {
            return Probe::Unreadable;
        };
        if stat.state == 'Z' || stat.state == 'X' {
            return Probe::Gone;
        }
        Probe::Alive(
            (boot_tag().unwrap_or(0) << TICK_BITS) | (stat.start_ticks & ((1 << TICK_BITS) - 1)),
        )
    }

    pub(crate) fn parents() -> HashMap<u32, u32> {
        let mut map = HashMap::new();
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return map;
        };
        for entry in dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .as_deref()
                .and_then(parse)
            {
                map.insert(pid, stat.ppid);
            }
        }
        map
    }

    pub(crate) fn stopped(pid: u32) -> Option<bool> {
        let mut any = false;
        for task in std::fs::read_dir(format!("/proc/{pid}/task"))
            .ok()?
            .flatten()
        {
            let Ok(text) = std::fs::read_to_string(task.path().join("stat")) else {
                continue;
            };
            match parse(&text)?.state {
                'T' | 't' => any = true,
                'Z' | 'X' => {}
                _ => return Some(false),
            }
        }
        any.then_some(true)
    }

    pub(crate) fn exe(pid: u32) -> Option<PathBuf> {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        match path.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            Some(name) => Some(PathBuf::from(OsStr::from_bytes(name))),
            None => Some(path),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Probe;
    use std::collections::HashMap;
    use std::mem::{size_of, zeroed};
    use std::path::PathBuf;

    use crate::boot::Boot;

    const SSTOP: u32 = 4;
    const SZOMB: u32 = 5;

    pub(crate) fn boot() -> Boot {
        let mut at: libc::timeval = unsafe { zeroed() };
        let mut size = size_of::<libc::timeval>();
        let got = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                &mut at as *mut libc::timeval as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if got != 0 || size != size_of::<libc::timeval>() || at.tv_sec < 0 || at.tv_usec < 0 {
            return Boot::Unknown;
        }
        Boot::Since(at.tv_sec as u64 * 1_000_000 + at.tv_usec as u64)
    }

    fn info(pid: u32) -> Result<libc::proc_bsdinfo, Probe> {
        let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let got = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
                size,
            )
        };
        if got == size {
            return Ok(info);
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Err(Probe::Gone),
            _ => Err(Probe::Unreadable),
        }
    }

    pub(crate) fn probe(pid: u32) -> Probe {
        if pid == 0 || pid > i32::MAX as u32 {
            return Probe::Unreadable;
        }
        match info(pid) {
            Ok(info) if info.pbi_status == SZOMB => Probe::Gone,
            Ok(info) => Probe::Alive(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec),
            Err(probe) => probe,
        }
    }

    pub(crate) fn parents() -> HashMap<u32, u32> {
        let mut map = HashMap::new();
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return map;
        }
        let mut pids = vec![0 as libc::pid_t; count as usize * 2 + 64];
        let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
        let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut libc::c_void, bytes) };
        if got <= 0 {
            return map;
        }
        for &pid in pids.iter().take(got as usize) {
            if pid > 0 {
                if let Ok(info) = info(pid as u32) {
                    map.insert(pid as u32, info.pbi_ppid);
                }
            }
        }
        map
    }

    pub(crate) fn stopped(pid: u32) -> Option<bool> {
        info(pid).ok().map(|info| info.pbi_status == SSTOP)
    }

    pub(crate) fn exe(pid: u32) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let len = unsafe {
            libc::proc_pidpath(
                pid as libc::c_int,
                path.as_mut_ptr() as *mut libc::c_void,
                path.len() as u32,
            )
        };
        if len <= 0 {
            return None;
        }
        path.truncate(len as usize);
        Some(std::ffi::OsString::from_vec(path).into())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
mod imp {
    use super::Probe;
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub(crate) fn boot() -> crate::boot::Boot {
        crate::boot::Boot::Unknown
    }

    pub(crate) fn probe(_pid: u32) -> Probe {
        Probe::Unreadable
    }

    pub(crate) fn parents() -> HashMap<u32, u32> {
        HashMap::new()
    }

    pub(crate) fn stopped(_pid: u32) -> Option<bool> {
        None
    }

    pub(crate) fn exe(_pid: u32) -> Option<PathBuf> {
        None
    }
}

pub(crate) fn probe(pid: u32) -> Probe {
    imp::probe(pid)
}

pub(crate) fn parents() -> HashMap<u32, u32> {
    imp::parents()
}

const STOP_LIMIT: Duration = Duration::from_secs(1);

fn signalled(pid: u32, start: u64, signal: libc::c_int) -> Result<(), ControlError> {
    match probe(pid) {
        Probe::Alive(now) if now == start => {}
        Probe::Unreadable => {
            return Err(ControlError::Failed(format!(
                "the start time of process {pid} cannot be read"
            )))
        }
        _ => return Err(ControlError::Gone),
    }
    if unsafe { libc::kill(pid as libc::pid_t, signal) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Err(ControlError::Gone),
        _ => Err(ControlError::Failed(error.to_string())),
    }
}

fn not_stopped(pid: u32, resumed: Result<(), ControlError>) -> ControlError {
    match resumed {
        Err(ControlError::Gone) => ControlError::Gone,
        Err(e) => ControlError::MaybeSuspended(format!(
            "process {pid} may stay suspended: it did not stop within {} s and was not resumed: {e}",
            STOP_LIMIT.as_secs()
        )),
        Ok(()) => ControlError::Failed(format!(
            "process {pid} did not stop within {} s",
            STOP_LIMIT.as_secs()
        )),
    }
}

pub(crate) fn suspend(pid: u32, start: u64) -> Result<(), ControlError> {
    signalled(pid, start, libc::SIGSTOP)?;
    let since = Instant::now();
    loop {
        match probe(pid) {
            Probe::Alive(now) if now == start => {}
            Probe::Unreadable => {}
            _ => return Err(ControlError::Gone),
        }
        if stopped(pid) == Some(true) {
            return Ok(());
        }
        if since.elapsed() > STOP_LIMIT {
            return Err(not_stopped(pid, signalled(pid, start, libc::SIGCONT)));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) fn resume(pid: u32, start: u64) -> Result<(), ControlError> {
    signalled(pid, start, libc::SIGCONT)
}

pub(crate) fn kill(pid: u32, start: u64) -> Result<(), ControlError> {
    signalled(pid, start, libc::SIGKILL)
}

pub(crate) fn stopped(pid: u32) -> Option<bool> {
    imp::stopped(pid)
}

pub(crate) fn exe(pid: u32) -> Option<PathBuf> {
    imp::exe(pid)
}

#[cfg(test)]
mod tests {
    use super::{not_stopped, ControlError};

    #[test]
    fn a_stop_that_could_not_be_undone_is_told_apart() {
        let failed = |why: &str| ControlError::Failed(why.into());
        assert!(matches!(not_stopped(7, Ok(())), ControlError::Failed(_)));
        assert_eq!(not_stopped(7, Err(ControlError::Gone)), ControlError::Gone);
        assert!(matches!(
            not_stopped(7, Err(failed("denied"))),
            ControlError::MaybeSuspended(why) if why.contains("denied")
        ));
    }
}

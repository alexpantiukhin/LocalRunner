//! Facts about this machine the assembly passes to the roles: memory, cores, free disk,
//! elevation, container, and the installation's MachineId.

use lr_broker::policy::HostResources;
use lr_proto::RunnerEnvironment;
use std::path::Path;

/// File of the installation's MachineId in the state directory (spec 10.3).
pub const MACHINE_ID_FILE: &str = "machine-id";

/// Total memory in MB and logical cores of this host.
pub fn resources() -> HostResources {
    let cpu = std::thread::available_parallelism()
        .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
        .unwrap_or(1);
    HostResources {
        mem_mb: total_memory_mb().unwrap_or(0),
        cpu,
    }
}

#[cfg(windows)]
fn total_memory_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullTotalPhys / (1 << 20))
}

#[cfg(target_os = "linux")]
fn total_memory_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn total_memory_mb() -> Option<u64> {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (pages > 0 && size > 0).then(|| (pages as u64).saturating_mul(size as u64) / (1 << 20))
}

#[cfg(not(any(windows, unix)))]
fn total_memory_mb() -> Option<u64> {
    None
}

/// [`lr_abstractions::DiskSpace`] of this machine, by [`free_disk_mb`].
pub struct HostDiskSpace;

impl lr_abstractions::DiskSpace for HostDiskSpace {
    fn free_mb(&self, path: &Path) -> Option<u64> {
        free_disk_mb(path)
    }

    fn same_volume(&self, a: &Path, b: &Path) -> Option<bool> {
        Some(volume_id(a)? == volume_id(b)?)
    }
}

#[cfg(unix)]
fn volume_id(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let existing = path.ancestors().find(|p| p.exists())?;
    std::fs::metadata(existing).ok().map(|m| m.dev())
}

#[cfg(windows)]
fn volume_id(path: &Path) -> Option<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    };
    let existing = path.ancestors().find(|p| p.exists())?;
    let dir = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(existing)
        .ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(dir.as_raw_handle() as _, &mut info) };
    (ok != 0).then(|| u64::from(info.dwVolumeSerialNumber))
}

#[cfg(not(any(windows, unix)))]
fn volume_id(_path: &Path) -> Option<u64> {
    None
}

/// Free space in MB on the volume of `path` (the nearest existing ancestor).
pub fn free_disk_mb(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    free_bytes(existing).map(|b| b / (1 << 20))
}

#[cfg(windows)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(unix)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

#[cfg(not(any(windows, unix)))]
fn free_bytes(_: &Path) -> Option<u64> {
    None
}

/// The Windows verdict of [`is_elevated`]: `token` is the elevation flag of the process
/// token and `principal` the SID of the process user, each `None` when it could not be read.
/// Anything that cannot be determined counts as elevated (spec 3.12: the guarantee fails
/// closed), and `SYSTEM` (`S-1-5-18`) is elevated whatever its token says.
pub fn elevated_from(token: Option<bool>, principal: Option<&str>) -> bool {
    match (token, principal) {
        (Some(elevated), Some(sid)) => elevated || sid == "S-1-5-18",
        _ => true,
    }
}

/// Whether this process runs as root, an elevated administrator or `SYSTEM` (spec 3.12).
/// When the token cannot be read the answer is `true`: the guarantee fails closed.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return elevated_from(None, None);
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    unsafe { CloseHandle(token) };
    let flag = (ok != 0).then_some(elevation.TokenIsElevated != 0);
    let principal = lr_net::current_os_principal().ok();
    elevated_from(flag, principal.as_deref())
}

/// Whether this process runs as root, an elevated administrator or `SYSTEM` (spec 3.12).
#[cfg(unix)]
pub fn is_elevated() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// Whether this process runs as root, an elevated administrator or `SYSTEM` (spec 3.12).
#[cfg(not(any(windows, unix)))]
pub fn is_elevated() -> bool {
    elevated_from(None, None)
}

/// Whether the process runs inside a container (Docker, Podman), where alone
/// `[listen] address = "container"` is accepted (spec 10.4).
pub fn in_container() -> bool {
    in_container_at(
        cfg!(target_os = "linux"),
        &[Path::new("/.dockerenv"), Path::new("/run/.containerenv")],
    )
}

/// Whether a process on a system of the given kind sees one of the marker files that Docker and
/// Podman leave in a container; only Linux is told apart.
pub fn in_container_at(linux: bool, markers: &[&Path]) -> bool {
    linux && markers.iter().any(|marker| marker.exists())
}

/// The name of the operating system: the `PRETTY_NAME` of the release file on Linux, else the
/// system's own name (`windows`, `macos`).
pub fn os_name_from(system: &str, release: Option<&str>) -> String {
    if system == "linux" {
        let pretty = release.and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                .map(|value| {
                    value
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_string()
                })
                .filter(|value| !value.is_empty())
        });
        if let Some(name) = pretty {
            return name;
        }
    }
    system.to_string()
}

/// [`os_name_from`] for this machine.
pub fn os_name() -> String {
    let release = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .ok();
    os_name_from(std::env::consts::OS, release.as_deref())
}

/// Where this process runs, as a runner reports it to its broker.
pub fn environment() -> RunnerEnvironment {
    if in_container() {
        RunnerEnvironment::Container
    } else {
        RunnerEnvironment::Host
    }
}

/// The installation's MachineId: read from `machine-id` in `root`, created on first use.
pub fn machine_id(root: &Path) -> Result<String, String> {
    let path = root.join(MACHINE_ID_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = text.trim().to_string();
        if !id.is_empty() {
            return Ok(id);
        }
    }
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| format!("no randomness for machine-id: {e}"))?;
    let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    crate::init::ensure_state_dir(root)?;
    std::fs::write(&path, &id).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(id)
}

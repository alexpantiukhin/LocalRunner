#[cfg(unix)]
use crate::os_unix as os;
#[cfg(windows)]
use crate::os_windows as os;
use lr_abstractions::{Liveness, ProcessInspector};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Alive(u64),
    Gone,
    Unreadable,
}

pub(crate) fn probe(pid: u32) -> Probe {
    os::probe(pid)
}

/// An identifier of the current boot of this machine; `None` when the system gives none.
pub fn boot_id() -> Option<String> {
    os::boot_id()
}

/// The start fingerprint of a running process; `None` when the process is gone or its start
/// cannot be read. It is an opaque value, compared only for equality with another value from
/// this function on the same machine, and stable across processes and calls:
///
/// - Windows: creation time from `GetProcessTimes` (100 ns units since 1601);
/// - Linux: `starttime` of `/proc/<pid>/stat` in raw clock ticks since boot (low 40 bits) tagged
///   with a hash of `/proc/sys/kernel/random/boot_id` (high 24 bits), so a value from an
///   earlier boot never matches; no wall-clock conversion, which would drift with `btime`;
/// - macOS: start time from `proc_pidinfo` in µs since the epoch.
///
/// The CLI records it for the submitting process and the runner for its services, so a reused
/// pid is never mistaken for the original process (spec 7.3).
pub fn process_start(pid: u32) -> Option<u64> {
    match probe(pid) {
        Probe::Alive(start) => Some(start),
        _ => None,
    }
}

pub(crate) fn descendants(roots: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, parent) in os::parents() {
        if pid != parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut seen: HashSet<u32> = roots.iter().map(|(pid, _)| *pid).collect();
    let mut queue: Vec<(u32, u64)> = roots.to_vec();
    let mut found = Vec::new();
    while let Some((parent, parent_start)) = queue.pop() {
        for &child in children.get(&parent).into_iter().flatten() {
            if !seen.insert(child) {
                continue;
            }
            if let Probe::Alive(start) = probe(child) {
                if start >= parent_start {
                    found.push((child, start));
                    queue.push((child, start));
                }
            }
        }
    }
    found
}

/// Kills the running descendants of the process `pid`, found by parent links, and not `pid` itself:
/// the caller ends it afterwards and reaps it only then, so that its pid cannot be reused
/// meanwhile. The walk is repeated until it finds nothing new. A descendant whose parent had
/// already ended is not found.
pub fn kill_descendants(pid: u32) {
    let Some(start) = process_start(pid) else {
        return;
    };
    let mut known = vec![(pid, start)];
    loop {
        let found: Vec<(u32, u64)> = descendants(&known)
            .into_iter()
            .filter(|found| !known.contains(found))
            .collect();
        if found.is_empty() {
            return;
        }
        for &(pid, start) in &found {
            #[cfg(unix)]
            os::signal(pid, start, libc::SIGKILL);
            #[cfg(windows)]
            os::terminate(pid, start);
        }
        known.extend(found);
    }
}

/// [`ProcessInspector`] of this machine, by pid and start fingerprint ([`process_start`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct OsProcessInspector;

impl ProcessInspector for OsProcessInspector {
    fn liveness(&self, pid: u32, start: u64) -> Liveness {
        if pid == 0 {
            return Liveness::Unknown;
        }
        match probe(pid) {
            Probe::Alive(s) if s == start => Liveness::Alive,
            Probe::Alive(_) | Probe::Gone => Liveness::Dead,
            Probe::Unreadable => Liveness::Unknown,
        }
    }
}

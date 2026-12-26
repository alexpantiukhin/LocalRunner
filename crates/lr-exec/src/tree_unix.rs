use crate::cpu::CpuCount;
use crate::guard::Reaped;
use crate::limits::{MemoryEvidence, MemoryHold};
use crate::mem_unix::rss_bytes;
use crate::os_unix::signal;
use crate::probe::{descendants, probe, Probe};
#[cfg(target_os = "linux")]
use crate::scope_linux::Scope;
use lr_abstractions::{Enforce, ResourceLimits};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::sync::Mutex;
use tokio::process::{Child, Command};

#[cfg(not(target_os = "linux"))]
struct Scope;

#[cfg(not(target_os = "linux"))]
type Wrapped = (Command, Vec<(OsString, OsString)>, Scope);

#[cfg(not(target_os = "linux"))]
impl Scope {
    fn wrap(_: &str, _: &[&str], _: &ResourceLimits) -> Option<Wrapped> {
        None
    }

    fn pids(&self) -> Option<Vec<u32>> {
        None
    }

    fn cpu_capped(&self) -> bool {
        false
    }

    fn throttled_periods(&self) -> Option<u64> {
        None
    }

    fn memory_hold(&self) -> MemoryHold {
        MemoryHold::Unheld
    }

    fn of_pid(_: u32) -> Option<Scope> {
        None
    }

    fn signal(&self, _: libc::c_int) {}

    fn is_empty(&self) -> Option<bool> {
        None
    }

    fn follow_memory(&self) {}

    fn refresh_memory(&self) {}

    fn memory_evidence(&self) -> MemoryEvidence {
        MemoryEvidence::default()
    }
}

pub(crate) struct Placement(Option<Scope>);

pub(crate) struct Tree {
    scope: Option<Scope>,
    pgid: i32,
    root: u32,
    start: Option<u64>,
    group_gone: Reaped,
    known: Mutex<HashMap<u32, u64>>,
    owned: bool,
}

impl Tree {
    pub(crate) fn shell(
        command: &str,
        job_vars: &[&str],
        limits: &ResourceLimits,
    ) -> (Command, Vec<(OsString, OsString)>, Placement) {
        if let Some((cmd, extra, scope)) = Scope::wrap(command, job_vars, limits) {
            return (cmd, extra, Placement(Some(scope)));
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(command);
        (cmd, Vec::new(), Placement(None))
    }

    pub(crate) fn prepare(cmd: &mut Command, limits: &ResourceLimits, placement: &Placement) {
        cmd.process_group(0);
        let capped = placement.0.as_ref().is_some_and(|s| s.cpu_capped());
        if limits.cpu_millis.is_some() && limits.mode != Enforce::Off && !capped {
            unsafe {
                cmd.pre_exec(|| {
                    libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
                    Ok(())
                });
            }
        }
    }

    pub(crate) fn attach(
        child: &Child,
        placement: Placement,
        limits: &ResourceLimits,
    ) -> io::Result<Tree> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("process already exited"))?;
        let start = match probe(pid) {
            Probe::Alive(start) => Some(start),
            _ => None,
        };
        let mut tree = Tree::new(pid, start, true, true);
        tree.scope = placement.0;
        if matches!(limits.mode, Enforce::Kill | Enforce::Limit) && limits.mem_mb.is_some() {
            if let Some(scope) = &tree.scope {
                scope.follow_memory();
            }
        }
        Ok(tree)
    }

    pub(crate) fn adopt(pid: u32, start: u64) -> Tree {
        let leader = pid <= i32::MAX as u32
            && unsafe { libc::getpgid(pid as libc::pid_t) } == pid as libc::pid_t;
        let mut tree = Tree::new(pid, Some(start), leader, false);
        tree.scope = Scope::of_pid(pid);
        tree
    }

    fn new(pid: u32, start: Option<u64>, leader: bool, owned: bool) -> Tree {
        let group_gone = Reaped::default();
        if !leader {
            group_gone.mark();
        }
        let known = start.map(|s| (pid, s)).into_iter().collect();
        Tree {
            scope: None,
            pgid: if leader { pid as i32 } else { 0 },
            root: pid,
            start,
            group_gone,
            known: Mutex::new(known),
            owned,
        }
    }

    pub(crate) fn start(&self) -> Option<u64> {
        self.start
    }

    pub(crate) fn observe(&self) {
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        let mut roots: Vec<(u32, u64)> = known.iter().map(|(p, s)| (*p, *s)).collect();
        if let Some(start) = self.start {
            roots.push((self.root, start));
        }
        for (pid, start) in descendants(&roots) {
            known.insert(pid, start);
        }
    }

    pub(crate) fn memory_mb(&self) -> Option<u64> {
        let pids = match self.scope.as_ref().and_then(|s| s.pids()) {
            Some(pids) => pids,
            None => {
                self.observe();
                let known = self.known.lock().unwrap_or_else(|e| e.into_inner());
                known.keys().copied().collect()
            }
        };
        Some(crate::limits::mb_of(rss_bytes(&pids)))
    }

    pub(crate) fn cpu_count(&self) -> Option<CpuCount> {
        self.scope
            .as_ref()?
            .throttled_periods()
            .map(CpuCount::Throttled)
    }

    pub(crate) fn refresh_memory_evidence(&self) {
        if let Some(scope) = &self.scope {
            scope.refresh_memory();
        }
    }

    pub(crate) fn memory_hold(&self) -> MemoryHold {
        self.scope
            .as_ref()
            .map_or(MemoryHold::Unheld, |s| s.memory_hold())
    }

    pub(crate) fn memory_evidence(&self) -> MemoryEvidence {
        self.scope
            .as_ref()
            .map_or_else(MemoryEvidence::default, |s| s.memory_evidence())
    }

    fn signal_all(&self, sig: libc::c_int) {
        self.observe();
        if let Some(scope) = &self.scope {
            scope.signal(sig);
        }
        if self.pgid > 0 {
            self.group_gone.run_if_alive(|| unsafe {
                libc::killpg(self.pgid, sig);
            });
        }
        let known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        for (pid, start) in known.iter() {
            signal(*pid, *start, sig);
        }
    }

    pub(crate) fn soft_stop(&self) -> bool {
        self.signal_all(libc::SIGTERM);
        true
    }

    pub(crate) fn kill(&self) {
        self.signal_all(libc::SIGKILL);
    }

    pub(crate) fn is_empty(&self) -> bool {
        if !self.group_gone.is_marked() {
            let gone = self.pgid <= 0
                || unsafe {
                    libc::killpg(self.pgid, 0) == -1
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                };
            if gone {
                self.group_gone.mark();
            }
        }
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        known.retain(|pid, start| probe(*pid) == Probe::Alive(*start));
        let scope_empty = self
            .scope
            .as_ref()
            .map_or(Some(true), |s| s.is_empty())
            .unwrap_or(false);
        scope_empty && (self.group_gone.is_marked() || !self.owned) && known.is_empty()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

use crate::probe::{probe, Probe};
use crate::spawn::{spawn_service, Launch, Tree};
use async_trait::async_trait;
use lr_abstractions::{
    Clock, JobOutcome, JobOutput, JobSpec, ProcessError, ProcessRef, ProcessRunner, ResourceLimits,
    SpawnSpec, StopSignal,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Child;
use tokio::sync::watch;
use tokio::time::Instant;

const POLL: Duration = Duration::from_millis(20);
const KILL_LIMIT: Duration = Duration::from_secs(10);

struct Service {
    child: Child,
    tree: Tree,
}

/// The real [`ProcessRunner`]: runs job steps and runner services as OS processes, each in
/// its own process container, and kills whole trees (spec 6, 7.3, 3.11).
///
/// Every command runs through the platform shell (`%ComSpec% /D /S /C` on Windows,
/// `/bin/sh -c` elsewhere) in the job directory with exactly the environment of the spec plus
/// the secrets of that step; nothing else of the runner environment is inherited (spec 3.13),
/// except on Windows `SystemRoot`, `windir`, `ComSpec`, `PATHEXT` and `PROCESSOR_ARCHITECTURE`,
/// without which the OS or the tools of a job do not work (spec 13.4).
///
/// Containers: Windows puts the process, created suspended, into a Job Object that kills
/// every descendant, detached ones included (full guarantee). Unix starts a new process group
/// and also tracks descendants by walking parent links (`/proc` on Linux, `proc_pidinfo` on
/// macOS), so children that leave the group are killed while they were seen (best effort).
///
/// On Linux with cgroup v2 and a user manager the tree is put into its own transient scope
/// (`systemd-run --user --scope`, the full guarantee of spec 6 and 10) and killed through it;
/// without it a child that detaches (`setsid`, double fork) and loses its parent between two
/// scans (100 ms) escapes the kill.
///
/// After a crash of the runner, [`ProcessRunner::kill_tree`] on a recorded root that is gone
/// also kills the process group it left behind, but only when its start fingerprint belongs to
/// the current boot of the OS (Linux: the boot tag of the fingerprint; macOS: started after
/// `kern.boottime`) and the tree did not live in a cgroup scope. [`ProcessRunner::sweep_orphans`]
/// kills the scopes of runner processes that are gone (Linux); the scopes of a runner that ran
/// in this very process (a restart inside a living `up`) are not swept, so a descendant that
/// left the process group there survives.
///
/// Stops: a step timeout kills the tree at once without a soft signal; a
/// [`lr_abstractions::Stop::Cancel`] sends Ctrl+Break to the process group on Windows or
/// SIGTERM to the group and the tracked descendants elsewhere, then kills the tree after
/// `cancel_grace` on the runner clock. On Windows Ctrl+Break is sent once more 500 ms later when
/// the tree is still alive, since a process being created at the first one misses it. A cancelled
/// step's output ends with a [`crate::cancel_line`] carrying the reason of the stop request.
///
/// Ctrl+Break reaches a step only through the console the runner shares with it, so the
/// process hosting the runner (the daemon, the Windows service host) must allocate a hidden
/// console. Without one, steps get a hidden console of their own, the soft signal cannot be
/// delivered, and the step output says so with a line starting with
/// [`crate::SOFT_STOP_NOT_DELIVERED`]; a tree still alive is killed after the grace.
///
/// A step ends only when its tree is empty, or 10 s after the kill when a process refuses to
/// die (for example in uninterruptible sleep); leftover descendants of a step that exited by
/// itself are killed too. Output after a stop or timeout is passed on for at most one second,
/// so a blocked consumer cannot delay the result. Dropping a running `run_job` future kills
/// its tree. Services that exited by themselves are dropped from the registry.
pub struct ExecRunner {
    clock: Arc<dyn Clock>,
    services: Mutex<HashMap<ProcessRef, Service>>,
    output_waits: watch::Sender<u64>,
}

impl ExecRunner {
    /// A runner timing steps, grace and timestamps on `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> ExecRunner {
        ExecRunner {
            clock,
            services: Mutex::new(HashMap::new()),
            output_waits: watch::Sender::new(0),
        }
    }

    /// How many times a step's output reader of this runner found the output buffer full and
    /// had to wait for the consumer (backpressure), updated before each such wait.
    pub fn output_waits(&self) -> watch::Receiver<u64> {
        self.output_waits.subscribe()
    }

    fn take_service(&self, process: &ProcessRef) -> Option<Service> {
        self.sweep();
        self.services
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(process)
    }

    fn sweep(&self) {
        self.services
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, s| !(matches!(s.child.try_wait(), Ok(Some(_))) && s.tree.is_empty()));
    }

    /// Number of services started by [`ProcessRunner::spawn`] that still run; services whose
    /// whole tree has exited are dropped from the registry first.
    pub fn service_count(&self) -> usize {
        self.sweep();
        self.services
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

async fn wait_empty(tree: &Tree, mut child: Option<&mut Child>) {
    let until = Instant::now() + KILL_LIMIT;
    tree.kill();
    loop {
        if let Some(child) = child.as_mut() {
            let _ = child.try_wait();
        }
        if tree.is_empty() || Instant::now() >= until {
            break;
        }
        tokio::time::sleep(POLL).await;
        tree.kill();
    }
}

#[cfg(windows)]
async fn kill_unmanaged(pid: u32, start: u64) {
    use crate::os_windows::terminate;
    use crate::probe::descendants;
    let until = Instant::now() + KILL_LIMIT;
    let mut tree = descendants(&[(pid, start)]);
    terminate(pid, start);
    while !tree.is_empty() && Instant::now() < until {
        for (child, child_start) in &tree {
            terminate(*child, *child_start);
        }
        let mut next = descendants(&tree);
        next.extend(
            tree.iter()
                .filter(|(p, s)| probe(*p) == Probe::Alive(*s))
                .copied(),
        );
        tree = next;
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(unix)]
async fn kill_unmanaged(pid: u32, start: u64) {
    wait_empty(&Tree::adopt(pid, start), None).await;
}

#[async_trait]
impl ProcessRunner for ExecRunner {
    fn boot_id(&self) -> Option<String> {
        crate::probe::boot_id()
    }

    async fn run_job(&self, spec: JobSpec, output: &dyn JobOutput, stop: StopSignal) -> JobOutcome {
        crate::job::run_job(&spec, self.clock.as_ref(), &self.output_waits, output, stop).await
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<ProcessRef, ProcessError> {
        let no_limits = ResourceLimits::default();
        let launch = Launch {
            command: &spec.command,
            cwd: &spec.cwd,
            env: &spec.env,
            secrets: &spec.secrets,
            limits: &no_limits,
        };
        let (mut child, tree) =
            spawn_service(&launch).map_err(|e| ProcessError::Spawn(e.to_string()))?;
        let pid = child
            .id()
            .ok_or_else(|| ProcessError::Spawn("process exited at once".to_string()))?;
        let process = ProcessRef {
            pid,
            start: tree.start(),
        };
        if process.start.is_none() {
            wait_empty(&tree, Some(&mut child)).await;
            return Err(ProcessError::Unverifiable(pid));
        }
        self.sweep();
        self.services
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(process.clone(), Service { child, tree });
        Ok(process)
    }

    async fn kill_tree(&self, process: &ProcessRef) -> Result<(), ProcessError> {
        let start = process
            .start
            .ok_or(ProcessError::Unverifiable(process.pid))?;
        if let Some(mut service) = self.take_service(process) {
            wait_empty(&service.tree, Some(&mut service.child)).await;
            let _ = tokio::time::timeout(KILL_LIMIT, service.child.wait()).await;
            return Ok(());
        }
        match probe(process.pid) {
            Probe::Alive(s) if s == start => kill_unmanaged(process.pid, start).await,
            Probe::Unreadable => return Err(ProcessError::Unverifiable(process.pid)),
            #[cfg(unix)]
            Probe::Gone => crate::os_unix::kill_left_group(process.pid, start),
            _ => {}
        }
        Ok(())
    }

    async fn sweep_orphans(&self) {
        #[cfg(target_os = "linux")]
        let _ = tokio::task::spawn_blocking(crate::scope_linux::sweep_orphans).await;
    }
}

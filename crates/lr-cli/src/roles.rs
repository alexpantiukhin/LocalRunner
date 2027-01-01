//! Starting the roles of this machine in this process (`hub run`, `broker run`, `runner run`):
//! each start builds the role through [`crate::build`] and spawns it.

use crate::broker_admin::TlsListening;
use crate::paths::Layout;
use crate::run_mark::{self, Marked, RunMark};
use crate::runner_config::{instance_names, RunnerConfig};
use crate::{admin, build, control};
use lr_abstractions::{Clock, Level, Listener, LogSink, Record, Role};
use lr_broker::{BusEvent, BusEvents};
use lr_exec::SystemClock;
use lr_hub::reaper::Timing;
use lr_net::IpcListener;
use lr_obs::{Logger, Metrics};
use lr_runner::AgentExit;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Notify};
use tokio::task::{AbortHandle, JoinHandle};

/// A role running in this process.
pub struct Running {
    tasks: Vec<JoinHandle<()>>,
    /// The broker's admin channel: never aborted, it ends once its listener closes and its
    /// replies in flight are sent.
    admin: Option<JoinHandle<()>>,
    loggers: Vec<Arc<Logger>>,
    tls: Option<Arc<TlsListening>>,
    /// Names of the started runners (empty for hub and broker).
    pub runners: Vec<String>,
    exits: Vec<JoinHandle<AgentExit>>,
    agents: Vec<lr_runner::AgentControl>,
    stop_signal: Option<Arc<Notify>>,
    listeners: Vec<Arc<IpcListener>>,
    events: Option<BusEvents>,
    graceful: bool,
    released: Vec<build::Released>,
    role: Role,
    marks: Vec<PathBuf>,
    /// Set when a hub or broker ends because a command asked it to.
    asked: Arc<AtomicBool>,
}

/// Where the roles of a [`Running`] write why they stop.
#[derive(Clone)]
pub struct StopLog {
    role: Role,
    loggers: Vec<Arc<Logger>>,
}

impl StopLog {
    /// Writes `line` to the log of each role, at once.
    pub fn note(&self, line: &str) {
        for logger in &self.loggers {
            record(logger, self.role, Level::Info, line);
            logger.flush();
        }
    }
}

fn record(logger: &Logger, role: Role, level: Level, line: &str) {
    logger.write(&Record::new(SystemClock.now(), level, role, "stop", line));
}

/// Says in the role's log when its previous run ended unexpectedly, then marks it as running.
fn mark(layout: &Layout, marked: Marked, role: Role, logger: &Logger) -> Option<PathBuf> {
    let boot = lr_exec::boot_id();
    let ended = run_mark::unexpected(
        layout,
        &marked,
        &lr_exec::OsProcessInspector,
        boot.as_deref(),
    );
    if let Some(line) = ended {
        record(logger, role, Level::Warn, &line);
    }
    match run_mark::write(
        layout,
        &marked,
        &RunMark::of_this_process(SystemClock.now()),
    ) {
        Ok(path) => Some(path),
        Err(why) => {
            record(logger, role, Level::Warn, &why);
            None
        }
    }
}

/// The runners of a [`Running`], kept apart from it for when its process is asked to stop.
pub struct StopRequest {
    agents: Vec<lr_runner::AgentControl>,
    tasks: Vec<AbortHandle>,
}

impl StopRequest {
    /// Has each runner note the request, so that its next start names it as the cause of a job
    /// that did not end, and ends the runners.
    pub async fn received(self) {
        for agent in &self.agents {
            agent.note_stop_request().await;
        }
        for task in self.tasks {
            task.abort();
        }
    }
}

impl Running {
    /// What to do when the process of these roles is asked to stop.
    pub fn stop_request(&mut self) -> StopRequest {
        StopRequest {
            agents: std::mem::take(&mut self.agents),
            tasks: self.exits.iter().map(JoinHandle::abort_handle).collect(),
        }
    }

    /// The log of these roles for the cause of their stop, to take before waiting on them.
    pub fn stop_log(&self) -> StopLog {
        StopLog {
            role: self.role,
            loggers: self.loggers.clone(),
        }
    }

    /// Subscribes to the broker's bus events (an order queued, a runner online after its hello)
    /// from now on, for callers that wait on what the broker did: subscribe before the action.
    /// `None` for a hub or runners.
    pub fn broker_events(&self) -> Option<broadcast::Receiver<BusEvent>> {
        self.events.as_ref().map(BusEvents::subscribe)
    }

    /// The broker's bound network addresses, empty while it does not listen.
    pub fn network_addresses(&self) -> Vec<SocketAddr> {
        self.tls.as_ref().map(|t| t.bound()).unwrap_or_default()
    }

    /// The metric registries of the started roles, one per logger.
    pub fn metrics(&self) -> Vec<Arc<Metrics>> {
        self.loggers.iter().map(|l| l.metrics()).collect()
    }

    /// The kinds of the log sinks of the started roles.
    pub fn sink_kinds(&self) -> Vec<lr_obs::queue::SinkKind> {
        self.loggers.iter().flat_map(|l| l.sink_kinds()).collect()
    }

    /// Waits until the role ends on its own (a runner after `down`, a refused key, a hub or
    /// broker told to stop by `down`).
    pub async fn wait(mut self) -> Vec<AgentExit> {
        let mut out = Vec::new();
        let mut panicked = false;
        for e in std::mem::take(&mut self.exits) {
            match e.await {
                Ok(exit) => out.push(exit),
                Err(e) => panicked |= e.is_panic(),
            }
        }
        if out.is_empty() {
            let tasks = self.tasks.iter_mut().chain(self.admin.iter_mut());
            let all = async {
                for t in tasks {
                    panicked |= t.await.is_err_and(|e| e.is_panic());
                }
            };
            match self.stop_signal.clone() {
                Some(stop) => tokio::select! {
                    biased;
                    _ = stop.notified() => self.asked.store(true, Ordering::SeqCst),
                    _ = all => {}
                },
                None => all.await,
            }
        }
        let by_itself = self.role != Role::Runner && !self.asked.load(Ordering::SeqCst);
        if panicked || by_itself {
            self.marks.clear();
        }
        let admin = self.admin.take();
        self.stop();
        if let Some(admin) = admin.filter(|a| !a.is_finished()) {
            let _ = admin.await;
        }
        out
    }

    /// Ends the tasks of a hub or broker without a panic and without a request to stop: a test
    /// seam for a role that ends by itself.
    pub fn end_unasked(&self) {
        for t in &self.tasks {
            t.abort();
        }
        for l in &self.listeners {
            l.close();
        }
    }

    /// Stops the role at once and flushes its diagnostics.
    pub fn stop(mut self) {
        self.halt();
    }

    /// Stops the role like [`Running::stop`] and waits until its own tasks have ended and the
    /// database of a hub or broker is closed; for callers that reuse the role's state or
    /// addresses next.
    pub async fn stopped(mut self) {
        let tasks = std::mem::take(&mut self.tasks);
        let exits = std::mem::take(&mut self.exits);
        let listeners = std::mem::take(&mut self.listeners);
        if self.graceful {
            for l in &listeners {
                l.close();
            }
        } else {
            for t in &tasks {
                t.abort();
            }
        }
        for e in &exits {
            e.abort();
        }
        self.halt();
        for l in &listeners {
            l.closed().await;
        }
        for t in tasks.into_iter().chain(self.admin.take()) {
            let _ = t.await;
        }
        if let Some(tls) = self.tls.take() {
            tls.close();
            tls.closed().await;
        }
        for e in exits {
            let _ = e.await;
        }
        for released in std::mem::take(&mut self.released) {
            released.await;
        }
    }

    /// Writes out the diagnostics the role's loggers hold so far.
    pub fn flush(&self) {
        for l in &self.loggers {
            l.flush();
        }
    }

    fn halt(&mut self) {
        for path in self.marks.drain(..) {
            run_mark::remove(&path, std::process::id());
        }
        for t in self.tasks.drain(..) {
            t.abort();
        }
        for e in self.exits.drain(..) {
            e.abort();
        }
        for l in self.listeners.drain(..) {
            l.close();
        }
        if let Some(tls) = &self.tls {
            tls.close();
        }
        for l in self.loggers.drain(..) {
            l.shutdown();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Starts the broker with its admin channel.
pub async fn start_broker(layout: &Layout, foreground: bool) -> Result<Running, String> {
    let parts = build::broker(layout, foreground).await?;
    let marks = mark(layout, Marked::Broker, Role::Broker, &parts.logger);
    let events = parts.broker.events();
    let broker_task = tokio::spawn(parts.broker.run());
    let listeners = vec![parts.admin_ipc.clone(), parts.admin.ipc.clone()];
    let admin_ipc: Arc<dyn Listener> = parts.admin_ipc;
    let stop = parts.admin.stop.clone();
    let clock = parts.admin.clock.clone();
    let admin_task = tokio::spawn(admin::serve(admin_ipc, parts.admin, clock));
    Ok(Running {
        tasks: vec![broker_task],
        admin: Some(admin_task),
        loggers: vec![parts.logger],
        tls: Some(parts.tls),
        runners: Vec::new(),
        exits: Vec::new(),
        agents: Vec::new(),
        stop_signal: Some(stop),
        listeners,
        events: Some(events),
        graceful: false,
        released: vec![parts.released],
        role: Role::Broker,
        marks: marks.into_iter().collect(),
        asked: Default::default(),
    })
}

/// Starts the hub of the current OS user.
pub async fn start_hub(layout: &Layout, foreground: bool) -> Result<Running, String> {
    start_hub_timed(layout, foreground, Timing::default()).await
}

/// [`start_hub`] with the dead-submitter rule on the given schedule: a test seam, the hub of a
/// machine always runs on [`Timing::default`].
pub async fn start_hub_timed(
    layout: &Layout,
    foreground: bool,
    timing: Timing,
) -> Result<Running, String> {
    let parts = build::hub(layout, foreground).await?;
    let marks = mark(layout, Marked::Hub, Role::Hub, &parts.logger);
    let asked = Arc::new(AtomicBool::new(false));
    let hub = parts.hub.with_reaper_timing(timing);
    let task = tokio::spawn(hub.with_stop_flag(asked.clone()).run());
    Ok(Running {
        tasks: vec![task],
        admin: None,
        loggers: vec![parts.logger],
        tls: None,
        runners: Vec::new(),
        exits: Vec::new(),
        agents: Vec::new(),
        stop_signal: None,
        listeners: vec![parts.ipc],
        events: None,
        graceful: true,
        released: vec![parts.released],
        role: Role::Hub,
        marks: marks.into_iter().collect(),
        asked,
    })
}

/// The base name of the runners to start: `name`, else the only runner of the installation,
/// else `name` of the `runner.toml` template, else the host name.
pub fn runner_base_name(layout: &Layout, name: Option<&str>, config: Option<&Path>) -> String {
    if let Some(n) = name {
        return n.to_string();
    }
    let existing = layout.runner_names();
    if let [only] = existing.as_slice() {
        return only.clone();
    }
    let host = crate::facts::host_name();
    let template = config
        .map(Path::to_path_buf)
        .or_else(|| Some(layout.config_file("runner.toml")).filter(|p| p.exists()));
    template
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| {
            RunnerConfig::parse(
                &t,
                None,
                &host,
                layout.root.clone(),
                crate::host::resources(),
            )
            .ok()
        })
        .map_or(host, |c| c.settings.name)
}

/// Starts `count` runners named from `name` (see [`runner_base_name`] and
/// [`instance_names`]), each with its own state directory and control channel. A runner
/// running as root or administrator without `allow_elevated` is refused.
pub async fn start_runners(
    layout: &Layout,
    name: Option<&str>,
    count: u32,
    config: Option<&Path>,
    foreground: bool,
) -> Result<Running, String> {
    if layout.job_root.is_some() && count != 1 {
        return Err("--job-root serves one runner: use --count 1".into());
    }
    let base = runner_base_name(layout, name, config);
    let mut running = Running {
        tasks: Vec::new(),
        admin: None,
        loggers: Vec::new(),
        tls: None,
        runners: Vec::new(),
        exits: Vec::new(),
        agents: Vec::new(),
        stop_signal: None,
        listeners: Vec::new(),
        events: None,
        graceful: false,
        released: Vec::new(),
        role: Role::Runner,
        marks: Vec::new(),
        asked: Default::default(),
    };
    for n in instance_names(&base, count)? {
        let parts = build::runner(layout, &n, config, foreground).await?;
        for p in &parts.problems {
            eprintln!("runner {n}: {p}");
        }
        let control = parts.agent.control();
        if let Some(lock) = crate::upgrade_lock::blocking_here(layout) {
            eprintln!(
                "runner {n}: {}: starting in drain, it leaves once idle",
                crate::upgrade_lock::describe(&lock)
            );
            control.drain(lr_proto::DrainReason::Lock).await;
        }
        running.listeners.push(parts.control.clone());
        let listener: Arc<dyn Listener> = parts.control;
        let reload = build::logging_reloader(layout, &parts.logger);
        running.tasks.push(tokio::spawn(control::serve(
            listener,
            control,
            reload,
            parts.reload.clone(),
            parts.logger.clone(),
        )));
        running.agents.push(parts.agent.control());
        running.exits.push(tokio::spawn(parts.agent.run()));
        running.marks.extend(mark(
            layout,
            Marked::Runner(n.clone()),
            Role::Runner,
            &parts.logger,
        ));
        running.loggers.push(parts.logger);
        running.runners.push(n);
    }
    Ok(running)
}

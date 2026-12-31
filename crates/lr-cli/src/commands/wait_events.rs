//! The lines `wait` prints to standard error while an order is queued or running: the reason
//! it waits and one line per change, taken from the event stream of the hub, so a monitor or an
//! agent sees progress without polling `status`.

use super::jobs::hub;
use super::read_cmd::explain;
use crate::paths::Layout;
use lr_core::{JobId, StepState};
use lr_proto::{CliReply, CliRequest, QueueEvent, ReasonCode, RejectReason};
use std::io::Write;

/// The line for `event` when it concerns `job`: it started, a step started, it finished. A broker
/// that gives a waiting order back to be placed at another broker ends its own record with the
/// reason `Moved`: that is no result of the order, so it says `moved`, not `finished`.
pub fn event_line(event: &QueueEvent, job: &JobId) -> Option<String> {
    match event {
        QueueEvent::JobStarted { job: j, runner } if j == job => {
            Some(format!("running on runner {runner}"))
        }
        QueueEvent::StepChanged { job: j, step }
            if j == job && step.state == StepState::Running =>
        {
            Some(format!("step {}", step.name))
        }
        QueueEvent::JobFinished {
            job: j,
            reason: Some(ReasonCode::Moved),
            ..
        } if j == job => Some("moved: a broker gave the order back, it starts at another broker".into()),
        QueueEvent::JobFinished {
            job: j,
            reason: Some(ReasonCode::Rejected(RejectReason::RunnerOffline)),
            ..
        } if j == job => Some(
            "returned: the runners that suit the order stayed offline or had not reported their secrets for an hour, the hub looks for another broker or refuses it"
                .into(),
        ),
        QueueEvent::JobFinished { job: j, state, .. } if j == job => {
            Some(format!("finished: {}", format!("{state:?}").to_lowercase()))
        }
        _ => None,
    }
}

/// Whether `event` can change why a waiting order waits: another order started or finished, a
/// runner came or went.
pub fn needs_reexplain(event: &QueueEvent) -> bool {
    matches!(
        event,
        QueueEvent::JobStarted { .. }
            | QueueEvent::JobFinished { .. }
            | QueueEvent::RunnerOnline { .. }
            | QueueEvent::RunnerOffline { .. }
            | QueueEvent::RunnerChanged { .. }
    )
}

/// Where the order ran, as far as the event stream of the hub told while `wait` followed it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The runner it started on (with its broker when the hub names it).
    pub runner: Option<String>,
    /// The broker that holds the record of the order, when the history told it.
    pub broker: Option<String>,
    /// The platform the order asked for, when the history told it.
    pub platform: Option<String>,
    /// The operating system of that runner, read from its record when the history was read.
    pub runner_os: Option<String>,
    /// A broker gave the order back and it started at another one.
    pub moved: bool,
}

impl Place {
    /// Takes in `event` when it concerns `job`.
    pub fn observe(&mut self, event: &QueueEvent, job: &JobId) {
        match event {
            QueueEvent::JobStarted { job: j, runner } if j == job => {
                self.runner = Some(runner.to_string());
            }
            QueueEvent::JobFinished {
                job: j,
                reason: Some(ReasonCode::Moved),
                ..
            } if j == job => self.moved = true,
            _ => {}
        }
    }

    /// Takes in the record the history of `broker` holds for the order: the runner it ran on and
    /// the platform, without replacing what the events already told.
    pub fn fill(&mut self, broker: &str, s: &lr_proto::JobSummary) {
        if self.runner.is_none() {
            self.runner = s
                .runner
                .is_some()
                .then(|| super::history_cmd::runner_shown(broker, &s.runner));
        }
        self.broker.get_or_insert_with(|| broker.to_string());
        if self.platform.is_none() {
            self.platform.clone_from(&s.platform);
        }
    }

    /// The line printed after the result: where the order ran; `None` when that is not known.
    pub fn line(&self, job: &JobId) -> Option<String> {
        let runner = self.runner.as_deref()?;
        let moved = if self.moved {
            ", moved from the broker that took it first"
        } else {
            ""
        };
        Some(format!("job {job}: ran on runner {runner}{moved}"))
    }
}

/// How long `wait` may stay silent before it prints a line to say it is still waiting: an agent
/// environment interrupts a command that prints nothing for about two minutes.
pub const HEARTBEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// The line printed once per silent interval: the time since the wait began and the state.
pub fn heartbeat_line(elapsed_s: u64, state: &str) -> String {
    format!("still running, {elapsed_s} s elapsed, state={state}")
}

/// The state of an order for the heartbeat, from the text the hub explains it with: it waits,
/// it finished, else it runs.
pub fn phase_of(text: &str) -> &'static str {
    if text.starts_with("waits") {
        "waiting"
    } else if text.starts_with("finished") {
        "finished"
    } else {
        "running"
    }
}

/// The state `wait` reports in its heartbeat and the signal that resets its silence timer. With
/// several orders the state is the aggregate: `running` if any runs, `finished` when all are
/// done, else `waiting`.
#[derive(Debug, Default)]
pub struct Pulse {
    jobs: std::sync::Mutex<std::collections::BTreeMap<String, &'static str>>,
    spoke: tokio::sync::Notify,
}

impl Pulse {
    /// Records that a line was printed: the silence starts again.
    pub fn spoke(&self) {
        self.spoke.notify_one();
    }

    /// Counts `job` among the orders waited for, as waiting, unless its state is already known.
    pub fn expect(&self, job: &str) {
        if let Ok(mut s) = self.jobs.lock() {
            s.entry(job.to_string()).or_insert("waiting");
        }
    }

    /// Records the state of one order.
    pub fn set_job_state(&self, job: &str, state: &'static str) {
        if let Ok(mut s) = self.jobs.lock() {
            s.insert(job.to_string(), state);
        }
    }

    /// Takes in `event` when it starts or finishes `job`.
    pub fn observe(&self, event: &QueueEvent, job: &JobId) {
        match event {
            QueueEvent::JobStarted { job: j, .. } if j == job => {
                self.set_job_state(&job.0, "running")
            }
            QueueEvent::JobFinished {
                job: j,
                reason: Some(ReasonCode::Moved | ReasonCode::Rejected(RejectReason::RunnerOffline)),
                ..
            } if j == job => self.set_job_state(&job.0, "waiting"),
            QueueEvent::JobFinished { job: j, .. } if j == job => {
                self.set_job_state(&job.0, "finished")
            }
            _ => {}
        }
    }

    /// The state the heartbeat names.
    pub fn state(&self) -> &'static str {
        let Ok(jobs) = self.jobs.lock() else {
            return "waiting";
        };
        if jobs.values().any(|s| *s == "running") {
            "running"
        } else if !jobs.is_empty() && jobs.values().all(|s| *s == "finished") {
            "finished"
        } else {
            "waiting"
        }
    }
}

/// Wraps `inner` so that the output it forwards also restarts the silence.
pub fn voiced<'a>(pulse: &'a Pulse, mut inner: impl FnMut(&str) + 'a) -> impl FnMut(&str) + 'a {
    move |text| {
        pulse.spoke();
        inner(text)
    }
}

/// Hands `out` a [`heartbeat_line`] after every `every` of silence, until the caller drops this
/// future; [`Pulse::spoke`] restarts the silence.
pub async fn beat(every: std::time::Duration, pulse: &Pulse, mut out: impl FnMut(String)) {
    let began = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = pulse.spoke.notified() => {}
            () = tokio::time::sleep(every) => {
                out(heartbeat_line(began.elapsed().as_secs(), pulse.state()));
            }
        }
    }
}

/// Whether `wait` prints the heartbeat: not when both outputs are terminals, where a person sees
/// the lines and the wait; not with `--json`, whose output stays as it is.
pub fn heartbeat_wanted(json: bool, stdout_terminal: bool, stderr_terminal: bool) -> bool {
    !json && !(stdout_terminal && stderr_terminal)
}

/// The heartbeat of `wait` to standard error, or never when [`heartbeat_wanted`] says no.
pub async fn heartbeat(pulse: &Pulse, json: bool) {
    use std::io::IsTerminal;
    let wanted = heartbeat_wanted(
        json,
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    );
    if !wanted {
        return std::future::pending().await;
    }
    beat(HEARTBEAT_EVERY, pulse, |line| {
        let _ = writeln!(super::slow::stderr(), "{line}");
    })
    .await
}

/// One JSON object for `text`.
pub fn line_json(job: &JobId, text: &str) -> String {
    serde_json::json!({ "job": job, "event": text }).to_string()
}

fn print(job: &JobId, text: &str, json: bool, pulse: &Pulse) {
    pulse.spoke();
    let line = if json {
        line_json(job, text)
    } else {
        format!("{job}: {text}")
    };
    let _ = writeln!(super::slow::stderr(), "{line}");
}

/// Prints the state of `job` and every change of it until the caller drops this future: the
/// reason it waits now (asked again when the queue changes, printed only when it differs), then
/// the lines of [`event_line`]. A hub or an event stream that does not answer ends the printing
/// quietly: `wait` itself goes on.
pub async fn watch(
    layout: &Layout,
    job: JobId,
    json: bool,
    place: std::sync::Arc<std::sync::Mutex<Place>>,
    pulse: std::sync::Arc<Pulse>,
) {
    let Ok(client) = hub(layout).await else {
        return std::future::pending().await;
    };
    if client.send(&CliRequest::Events).await.is_err() {
        return std::future::pending().await;
    }
    let mut last = String::new();
    let ask = |state: &mut String, text: String| {
        if *state != text {
            print(&job, &text, json, &pulse);
            *state = text;
        }
    };
    if let Ok((_, text)) = explain_now(layout, &job).await {
        pulse.set_job_state(&job.0, phase_of(&text));
        ask(&mut last, text);
    }
    while let Ok(reply) = client.recv::<CliReply>().await {
        let CliReply::Event(e) = reply else { continue };
        if let Ok(mut p) = place.lock() {
            p.observe(&e.event, &job);
        }
        pulse.observe(&e.event, &job);
        if let Some(line) = event_line(&e.event, &job) {
            ask(&mut last, line);
        } else if needs_reexplain(&e.event) && last.starts_with("waits") {
            if let Ok((_, text)) = explain_now(layout, &job).await {
                ask(&mut last, text);
            }
        }
    }
    std::future::pending::<()>().await
}

/// Follows the events of the hub for `jobs` and keeps their state in `pulse`, printing nothing;
/// for a wait over several orders, which names no change of state itself.
pub async fn track(layout: &Layout, jobs: Vec<JobId>, pulse: std::sync::Arc<Pulse>) {
    let Ok(client) = hub(layout).await else {
        return std::future::pending().await;
    };
    if client.send(&CliRequest::Events).await.is_err() {
        return std::future::pending().await;
    }
    let client = &client;
    track_with(
        &jobs,
        &pulse,
        |job| async move { explain_now(layout, &job).await.map(|(_, text)| text) },
        || async move {
            loop {
                match client.recv::<CliReply>().await {
                    Ok(CliReply::Event(e)) => return Some(e.event),
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
        },
    )
    .await
}

/// The body of [`track`] over what it reads: `explain` gives the text the hub explains an order
/// with, `next` the next event of the hub or `None` when the stream ends. An order whose
/// explanation failed stays counted as waiting.
pub async fn track_with<X, XF, R, RF>(jobs: &[JobId], pulse: &Pulse, explain: X, mut next: R) -> !
where
    X: Fn(JobId) -> XF,
    XF: std::future::Future<Output = Result<String, String>>,
    R: FnMut() -> RF,
    RF: std::future::Future<Output = Option<QueueEvent>>,
{
    for job in jobs {
        pulse.expect(&job.0);
    }
    for job in jobs {
        if let Ok(text) = explain(job.clone()).await {
            pulse.set_job_state(&job.0, phase_of(&text));
        }
    }
    while let Some(event) = next().await {
        for job in jobs {
            pulse.observe(&event, job);
        }
    }
    std::future::pending().await
}

async fn explain_now(layout: &Layout, job: &JobId) -> Result<(String, String), String> {
    let client = hub(layout).await?;
    let found = explain(&client, job, None).await;
    client.close().await;
    found
}

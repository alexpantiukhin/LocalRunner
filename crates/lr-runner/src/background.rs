use crate::agent::{after, Shared, SWEEP_EVERY};
use crate::service_stop::service_reaper;
use lr_abstractions::metric::OUTBOX_SAMPLE_S;
use lr_abstractions::{Level, OutboxKind, ProcessRef, Stop};
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::{JobResult, ReasonCode, RunnerToBroker};
use std::sync::Arc;
use std::time::Duration;

pub(crate) async fn background<T>(shared: &Arc<Shared>, next_sweep: &mut Timestamp) -> T {
    tokio::select! {
        never = sweeper(shared, next_sweep) => never,
        never = lost_killer(shared) => never,
        never = outbox_sampler(shared) => never,
        never = service_reaper(shared) => never,
    }
}

async fn sweeper<T>(shared: &Shared, next: &mut Timestamp) -> T {
    loop {
        shared.deps.clock.sleep_until(*next).await;
        *next = after(*next, SWEEP_EVERY);
        shared.sweep().await;
    }
}

async fn outbox_sampler<T>(shared: &Shared) -> T {
    loop {
        let at = shared.state().next_outbox_sample;
        shared.deps.clock.sleep_until(at).await;
        shared.state().next_outbox_sample = shared.now().plus_secs(OUTBOX_SAMPLE_S);
        shared.sample_outbox().await;
    }
}

fn kill_at(shared: &Shared) -> Option<Timestamp> {
    let st = shared.state();
    match (&st.job, st.lost_since) {
        (Some(cur), Some(since)) if !cur.lost_killed => {
            let grace = shared
                .deps
                .settings
                .get()
                .lost_kill_s(st.broker_lost_kill_s);
            Some(after(since, Duration::from_secs(grace)))
        }
        _ => None,
    }
}

async fn lost_killer<T>(shared: &Shared) -> T {
    loop {
        match kill_at(shared) {
            Some(at) if shared.now() >= at => {
                if let Some(cur) = shared.state().job.as_mut() {
                    cur.lost_killed = true;
                }
                shared.diag.event(
                    Level::Warn,
                    "broker unreachable past the grace, job killed",
                    &[],
                );
                shared.stop_job(
                    Stop::Kill,
                    ReasonCode::BrokerUnavailable,
                    "broker unreachable past the grace",
                );
            }
            Some(at) => tokio::select! {
                _ = shared.deps.clock.sleep_until(at) => {}
                _ = shared.status.notified() => {}
            },
            None => shared.status.notified().await,
        }
    }
}

const BOOT_LINE: &str = "boot ";

/// The active job marker: the job id, then `pid start` of the root of its running step, then the
/// id of the boot it was written in, where the OS tells it.
pub(crate) fn marker_text(
    job: &JobId,
    process: Option<&ProcessRef>,
    boot: Option<&str>,
) -> Vec<u8> {
    let mut text = job.0.clone();
    if let Some(ProcessRef {
        pid,
        start: Some(start),
    }) = process
    {
        text.push_str(&format!("\n{pid} {start}"));
    }
    if let Some(boot) = boot {
        text.push_str(&format!("\n{BOOT_LINE}{boot}"));
    }
    text.into_bytes()
}

struct Marker {
    job: JobId,
    process: Option<ProcessRef>,
    boot: Option<String>,
}

fn parse_marker(bytes: &[u8]) -> Marker {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    let job = JobId(lines.next().unwrap_or_default().trim().to_string());
    let mut process = None;
    let mut boot = None;
    for line in lines.map(str::trim) {
        if let Some(id) = line.strip_prefix(BOOT_LINE) {
            boot = Some(id.to_string());
        } else if let Some((pid, start)) = line.split_once(' ') {
            process = pid
                .parse()
                .ok()
                .zip(start.parse().ok())
                .map(|(pid, start)| ProcessRef {
                    pid,
                    start: Some(start),
                });
        }
    }
    Marker { job, process, boot }
}

/// The note of a stop request: the job that ran and the time, in milliseconds.
pub(crate) fn stop_note_text(job: &JobId, at: Timestamp) -> Vec<u8> {
    format!("{}\n{}", job.0, at.0).into_bytes()
}

async fn read_stop_note(shared: &Shared) -> Option<(JobId, Timestamp)> {
    let bytes = match shared.deps.files.read(&shared.stop_note()).await {
        Ok(bytes) => bytes?,
        Err(e) => {
            shared.diag.event(
                Level::Error,
                "stop request note unreadable",
                &[("error", &e.to_string())],
            );
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let (job, at) = text.split_once('\n')?;
    Some((JobId(job.to_string()), Timestamp(at.trim().parse().ok()?)))
}

async fn remove_stop_note(shared: &Shared) {
    if let Err(e) = shared.deps.files.remove_file(&shared.stop_note()).await {
        shared.diag.event(
            Level::Error,
            "stop request note not removed",
            &[("error", &e.to_string())],
        );
    }
}

fn restart_cause(shared: &Shared, marker: &Marker, note: Option<(JobId, Timestamp)>) -> String {
    let rebooted = marker
        .boot
        .as_ref()
        .zip(shared.deps.process.boot_id())
        .is_some_and(|(then, now)| *then != now);
    let stop = note
        .filter(|(job, _)| *job == marker.job)
        .map(|(_, at)| lr_core::rfc3339(at));
    match (rebooted, stop) {
        (true, Some(at)) => format!("machine_rebooted, stop requested at {at}"),
        (true, None) => "machine_rebooted".into(),
        (false, Some(at)) => format!("stop_requested at {at}"),
        (false, None) => "unknown".into(),
    }
}

async fn kill_left(shared: &Shared, job: &JobId, process: &ProcessRef) {
    if let Err(e) = shared.deps.process.kill_tree(process).await {
        shared.diag.event(
            Level::Error,
            "processes of the job from before the restart not killed",
            &[("job", &job.0), ("error", &e.to_string())],
        );
    }
}

pub(crate) async fn recover(shared: &Shared) {
    let marker = shared.marker();
    shared.deps.process.sweep_orphans().await;
    let note = read_stop_note(shared).await;
    match shared.deps.files.read(&marker).await {
        Ok(Some(bytes)) => {
            let left = parse_marker(&bytes);
            if let Some(process) = &left.process {
                kill_left(shared, &left.job, process).await;
            }
            let cause = restart_cause(shared, &left, note);
            crate::hooks::run_cleanup(
                shared,
                &left.job,
                crate::hooks_config::CleanupOn::Killed,
                None,
            )
            .await;
            restarted(shared, left.job, &cause).await;
            remove_stop_note(shared).await;
            if let Err(e) = shared.deps.files.remove_file(&marker).await {
                shared.diag.event(
                    Level::Error,
                    "active job marker not removed",
                    &[("error", &e.to_string())],
                );
            }
        }
        Ok(None) => remove_stop_note(shared).await,
        Err(e) => shared.diag.event(
            Level::Error,
            "active job marker unreadable",
            &[("error", &e.to_string())],
        ),
    }
    if let Err(e) = shared
        .deps
        .files
        .remove_dir_all(&crate::prepare::jobs_temp(shared))
        .await
    {
        shared.diag.event(
            Level::Error,
            "job temp directories from before the restart not removed",
            &[("error", &e.to_string())],
        );
    }
    shared.release_disk().await;
    shared.forget_undeclared_services().await;
    shared.services().kill_orphans().await;
    shared.forget_finished().await;
    shared.sweep().await;
}

async fn restarted(shared: &Shared, job: JobId, cause: &str) {
    let pending = match shared.deps.store.pending_outbox().await {
        Ok(p) => p,
        Err(e) => {
            shared.diag.event(
                Level::Error,
                "outbox unreadable at start",
                &[("error", &e.to_string())],
            );
            Vec::new()
        }
    };
    if pending
        .iter()
        .any(|e| e.job == job && e.kind == OutboxKind::JobResult)
    {
        return;
    }
    shared.diag.event(
        Level::Warn,
        "runner restarted while a job ran",
        &[("job", &job.0), ("cause", cause)],
    );
    let msg = RunnerToBroker::JobResult(JobResult {
        job: job.clone(),
        seq: 0,
        state: JobState::Failed,
        exit_code: None,
        reason: Some(ReasonCode::RunnerRestarted),
        detail: Some(format!(
            "the runner restarted while the job ran; cause: {cause}"
        )),
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    });
    shared.outbox.push_until_stored(&job, &msg).await;
}

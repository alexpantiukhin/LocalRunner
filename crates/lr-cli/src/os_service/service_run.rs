//! The broker or a runner inside an OS service (spec 10): a broker that did not start or ended on its own
//! is a failure for the service manager, which restarts the service after 5 seconds, and the
//! reason goes to `logs/service.log` of the service's state directory (of the runner's own
//! directory for a runner, the only part of the state directory its service account may write).

use crate::paths::Layout;
use crate::stop_events::StopCause;
use std::future::Future;

/// How the broker of a service ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceEnd {
    /// The service manager stopped it.
    Stopped,
    /// The broker did not start; the reason is in `logs/service.log`.
    NotStarted,
    /// The broker ended without being asked; noted in `logs/service.log`.
    Ended,
}

/// Appends a line `<unix seconds> <text>` to `logs/service.log` of `layout`; a text of several
/// lines is joined into one with `; `.
pub fn service_log(layout: &Layout, text: &str) {
    service_log_in(&layout.root, text);
}

/// Where the service of runner `name` of `layout` notes why it did not start or stopped.
pub fn runner_service_log(layout: &Layout, name: &str) -> std::path::PathBuf {
    layout.runner_dir(name).join("logs").join("service.log")
}

/// [`service_log`] into `logs/service.log` under `dir`.
pub fn service_log_in(dir: &std::path::Path, text: &str) {
    let text = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    let dir = dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("service.log"))
    {
        let _ = writeln!(f, "{at} {text}");
    }
}

/// Runs runner `name` of `layout` as an OS service until `stop` completes; `started` is called
/// once it runs. A runner stopped by `down` ends as [`ServiceEnd::Stopped`], so the service
/// manager leaves it stopped; a runner the broker refused is noted in its
/// [`runner_service_log`] and stopped too, since a restart would be refused again.
pub async fn serve_runner(
    layout: &Layout,
    name: &str,
    started: impl FnOnce(),
    stop: impl Future<Output = StopCause>,
) -> ServiceEnd {
    let mut running = match crate::roles::start_runners(layout, Some(name), 1, None, false).await {
        Ok(r) => r,
        Err(e) => {
            service_log_in(
                &layout.runner_dir(name),
                &format!("runner {name} did not start: {e}"),
            );
            return ServiceEnd::NotStarted;
        }
    };
    let request = running.stop_request();
    let log = running.stop_log();
    started();
    tokio::select! {
        _ = async { log.note(stop.await.line()) } => {
            request.received().await;
            ServiceEnd::Stopped
        }
        exits = running.wait() => {
            for e in exits {
                if let lr_runner::AgentExit::Refused(p) = e {
                    service_log_in(
                        &layout.runner_dir(name),
                        &format!("the broker refused runner {name}: {}", p.message),
                    );
                }
            }
            ServiceEnd::Stopped
        }
    }
}

/// Runs the broker of `layout` until `stop` completes; `started` is called once it runs.
pub async fn serve(
    layout: &Layout,
    started: impl FnOnce(),
    stop: impl Future<Output = StopCause>,
) -> ServiceEnd {
    let running = match crate::roles::start_broker(layout, false).await {
        Ok(r) => r,
        Err(e) => {
            service_log(layout, &format!("the broker did not start: {e}"));
            return ServiceEnd::NotStarted;
        }
    };
    let log = running.stop_log();
    started();
    tokio::select! {
        _ = async { log.note(stop.await.line()) } => ServiceEnd::Stopped,
        _ = running.wait() => {
            service_log(layout, "the broker ended on its own");
            ServiceEnd::Ended
        }
    }
}

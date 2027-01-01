//! A runner's local control channel (spec 3.9): `down` and `logging reload` reach the runner
//! here, never over the network.

use crate::admin::open;
use crate::runner_reload::RunnerReloader;
use lr_abstractions::{Clock, Frame, Level, Listener, LogSink, Record, Role, Transport};
use lr_exec::SystemClock;
use lr_hub::ReloadLogging;
use lr_obs::Logger;
use lr_proto::{
    receive, stopped_by, ControlReply, DownMode, IpcChannel, PeerKind, Received, RunnerControl,
};
use lr_runner::AgentControl;
use std::sync::Arc;

/// Serves the control channel of one runner on `listener` until it closes; `reload` rereads
/// the runner's `logging.toml` and `settings` its `runner.toml`.
pub async fn serve(
    listener: Arc<dyn Listener>,
    control: AgentControl,
    reload: ReloadLogging,
    settings: Arc<RunnerReloader>,
    logger: Arc<Logger>,
) {
    while let Ok(t) = listener.accept().await {
        let (control, reload, settings) = (control.clone(), reload.clone(), settings.clone());
        let logger = logger.clone();
        tokio::spawn(
            async move { connection(Arc::from(t), control, reload, settings, logger).await },
        );
    }
}

fn note(logger: &Logger, line: &str) {
    logger.write(&Record::new(
        SystemClock.now(),
        Level::Info,
        Role::Runner,
        "stop",
        line,
    ));
    logger.flush();
}

async fn connection(
    t: Arc<dyn Transport>,
    control: AgentControl,
    reload: ReloadLogging,
    settings: Arc<RunnerReloader>,
    logger: Arc<Logger>,
) {
    if !open(t.as_ref(), IpcChannel::RunnerControl).await {
        return;
    }
    while let Ok(frame) = t.recv().await {
        let reply = match receive::<RunnerControl>(frame.as_bytes(), PeerKind::Ipc) {
            Ok(Received::Message(RunnerControl::Down {
                mode,
                reason,
                source,
            })) => {
                let older = match reason {
                    Some(lr_proto::DrainReason::Upgrade) => "upgrade",
                    _ => "down",
                };
                note(&logger, &stopped_by(source.as_ref(), Some(older)));
                match mode {
                    DownMode::Drain => {
                        control
                            .drain(reason.unwrap_or(lr_proto::DrainReason::Down))
                            .await
                    }
                    DownMode::Cancel => {
                        control
                            .cancel_and_stop(reason.unwrap_or(lr_proto::DrainReason::Down))
                            .await
                    }
                }
                ControlReply::Ok
            }
            Ok(Received::Message(RunnerControl::LoggingReload)) => match reload() {
                Ok(()) => ControlReply::Ok,
                Err(message) => ControlReply::Failed { message },
            },
            Ok(Received::Message(RunnerControl::Reload)) => {
                let settings = settings.clone();
                match tokio::task::spawn_blocking(move || settings.reload()).await {
                    Ok(Ok(restart_required)) => ControlReply::Reloaded { restart_required },
                    Ok(Err(message)) => ControlReply::Failed { message },
                    Err(e) => ControlReply::Failed {
                        message: e.to_string(),
                    },
                }
            }
            Ok(Received::Message(RunnerControl::DropOutbox { job })) => {
                match control.drop_outbox(&lr_core::JobId(job)).await {
                    Ok(closed) => ControlReply::Dropped { closed },
                    Err(message) => ControlReply::Failed { message },
                }
            }
            Ok(Received::Message(RunnerControl::CleanCache {
                older_than_days,
                dry_run,
            })) => match control.clean_cache(older_than_days, dry_run).await {
                Ok((entries, bytes)) => ControlReply::Cleaned { entries, bytes },
                Err(message) => ControlReply::Failed { message },
            },
            Ok(Received::Message(RunnerControl::Environment)) => {
                let mut names: Vec<String> = std::env::vars_os()
                    .filter(|(_, v)| !v.is_empty())
                    .filter_map(|(k, _)| k.into_string().ok())
                    .collect();
                names.sort();
                ControlReply::Variables { names }
            }
            Ok(Received::Message(RunnerControl::Status)) => {
                let (connected, since) = control.link();
                let running = control.running();
                ControlReply::Link {
                    connected,
                    since,
                    config_hash: Some(settings.config_hash()),
                    running_job: running.as_ref().map(|r| r.job.0.clone()),
                    running_profile: running.as_ref().and_then(|r| r.profile.clone()),
                    running_client_label: running.as_ref().and_then(|r| r.client_label.clone()),
                    running_since: running.as_ref().map(|r| r.since),
                    version: Some(env!("CARGO_PKG_VERSION").to_string()),
                    secrets: settings.secrets(),
                }
            }
            Ok(Received::Ignored(kind)) => ControlReply::Failed {
                message: format!("unknown control command `{kind}`"),
            },
            Err(e) => ControlReply::Failed {
                message: e.to_string(),
            },
        };
        let sent = match Frame::json(&reply) {
            Ok(f) => t.send(f).await.is_ok(),
            Err(_) => false,
        };
        if !sent {
            break;
        }
    }
    t.close().await;
}

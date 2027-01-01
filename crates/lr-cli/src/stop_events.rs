//! Why a role stops when no command asked it to: a signal, a console or session event, or the
//! service manager.

use lr_proto::StopSource;

/// What stops the process of a role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    /// `SIGTERM`.
    SigTerm,
    /// `SIGINT`.
    SigInt,
    /// Ctrl+C or Ctrl+Break in a Windows console.
    CtrlC,
    /// The Windows console was closed.
    ConsoleClosed,
    /// The Windows user logs off.
    Logoff,
    /// Windows shuts down or restarts.
    WindowsShutdown,
    /// The Windows service manager stops the service.
    ServiceManager,
}

impl StopCause {
    /// The line the role writes to its log.
    pub fn line(self) -> &'static str {
        match self {
            StopCause::SigTerm => "stopped by signal SIGTERM",
            StopCause::SigInt => "stopped by signal SIGINT",
            StopCause::CtrlC => "stopped by Ctrl+C",
            StopCause::ConsoleClosed => "stopped: the console was closed",
            StopCause::Logoff => "stopped: the user logs off",
            StopCause::WindowsShutdown => "stopped: Windows is shutting down",
            StopCause::ServiceManager => "stopped by the service manager",
        }
    }
}

/// The source of a stop that `command` of this process asks for.
pub fn source(command: &str) -> StopSource {
    StopSource {
        command: command.to_string(),
        user: lr_net::current_os_user().unwrap_or_else(|_| "unknown".into()),
        pid: std::process::id(),
        dir: std::env::current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    }
}

/// Waits until the system asks this process to stop.
#[cfg(unix)]
pub async fn signalled() -> StopCause {
    use tokio::signal::unix::{signal, SignalKind};
    async fn one(kind: SignalKind) {
        match signal(kind) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    }
    tokio::select! {
        _ = one(SignalKind::terminate()) => StopCause::SigTerm,
        _ = one(SignalKind::interrupt()) => StopCause::SigInt,
    }
}

/// Waits until the system asks this process to stop.
#[cfg(windows)]
pub async fn signalled() -> StopCause {
    session::watch().await
}

/// Tells a Windows session end that waits for this process that the stop is written down.
pub fn finished() {
    #[cfg(windows)]
    session::finished();
}

#[cfg(windows)]
#[path = "stop_session.rs"]
mod session;

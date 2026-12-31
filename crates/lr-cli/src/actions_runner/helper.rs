//! The helper process: runs under the OS user of the unmanaged runners, follows the broker of this
//! machine and keeps the listeners of those that must not take new work frozen. Whatever ends it, no
//! listener stays frozen: it lets go what it holds when it stops or loses the broker, and whoever
//! comes next lets go what a killed one left.

use super::freezer::{Event, Freezer};
use super::watch::{watch, Ended};
use super::{OsProcessTable, ProcessTable};
use crate::broker_local::{self, BrokerLink};
use crate::commands::timefmt::format_time;
use crate::paths::Layout;
use lr_abstractions::Clock;
use lr_exec::SystemClock;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long the helper waits before it dials a broker again that is gone or not there.
pub const RETRY: Duration = Duration::from_secs(5);
/// The same after a broker that refused it or is older than this binary.
pub const REFUSED_RETRY: Duration = Duration::from_secs(60);

const STOP_POLL: Duration = Duration::from_millis(500);
const HOLD_TRIES: u32 = 10;
const HOLD_PAUSE: Duration = Duration::from_millis(50);
const LOG_LIMIT: u64 = 1024 * 1024;

/// The files of the helper of one installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperFiles {
    dir: PathBuf,
}

/// What a running helper says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    /// Its pid.
    pub pid: u32,
    /// The start fingerprint of its process.
    pub start: u64,
    /// The version of its binary.
    pub version: String,
}

/// The place of the one helper of an installation; dropping it gives the place up.
#[derive(Debug)]
pub struct Hold {
    file: File,
    info: PathBuf,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.info);
        let _ = self.file.unlock();
    }
}

impl HelperFiles {
    /// The files of the helper of the installation `layout`.
    pub fn of(layout: &Layout) -> HelperFiles {
        HelperFiles::in_dir(&layout.root.join("unmanaged"))
    }

    /// The files in the directory `dir`.
    pub fn in_dir(dir: &Path) -> HelperFiles {
        HelperFiles { dir: dir.into() }
    }

    /// The record of the frozen listeners.
    pub fn record(&self) -> PathBuf {
        self.dir.join("frozen.json")
    }

    /// The log of the helper.
    pub fn log(&self) -> PathBuf {
        self.dir.join("helper.log")
    }

    /// The file whose presence asks the running helper to end.
    pub fn stop_request(&self) -> PathBuf {
        self.dir.join("helper.stop")
    }

    fn lock(&self) -> PathBuf {
        self.dir.join("helper.lock")
    }

    fn info_file(&self) -> PathBuf {
        self.dir.join("helper.json")
    }

    /// Takes the place of the helper for a process of version `version`; `None` when another has it.
    pub fn hold(&self, version: &str) -> Result<Option<Hold>, String> {
        let fail = |e: std::io::Error| format!("{}: {e}", self.lock().display());
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.lock())
            .map_err(fail)?;
        let mut tries = 1;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if tries < HOLD_TRIES => {
                    tries += 1;
                    std::thread::sleep(HOLD_PAUSE);
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(fail(e)),
            }
        }
        let pid = std::process::id();
        let info = Info {
            pid,
            start: lr_exec::process_start(pid).unwrap_or_default(),
            version: version.into(),
        };
        let text = serde_json::to_string(&info).map_err(|e| e.to_string())?;
        std::fs::write(self.info_file(), text).map_err(fail)?;
        Ok(Some(Hold {
            file,
            info: self.info_file(),
        }))
    }

    /// Whether a helper runs.
    pub fn runs(&self) -> bool {
        File::open(self.lock())
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }

    /// What the running helper said about itself.
    pub fn info(&self) -> Option<Info> {
        serde_json::from_slice(&std::fs::read(self.info_file()).ok()?).ok()
    }
}

/// Runs the helper until `stop` or a request to end; `false` when another one runs already. What an
/// earlier helper left frozen is let go first, before any broker is asked. An error at the end when
/// a listener stays frozen: it is in the record, for the next helper.
pub async fn run_with<F>(
    files: &HelperFiles,
    table: Arc<dyn ProcessTable>,
    clock: Arc<dyn Clock>,
    connect: impl FnMut() -> F,
    say: &mut (dyn FnMut(String) + Send),
    stop: impl Future<Output = ()>,
) -> Result<bool, String>
where
    F: Future<Output = Result<BrokerLink, String>>,
{
    let Some(_hold) = files.hold(env!("CARGO_PKG_VERSION"))? else {
        return Ok(false);
    };
    let _ = std::fs::remove_file(files.stop_request());
    let (mut freezer, events) = Freezer::start(table, clock.clone(), files.record());
    for event in events {
        say(event.to_string());
    }
    let ends = async {
        tokio::select! {
            _ = stop => {}
            _ = asked_to_end(files, &*clock) => {}
        }
    };
    serve(&*clock, &mut freezer, connect, say, ends).await;
    let mut unread = None;
    for event in freezer.resume_all() {
        if matches!(event, Event::Record(_)) {
            unread = Some(event.to_string());
        }
        say(event.to_string());
    }
    let left: Vec<String> = freezer
        .held()
        .iter()
        .map(|h| format!("{} (pid {})", h.runner, h.pid))
        .collect();
    match (left.is_empty(), unread) {
        (false, _) => Err(format!(
            "the helper ends with frozen listeners: {}; the next helper, or `localrunner unmanaged helper off`, tries again to let them go",
            left.join(", ")
        )),
        (true, Some(e)) => Err(e),
        (true, None) => Ok(true),
    }
}

async fn asked_to_end(files: &HelperFiles, clock: &dyn Clock) {
    while !files.stop_request().exists() {
        clock.sleep(STOP_POLL).await;
    }
}

async fn serve<F>(
    clock: &dyn Clock,
    freezer: &mut Freezer,
    mut connect: impl FnMut() -> F,
    say: &mut (dyn FnMut(String) + Send),
    stop: impl Future<Output = ()>,
) where
    F: Future<Output = Result<BrokerLink, String>>,
{
    let mut stop = std::pin::pin!(stop);
    let mut told = None;
    let mut reached = false;
    loop {
        let opened = tokio::select! {
            biased;
            _ = &mut stop => return,
            opened = connect() => opened,
        };
        let (why, wait) = match opened {
            Err(e) => (e, RETRY),
            Ok(mut link) => {
                if told.take().is_some() {
                    let again = if reached { " again" } else { "" };
                    say(format!("the broker answers{again}"));
                }
                reached = true;
                let mut report = |event: Event| say(event.to_string());
                let ended = watch(clock, &mut link, freezer, &mut report, &mut stop).await;
                link.close().await;
                match ended {
                    Ended::Stopped => return,
                    Ended::Lost(e) => (format!("the broker is gone: {e}"), RETRY),
                    Ended::Refused(e) => (format!("the broker refuses: {e}"), REFUSED_RETRY),
                    Ended::Unsupported => (
                        "the broker is older than this localrunner and names no runner to freeze: restart it to apply the upgrade".to_string(),
                        REFUSED_RETRY,
                    ),
                }
            }
        };
        if told.as_ref() != Some(&why) {
            say(why.clone());
            told = Some(why);
        }
        tokio::select! {
            biased;
            _ = &mut stop => return,
            _ = clock.sleep(wait) => {}
        }
        if !freezer.held().is_empty() {
            for event in freezer.resume_all() {
                say(event.to_string());
            }
        }
    }
}

#[cfg(windows)]
async fn session_ends() {
    use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) =
        (ctrl_close(), ctrl_logoff(), ctrl_shutdown())
    else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}

#[cfg(not(windows))]
async fn session_ends() {
    crate::commands::roles_cmd::terminated().await
}

fn log_line(path: &Path, line: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{} {line}", format_time(SystemClock.now()));
    }
}

/// `unmanaged helper run`: the helper of `layout` in this process, until the OS or a command ends
/// it; `background` when the OS started it at login.
pub async fn run(layout: &Layout, background: bool) -> Result<i32, String> {
    if background {
        crate::os_service::background_console();
    }
    let files = HelperFiles::of(layout);
    let log = files.log();
    let mut say = |line: String| {
        log_line(&log, &line);
        eprintln!("{line}");
    };
    let stop = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = session_ends() => {}
        }
    };
    let connect = || broker_local::open(layout);
    let (table, clock) = (Arc::new(OsProcessTable), Arc::new(SystemClock));
    if !run_with(&files, table, clock, connect, &mut say, stop).await? {
        eprintln!("the helper of this installation runs already");
    }
    Ok(0)
}

//! The time in which `upgrade` lets its elevated step touch the broker service. The step and the
//! `upgrade` that waits for it are two processes, and the rights prompt between them may be
//! answered at any moment, so both claim the same file and the OS lets only one of them create
//! it: either the update has begun and `upgrade` waits for its end, or `upgrade` has closed the
//! window and the update never begins.

use lr_abstractions::Clock;
use lr_core::Timestamp;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PREFIX: &str = "upgrade-window-";
const CLAIM: &str = "claim";

/// One stop window, shared by `upgrade` and its elevated step through a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopWindow {
    /// The last moment the update may begin, also when nobody is left to close the window.
    pub not_after: Timestamp,
    /// The directory in which the window is claimed; without it no update begins.
    pub dir: PathBuf,
}

impl StopWindow {
    /// Opens a window of `length` in the state directory `root` and removes what an `upgrade`
    /// that was killed left there.
    pub fn open(root: &Path, clock: &dyn Clock, length: Duration) -> Result<StopWindow, String> {
        let now = clock.now();
        let shown = |e: std::io::Error| format!("{}: {e}", root.display());
        let root = std::path::absolute(root).map_err(shown)?;
        for old in std::fs::read_dir(&root).map_err(shown)?.flatten() {
            if old.file_name().to_string_lossy().starts_with(PREFIX) {
                let _ = std::fs::remove_dir_all(old.path());
            }
        }
        let dir = root.join(format!("{PREFIX}{}-{}", std::process::id(), now.0));
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(StopWindow {
            not_after: now.plus_secs(length.as_secs()),
            dir,
        })
    }

    /// The hidden last arguments that hand the window to the elevated step.
    pub fn args(&self) -> Vec<String> {
        use crate::config_edit::{NOT_AFTER, WINDOW};
        vec![
            format!("{NOT_AFTER}={}", self.not_after.0),
            format!("{WINDOW}={}", self.dir.display()),
        ]
    }

    /// Called by the update right before it touches the service: an error when `upgrade` no
    /// longer waits. After `Ok` `upgrade` waits for the end of the update.
    pub fn begin(&self, clock: &dyn Clock) -> Result<(), String> {
        if clock.now() > self.not_after {
            return Err(format!(
                "the service was not touched: the rights were given after {}, when `localrunner upgrade` no longer waits; update the service now with `localrunner broker update-service`",
                self.not_after
            ));
        }
        let taken = "the service was not touched: `localrunner upgrade` has stopped waiting and starts the roles; update the service now with `localrunner broker update-service`";
        match self.claim() {
            Ok(()) => Ok(()),
            Err(e) if matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) => {
                Err(taken.into())
            }
            Err(e) => Err(format!(
                "the service was not touched: {}: {e}",
                self.dir.display()
            )),
        }
    }

    /// Called by `upgrade` when it stops waiting: `true` when no update has begun, and none will
    /// begin after this; `false` when one has. A window that cannot be claimed (a full disk) is
    /// taken away instead, so an update that comes later finds none.
    pub fn close(&self) -> bool {
        match self.claim() {
            Ok(()) => true,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
            Err(_) => {
                let gone = self.closed_dir();
                match std::fs::rename(&self.dir, &gone) {
                    Ok(()) => !gone.join(CLAIM).exists(),
                    Err(e) => e.kind() == ErrorKind::NotFound,
                }
            }
        }
    }

    /// Removes the window. The directory is renamed first, so an update that begins meanwhile
    /// finds no window instead of an unclaimed one.
    pub fn remove(self) {
        let gone = self.closed_dir();
        let _ = std::fs::rename(&self.dir, &gone);
        let _ = std::fs::remove_dir_all(gone);
    }

    fn closed_dir(&self) -> PathBuf {
        self.dir.with_extension("closed")
    }

    fn claim(&self) -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.dir.join(CLAIM))
            .map(|_| ())
    }
}

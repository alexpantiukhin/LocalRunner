//! The lifecycle lock of a runner: a file outside its directory that a runner holds shared for
//! as long as it runs and `runner delete` takes alone while it removes that directory.

use crate::os_service::{runner_service, Os};
use crate::paths::Layout;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;

const DIR: &str = "runner-locks";

/// A held lifecycle lock; dropping it releases it.
#[derive(Debug)]
pub struct RunnerLock {
    _file: Option<File>,
}

impl Drop for RunnerLock {
    fn drop(&mut self) {
        if let Some(file) = &self._file {
            let _ = file.unlock();
        }
    }
}

fn open(layout: &Layout, name: &str) -> io::Result<File> {
    let dir = layout.root.join(DIR);
    let path = dir.join(name);
    let made = std::fs::create_dir_all(&dir).and_then(|()| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
    });
    match made {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => File::open(&path).map_err(|_| e),
        other => other,
    }
}

fn failed(name: &str, e: &dyn std::fmt::Display) -> String {
    format!("runner {name}: its lock file in {DIR}/ cannot be used: {e}")
}

/// What a start does when the lock file cannot be opened. Only a runner installed as an OS
/// service, whose Windows account has no rights there, goes on without the lock: `runner delete`
/// refuses such a runner, so nothing can remove its directory meanwhile. Every other start fails.
pub fn unopened(
    layout: &Layout,
    name: &str,
    error: io::Error,
    service_installed: bool,
) -> Result<RunnerLock, String> {
    if error.kind() != io::ErrorKind::PermissionDenied {
        return Err(failed(name, &error));
    }
    if service_installed {
        eprintln!("warning: {}", failed(name, &error));
        return Ok(RunnerLock { _file: None });
    }
    Err(format!(
        "{}; a runner does not start without its lock: give this account read access to {}, or write access to {} when that file is not there yet",
        failed(name, &error),
        layout.root.join(DIR).join(name).display(),
        layout.root.join(DIR).display()
    ))
}

/// The lock a starting runner holds for its lifetime; refused while a delete holds it and, but
/// for a service runner (see [`unopened`]), when the lock file cannot be opened.
pub fn for_start(layout: &Layout, name: &str) -> Result<RunnerLock, String> {
    let file = match open(layout, name) {
        Ok(file) => file,
        Err(e) => {
            let service = runner_service::installed(Os::current(), name);
            return unopened(layout, name, e, service);
        }
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(RunnerLock { _file: Some(file) }),
        Err(TryLockError::WouldBlock) => Err(format!("runner {name} is being deleted")),
        Err(TryLockError::Error(e)) => Err(failed(name, &e)),
    }
}

/// The lock of `runner delete`; refused while a runner holds it.
pub fn for_delete(layout: &Layout, name: &str) -> Result<RunnerLock, String> {
    let file =
        open(layout, name).map_err(|e| format!("{}; nothing was deleted", failed(name, &e)))?;
    match file.try_lock() {
        Ok(()) => Ok(RunnerLock { _file: Some(file) }),
        Err(TryLockError::WouldBlock) => Err(format!(
            "runner {name} runs or is being deleted by another command; nothing was deleted"
        )),
        Err(TryLockError::Error(e)) => Err(format!("{}; nothing was deleted", failed(name, &e))),
    }
}

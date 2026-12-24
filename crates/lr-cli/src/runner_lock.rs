//! The lifecycle lock of a runner: a file outside its directory that a runner holds shared for
//! as long as it runs and `runner delete` takes alone while it removes that directory.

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

/// What a start does when the lock file cannot be opened.
pub fn unopened(
    _layout: &Layout,
    name: &str,
    error: io::Error,
    _service_installed: bool,
) -> Result<RunnerLock, String> {
    if error.kind() == io::ErrorKind::PermissionDenied {
        eprintln!("warning: {}", failed(name, &error));
        return Ok(RunnerLock { _file: None });
    }
    Err(failed(name, &error))
}

/// The lock a starting runner holds for its lifetime; refused while a delete holds it. An
/// account that may not open the lock file starts without it, with a warning: a runner as a
/// Windows service has no rights there, and `runner delete` refuses such a runner anyway.
pub fn for_start(layout: &Layout, name: &str) -> Result<RunnerLock, String> {
    let file = match open(layout, name) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("warning: {}", failed(name, &e));
            return Ok(RunnerLock { _file: None });
        }
        Err(e) => return Err(failed(name, &e)),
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

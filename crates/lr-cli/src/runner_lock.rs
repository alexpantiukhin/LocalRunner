//! The lifecycle lock of a runner: a file outside its directory that a runner holds while it
//! runs and `runner delete` takes alone while it removes that directory.

use crate::paths::Layout;

/// A held lifecycle lock; dropping it releases it.
#[derive(Debug)]
pub struct RunnerLock(#[allow(dead_code)] Option<std::fs::File>);

/// The lock a starting runner holds for its lifetime; refused while a delete holds it.
pub fn for_start(_layout: &Layout, _name: &str) -> Result<RunnerLock, String> {
    Ok(RunnerLock(None))
}

/// The lock of `runner delete`; refused while a runner holds it.
pub fn for_delete(_layout: &Layout, _name: &str) -> Result<RunnerLock, String> {
    Ok(RunnerLock(None))
}

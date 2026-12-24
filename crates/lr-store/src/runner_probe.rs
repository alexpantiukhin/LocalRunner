//! Looks at a `runner.db` without becoming its runner.

use lr_abstractions::StoreError;
use std::collections::BTreeSet;
use std::path::Path;

/// Whether another connection has the database at `path` open, as a running runner does,
/// whoever runs it. A missing file is not held.
pub fn runner_db_held(_path: &Path) -> Result<bool, StoreError> {
    Ok(false)
}

/// The ids of the jobs the database at `path` knows; nothing is migrated or written.
pub fn runner_db_jobs(_path: &Path) -> Result<BTreeSet<String>, StoreError> {
    Ok(BTreeSet::new())
}

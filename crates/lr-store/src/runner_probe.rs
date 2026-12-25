//! Looks at a `runner.db` without becoming its runner.

use lr_abstractions::StoreError;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn open(path: &Path) -> Result<Option<Connection>, StoreError> {
    if !path.try_exists().map_err(|e| failed(path, &e))? {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| failed(path, &e))?;
    conn.busy_timeout(Duration::ZERO)
        .map_err(|e| failed(path, &e))?;
    Ok(Some(conn))
}

fn failed(path: &Path, e: &dyn std::fmt::Display) -> StoreError {
    StoreError::Io(format!("{}: {e}", path.display()))
}

/// Whether another connection has the database at `path` open, as a running runner does,
/// whoever runs it. A missing file and one that is not a database are not held.
pub fn runner_db_held(path: &Path) -> Result<bool, StoreError> {
    let Some(conn) = open(path)? else {
        return Ok(false);
    };
    let alone = conn
        .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |_| Ok(()))
        .and_then(|()| conn.execute_batch("BEGIN EXCLUSIVE; COMMIT"));
    match alone {
        Ok(()) => Ok(false),
        Err(e) => match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Ok(true),
            Some(ErrorCode::NotADatabase) => Ok(false),
            _ => Err(failed(path, &e)),
        },
    }
}

/// Per job the database at `path` knows, the last sequence it queued and the last it received.
pub type JobRecords = BTreeMap<String, (i64, i64)>;

/// The job records of the database at `path`; nothing is migrated or written.
pub fn runner_db_jobs(path: &Path) -> Result<JobRecords, StoreError> {
    let Some(conn) = open(path)? else {
        return Ok(JobRecords::new());
    };
    let read = || -> rusqlite::Result<JobRecords> {
        let tables: u32 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('runner_outbox', 'runner_recv')",
            [],
            |r| r.get(0),
        )?;
        if tables < 2 {
            return Ok(JobRecords::new());
        }
        let mut stmt = conn.prepare(
            "SELECT job_id, MAX(queued), MAX(received) FROM (              SELECT job_id, seq AS queued, 0 AS received FROM runner_outbox UNION ALL              SELECT job_id, 0, recv_seq FROM runner_recv) GROUP BY job_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect()
    };
    match read() {
        Ok(jobs) => Ok(jobs),
        Err(e) if e.sqlite_error_code() == Some(ErrorCode::NotADatabase) => Ok(JobRecords::new()),
        Err(e) => Err(failed(path, &e)),
    }
}

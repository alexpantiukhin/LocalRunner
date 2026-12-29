//! The file that names the frozen listeners. It is written before a listener is stopped, so
//! whoever starts after a crash finds every listener that may still be frozen.

use lr_core::Timestamp;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// One listener that is frozen or about to be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frozen {
    /// Name of the unmanaged runner.
    pub runner: String,
    /// Its directory.
    pub dir: PathBuf,
    /// Pid of the listener.
    pub pid: u32,
    /// Start fingerprint of the listener.
    pub start: u64,
    /// When it was frozen.
    pub since: Timestamp,
}

#[derive(Default, Serialize, Deserialize)]
struct Record {
    frozen: Vec<Frozen>,
}

/// The listeners `path` names; none when there is no such file.
pub fn read(path: &Path) -> Result<Vec<Frozen>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    serde_json::from_slice::<Record>(&bytes)
        .map(|record| record.frozen)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Makes `path` name exactly `frozen`; with none the file is removed. What was written is on the
/// disk when this returns.
pub fn write(path: &Path, frozen: &[Frozen]) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if frozen.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(fail(e)),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let record = Record {
        frozen: frozen.to_vec(),
    };
    let text = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    crate::config_edit::replace_text(path, &text, |temp| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(temp)?
            .sync_all()
    })?;
    sync_dir(path).map_err(fail)
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> std::io::Result<()> {
    path.parent()
        .map_or(Ok(()), |dir| std::fs::File::open(dir)?.sync_all())
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

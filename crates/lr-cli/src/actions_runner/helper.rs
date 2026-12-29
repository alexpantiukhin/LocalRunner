//! The helper process: runs under the OS user of the unmanaged runners, follows the broker of this
//! machine and keeps the listeners of those that must not take new work frozen. Whatever ends it, no
//! listener stays frozen: it lets go what it holds when it stops or loses the broker, and whoever
//! comes next lets go what a killed one left.

use super::ProcessTable;
use crate::broker_local::BrokerLink;
use crate::paths::Layout;
use lr_abstractions::Clock;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long the helper waits before it dials a broker again that is gone or not there.
pub const RETRY: Duration = Duration::from_secs(5);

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
    _file: File,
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

    /// Takes the place of the helper for a process of version `version`; `None` when another has it.
    pub fn hold(&self, _version: &str) -> Result<Option<Hold>, String> {
        Err("not implemented".into())
    }

    /// Whether a helper runs.
    pub fn runs(&self) -> bool {
        false
    }

    /// What the running helper said about itself.
    pub fn info(&self) -> Option<Info> {
        None
    }
}

/// Runs the helper until `stop`; `false` when another one runs already.
pub async fn run_with<F>(
    _files: &HelperFiles,
    _table: Arc<dyn ProcessTable>,
    _clock: Arc<dyn Clock>,
    _connect: impl FnMut() -> F,
    _say: &mut (dyn FnMut(String) + Send),
    _stop: impl Future<Output = ()>,
) -> Result<bool, String>
where
    F: Future<Output = Result<BrokerLink, String>>,
{
    Err("not implemented".into())
}

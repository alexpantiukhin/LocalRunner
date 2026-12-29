//! Setting the helper up, starting and stopping it from the commands that need it.

use super::helper::HelperFiles;
use super::ProcessTable;
use crate::commands::upgrade_hooks::Registrations;
use crate::os_service::plans::AutostartInputs;
use crate::os_service::System;
use crate::paths::Layout;
use crate::render::Level;
use lr_abstractions::Clock;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// What the commands ask of this machine about the helper.
pub trait HelperHost: Send + Sync {
    /// Whether this process runs in a container.
    fn in_container(&self) -> bool;
    /// The OS user, other than this one, that owns the runner directory `dir`.
    fn other_user(&self, dir: &Path) -> Option<String>;
    /// Sets the helper of `layout` up with the binary `exe` and starts it; what was done.
    fn turn_on(&self, layout: &Layout, exe: &Path) -> Result<Vec<String>, String>;
    /// Stops the helper of `layout`, removes its autostart entry and lets every listener go.
    fn turn_off(&self, layout: &Layout) -> Result<Vec<String>, String>;
}

/// Stops the helper of `files` within `within` and lets go what it left frozen; what was let go.
pub fn stop(
    _files: &HelperFiles,
    _table: Arc<dyn ProcessTable>,
    _clock: Arc<dyn Clock>,
    _within: Duration,
) -> Result<Vec<String>, String> {
    Ok(vec!["not implemented".into()])
}

/// Installs and starts the helper of `inputs`; `false` when it runs already.
pub fn turn_on(
    _files: &HelperFiles,
    _inputs: &AutostartInputs,
    _system: &dyn System,
    _definition: Option<&str>,
    _version: &str,
    _within: Duration,
) -> Result<bool, String> {
    Err("not implemented".into())
}

/// Sets the helper up after an upgrade for the registrations `found`; the lines for the report.
pub fn after_upgrade(
    _host: &dyn HelperHost,
    _layout: &Layout,
    _exe: &Path,
    _found: &Registrations,
) -> Vec<(Level, String)> {
    vec![(Level::Fail, "not implemented".into())]
}

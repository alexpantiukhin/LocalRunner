//! The profiles of a project as a table, with the values the hub sets over them.

use crate::commands::profile_summary::ArgSummary;
use lr_core::{LayerFile, ProfileFile};

/// One resource of one profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Cell {
    /// The value in force.
    pub value: Option<u64>,
    /// The value of the repository.
    pub repo: Option<u64>,
    /// Whether the hub sets the value.
    pub hub: bool,
}

/// One profile of the table.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProfileRow {
    /// Profile name.
    pub name: String,
    /// `command`, `N steps` or `zone steps`.
    pub runs: String,
    /// Job timeout in seconds.
    pub timeout_s: Cell,
    /// Memory in MB.
    pub mem_mb: Cell,
    /// CPU count.
    pub cpu: Cell,
    /// Disk in MB.
    pub disk_mb: Cell,
    /// Zones the profile may run in.
    pub zones: Vec<String>,
    /// Tags.
    pub tags: Vec<String>,
    /// Arguments.
    pub args: Vec<ArgSummary>,
    /// Why the profile cannot be used.
    pub error: Option<String>,
}

/// The rows of `file` under `layer`, by name.
pub fn rows(file: &ProfileFile, layer: Option<&LayerFile>) -> Vec<ProfileRow> {
    todo!("{}{layer:?}", file.profiles.len())
}

/// The rows as aligned text.
pub fn text(rows: &[ProfileRow]) -> String {
    todo!("{}", rows.len())
}

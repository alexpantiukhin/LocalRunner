use crate::model::Zone;
use crate::profile::{Profile, StepSpec};
use serde::Serialize;

/// The commands of one block of a profile with the runners that really take them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandRow {
    /// The block: `common`, `zone lan`, `variant win` or `platform ios`.
    pub variant: String,
    /// The zones it serves, nearest first; empty when other blocks take all of its runners.
    pub zones: Vec<Zone>,
    /// The platforms it serves; empty for any.
    pub os: Vec<String>,
    /// The platforms whose runners a variant tried before this block takes.
    pub os_except: Vec<String>,
    /// The other conditions, one line each: `tags`, `programs` and `runner` of the filter, the
    /// programs required instead of those of the profile, the variants tried first.
    pub conditions: Vec<String>,
    /// The steps with the command templates as the file has them.
    pub steps: Vec<StepSpec>,
}

/// The commands of a profile as rows.
pub fn command_rows(_: &Profile) -> Vec<CommandRow> {
    Vec::new()
}

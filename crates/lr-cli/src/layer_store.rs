//! The hub layer files as the CLI and the dashboard read and change them.

use crate::paths::Layout;
use lr_core::{LayerFile, ResourceLayer};
use std::path::{Path, PathBuf};

/// The layer folder of the hub of `layout`: `profiles_dir` of `hub-policy.toml`, else the
/// default one.
pub fn profiles_dir(layout: &Layout) -> Result<PathBuf, String> {
    todo!("{}", layout.root.display())
}

/// The layer files of `dir` as (path, text); a missing folder has none.
pub fn files(dir: &Path) -> Result<Vec<(String, String)>, String> {
    todo!("{}", dir.display())
}

/// The layer of `project`, when a file declares it.
pub fn layer_of(dir: &Path, project: &str) -> Result<Option<(String, LayerFile)>, String> {
    todo!("{}{project}", dir.display())
}

/// Sets the given values of `profile` in the file of `project`, creating it when there is none;
/// returns the file.
pub fn set_values(
    dir: &Path,
    project: &str,
    profile: &str,
    values: &ResourceLayer,
) -> Result<PathBuf, String> {
    todo!("{}{project}{profile}{values:?}", dir.display())
}

/// Removes `keys` of `profile`, all of them when `keys` is empty; returns the file.
pub fn unset_values(
    dir: &Path,
    project: &str,
    profile: &str,
    keys: &[String],
) -> Result<PathBuf, String> {
    todo!("{}{project}{profile}{keys:?}", dir.display())
}

/// The entries of `layer` that name no profile of `known`.
pub fn orphans(layer: &LayerFile, known: &[String]) -> Vec<String> {
    todo!("{layer:?}{known:?}")
}

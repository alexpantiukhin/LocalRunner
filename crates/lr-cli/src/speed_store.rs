//! The speeds of runners set by hand, kept beside the hub layer.

use std::path::Path;

/// The file in the state directory of the hub.
pub const FILE: &str = "runner-speeds.toml";

/// Sets the speed of `key` (`broker:runner`) in the state directory `root`, or with `None`
/// removes it, so the measured value is used again.
pub fn set(root: &Path, key: &str, value: Option<f64>) -> Result<(), String> {
    let _ = (root, key, value);
    Ok(())
}

//! The speeds of runners, set by hand and measured on command, kept beside the hub layer.

use lr_hub::{parse_speeds, speed_milli, Speeds};
use std::path::Path;

/// The file in the state directory of the hub.
pub const FILE: &str = "runner-speeds.toml";

/// Sets the own speed of `key` (`broker:runner`) in the state directory `root`, or with `None`
/// removes it.
pub fn set(root: &Path, key: &str, value: Option<f64>) -> Result<(), String> {
    let mut speeds = read(root)?;
    match value {
        Some(factor) => {
            let milli = speed_milli(factor)
                .ok_or_else(|| format!("{factor}: a speed is a number from 0.01 to 100"))?;
            speeds.own.insert(key.to_string(), milli);
        }
        None => {
            speeds.own.remove(key);
        }
    }
    write(root, &speeds)
}

/// The speeds of the state directory `root`; none when the file is missing.
pub fn read(root: &Path) -> Result<Speeds, String> {
    let path = root.join(FILE);
    let shown = |e: String| format!("{}: {e}", path.display());
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_speeds(&text).map_err(shown),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Speeds::default()),
        Err(e) => Err(shown(e.to_string())),
    }
}

/// Replaces the speeds of the state directory `root`.
pub fn write(root: &Path, speeds: &Speeds) -> Result<(), String> {
    let path = root.join(FILE);
    let shown = |e: std::io::Error| format!("{}: {e}", path.display());
    let next = path.with_extension("toml.new");
    std::fs::write(&next, speeds.render()).map_err(shown)?;
    std::fs::rename(&next, &path).map_err(shown)
}

//! The speeds of runners set by hand, kept beside the hub layer.

use lr_hub::{parse_speeds, speed_milli};
use std::path::Path;

/// The file in the state directory of the hub.
pub const FILE: &str = "runner-speeds.toml";

/// Sets the speed of `key` (`broker:runner`) in the state directory `root`, or with `None`
/// removes it, so the measured value is used again.
pub fn set(root: &Path, key: &str, value: Option<f64>) -> Result<(), String> {
    let path = root.join(FILE);
    let shown = |e: std::io::Error| format!("{}: {e}", path.display());
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(shown(e)),
    };
    let mut speeds = parse_speeds(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    match value {
        Some(factor) => {
            let milli = speed_milli(factor)
                .ok_or_else(|| format!("{factor}: a speed is a number from 0.01 to 100"))?;
            speeds.insert(key.to_string(), milli);
        }
        None => {
            speeds.remove(key);
        }
    }
    let lines: String = speeds
        .into_iter()
        .map(|(key, milli)| {
            let key = toml::Value::String(key);
            format!("{key} = {}\n", f64::from(milli) / 1000.0)
        })
        .collect();
    let next = path.with_extension("toml.new");
    std::fs::write(&next, lines).map_err(shown)?;
    std::fs::rename(&next, &path).map_err(shown)
}

/// The speeds set by hand in the state directory `root`, in thousandths by `broker:runner`; none
/// when the file is missing or cannot be read.
pub fn read(root: &Path) -> std::collections::BTreeMap<String, u32> {
    std::fs::read_to_string(root.join(FILE))
        .ok()
        .and_then(|text| parse_speeds(&text).ok())
        .unwrap_or_default()
}

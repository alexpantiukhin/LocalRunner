use std::collections::BTreeMap;

/// The speeds set by hand of the text of `runner-speeds.toml`, in thousandths by
/// `broker:runner`.
pub fn parse_speeds(text: &str) -> Result<BTreeMap<String, u32>, String> {
    let _ = text;
    Ok(BTreeMap::new())
}

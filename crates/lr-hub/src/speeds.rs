use lr_abstractions::BENCH_VERSION;
use lr_proto::{RunnerInfo, RunnerKind};
use std::collections::BTreeMap;

const LOWEST: f64 = 0.01;
const HIGHEST: f64 = 100.0;

/// The speeds set by hand of the text of `runner-speeds.toml`, in thousandths by
/// `broker:runner`.
pub fn parse_speeds(text: &str) -> Result<BTreeMap<String, u32>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.message().to_string())?;
    table
        .into_iter()
        .map(|(key, value)| {
            let factor = value
                .as_float()
                .or_else(|| value.as_integer().map(|v| v as f64));
            match factor.and_then(speed_milli) {
                Some(milli) => Ok((key, milli)),
                None => Err(format!(
                    "{key}: a speed is a number from {LOWEST} to {HIGHEST}"
                )),
            }
        })
        .collect()
}

/// A speed set by hand in thousandths; `None` outside the range of 0.01 to 100.
pub fn speed_milli(factor: f64) -> Option<u32> {
    (LOWEST..=HIGHEST)
        .contains(&factor)
        .then(|| (factor * 1000.0).round() as u32)
}

pub(crate) fn fill(
    runners: &mut [RunnerInfo],
    broker: &str,
    hub_score: u64,
    manual: &BTreeMap<String, u32>,
) {
    for runner in runners {
        if runner.kind == Some(RunnerKind::Unmanaged) {
            continue;
        }
        let bare = runner.name.strip_prefix("local:").unwrap_or(&runner.name);
        let set = manual.get(&format!("{broker}:{bare}")).copied();
        runner.speed_manual = set.is_some();
        runner.speed_milli = set.or_else(|| {
            let score = runner.caps.core_score?;
            (runner.caps.bench == Some(BENCH_VERSION)).then(|| relative(score, hub_score))
        });
    }
}

fn relative(score: u64, hub: u64) -> u32 {
    let hub = u128::from(hub.max(1));
    let milli = (u128::from(score) * 1000 + hub / 2) / hub;
    u32::try_from(milli.max(1)).unwrap_or(u32::MAX)
}

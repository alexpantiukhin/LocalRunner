use lr_abstractions::BENCH_VERSION;
use lr_core::{speed_milli_of, Requirements};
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

/// Makes the formulas of `req` ready for `broker`: its speeds set by hand, or no formulas for a
/// broker that does not know them.
pub(crate) fn aim(
    req: &mut Requirements,
    broker: &str,
    manual: &BTreeMap<String, u32>,
    knows_formulas: bool,
) {
    if !knows_formulas {
        req.scaling = None;
        return;
    }
    if let Some(scaling) = &mut req.scaling {
        scaling.manual_milli = manual
            .iter()
            .filter_map(|(key, milli)| {
                let runner = key.strip_prefix(broker)?.strip_prefix(':')?;
                Some((runner.to_string(), *milli))
            })
            .collect();
    }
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
            (runner.caps.bench == Some(BENCH_VERSION)).then(|| speed_milli_of(score, hub_score))
        });
    }
}

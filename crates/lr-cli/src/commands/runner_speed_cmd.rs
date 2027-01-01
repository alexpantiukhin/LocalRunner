//! `runner speed`: the speed of a runner set by hand, kept by the hub of this machine.

use crate::commands::view::{known_brokers, read};
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use crate::speed_store;
use lr_core::speed_text;
use lr_hub::speed_milli;
use lr_proto::{ReadReply, ReadRequest};
use std::path::Path;

/// What `runner speed` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Told {
    /// What was stored.
    pub line: String,
    /// Why the value may have no runner to apply to yet.
    pub warning: Option<String>,
}

/// Stores the speed of `target` (`broker:runner`) in the state directory `root` of the hub, or
/// with no `value` removes it; the broker must be known to the hub behind `client`.
pub async fn speed_on(
    root: &Path,
    client: &IpcClient,
    target: &str,
    value: Option<f64>,
) -> Result<Told, String> {
    let (broker, runner) = target
        .split_once(':')
        .filter(|(broker, runner)| !broker.is_empty() && !runner.is_empty())
        .ok_or_else(|| format!("{target}: name the runner as broker:runner"))?;
    let runner = runner.strip_prefix("local:").unwrap_or(runner);
    let milli = match value {
        Some(factor) => Some(
            speed_milli(factor)
                .ok_or_else(|| format!("{factor}: a speed is a number from 0.01 to 100"))?,
        ),
        None => None,
    };
    let known = known_brokers(client).await?;
    let status = known
        .iter()
        .find(|b| b.name == broker)
        .ok_or_else(|| format!("broker {broker} is not known to this hub"))?;
    let listed = match status.available {
        true => match read(client, broker, ReadRequest::Runners).await {
            Ok(ReadReply::Runners { runners, .. }) => Some(
                runners
                    .iter()
                    .any(|r| r.name.strip_prefix("local:").unwrap_or(&r.name) == runner),
            ),
            _ => None,
        },
        false => None,
    };
    let warning = match listed {
        Some(true) => None,
        Some(false) => Some(format!(
            "warning: broker {broker} does not list a runner {runner} now: the speed applies when it appears"
        )),
        None => Some(format!(
            "warning: broker {broker} does not answer: the speed applies when its runner is listed"
        )),
    };
    speed_store::set(root, &format!("{broker}:{runner}"), value)?;
    let line = match milli {
        Some(milli) => format!("speed of {broker}:{runner} set to {}", speed_text(milli)),
        None => format!("speed of {broker}:{runner}: the measured value is used"),
    };
    Ok(Told { line, warning })
}

/// `runner speed` on the hub of `layout`.
pub async fn speed(layout: &Layout, target: &str, value: Option<f64>) -> Result<i32, String> {
    let client = super::jobs::hub(layout).await?;
    let told = speed_on(&layout.root, &client, target, value).await;
    client.close().await;
    let told = told?;
    if let Some(warning) = told.warning {
        eprintln!("{warning}");
    }
    println!("{}", told.line);
    Ok(0)
}

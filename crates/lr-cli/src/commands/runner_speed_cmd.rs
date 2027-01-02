//! `runner speed`: the speeds of runners, measured on command or set by hand, kept by the hub
//! of this machine.

use crate::commands::view::{known_brokers, problem, read};
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use crate::speed_store;
use lr_abstractions::{CoreBench, BENCH_VERSION};
use lr_core::{speed_text, SPEED_ONE};
use lr_hub::{of_this_machine, speed_milli, Speeds, Unit, LOCAL_BROKER};
use lr_proto::{
    BrokerStatus, MeasurementState, ReadReply, ReadRequest, RunnerInfo, RunnerKind, SkippedRunner,
    MEASUREMENT_JOB,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

/// The refusal of a cancel when no broker has a measurement.
pub(crate) const NO_MEASUREMENT: &str = "no speed measurement is waiting or running";

/// What the table shows for a runner whose measurement has not ended, after the value it still
/// has.
pub const WAITING: &str = "waiting";

/// What `runner speed` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Told {
    /// What was stored.
    pub line: String,
    /// Why the value may have no runner to apply to yet.
    pub warning: Option<String>,
}

/// One runner of the table of speeds, as shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    /// `broker:runner`.
    pub runner: String,
    /// The measured speed with its notes, `this machine`, or `-`.
    pub measured: String,
    /// The speed set by hand.
    pub own: Option<String>,
    /// The speed that applies.
    pub speed: String,
    /// Whether the runner is of this machine, which takes no own value.
    pub fixed: bool,
}

/// The speeds of the runners of every broker of a hub.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Table {
    /// The runners, by name.
    pub rows: Vec<Row>,
    /// Brokers that did not answer or cannot measure.
    pub warnings: Vec<String>,
}

impl Table {
    /// The table as `runner speed --measure` prints it.
    pub fn lines(&self) -> Vec<String> {
        let head = ["RUNNER", "MEASURED", "OWN", "SPEED"];
        let cells: Vec<[&str; 4]> = std::iter::once(head)
            .chain(self.rows.iter().map(|r| {
                [
                    r.runner.as_str(),
                    r.measured.as_str(),
                    r.own.as_deref().unwrap_or("-"),
                    r.speed.as_str(),
                ]
            }))
            .collect();
        let width = |i: usize| {
            cells
                .iter()
                .map(|c| c[i].chars().count())
                .max()
                .unwrap_or(0)
        };
        let widths = [width(0), width(1), width(2)];
        cells
            .iter()
            .map(|c| {
                format!(
                    "{:<a$}  {:<b$}  {:<c$}  {}",
                    c[0],
                    c[1],
                    c[2],
                    c[3],
                    a = widths[0],
                    b = widths[1],
                    c = widths[2]
                )
            })
            .collect()
    }
}

fn bare(name: &str) -> &str {
    name.strip_prefix("local:").unwrap_or(name)
}

/// The runners of the brokers that answered.
#[derive(Default)]
struct Listed {
    /// Broker and runner.
    runners: BTreeSet<(String, String)>,
    /// `broker:runner` of those of this machine.
    here: BTreeSet<String>,
}

impl Listed {
    fn add(&mut self, broker: &str, runners: &[RunnerInfo]) {
        for r in runners {
            if r.kind == Some(RunnerKind::Unmanaged) {
                continue;
            }
            let runner = bare(&r.name).to_string();
            if of_this_machine(broker, r) {
                self.here.insert(format!("{broker}:{runner}"));
            }
            self.runners.insert((broker.to_string(), runner));
        }
    }
}

async fn runners_of(client: &IpcClient, broker: &str) -> Result<Vec<RunnerInfo>, String> {
    match read(client, broker, ReadRequest::Runners).await? {
        ReadReply::Runners { runners, .. } => Ok(runners),
        other => Err(problem(broker, &other)),
    }
}

fn silent(broker: &str) -> String {
    format!("warning: broker {broker} does not answer: its runners keep their earlier values")
}

fn no_job(broker: &str) -> String {
    format!("warning: broker {broker} does not answer: it gets no measurement")
}

fn older(broker: &str) -> String {
    format!("warning: broker {broker} is older than queued speed measurement: it gets no measurement; upgrade localrunner on its machine")
}

fn skipped(broker: &str, runner: &SkippedRunner) -> String {
    let key = format!("{broker}:{}", bare(&runner.name));
    match runner.older {
        true => format!("warning: runner {key} is older than speed measurement: it gets no measurement; upgrade localrunner on its machine"),
        false => format!("warning: runner {key} is offline: it gets no measurement"),
    }
}

/// Whether both warnings say that one broker does not answer.
fn same_broker(a: &str, b: &str) -> bool {
    let of = |w: &str| {
        w.split_once(" does not answer")
            .map(|(head, _)| head.to_string())
    };
    of(a).is_some() && of(a) == of(b)
}

/// The stored runners of the brokers in `unheard`, as `broker:runner`.
fn stored_of(speeds: &Speeds, unheard: &BTreeSet<String>) -> BTreeSet<String> {
    speeds
        .own
        .keys()
        .chain(speeds.measured.keys())
        .filter(|key| {
            key.split_once(':')
                .is_some_and(|(broker, _)| unheard.contains(broker))
        })
        .cloned()
        .collect()
}

/// The rows of the `listed` runners and of the `stored` ones of brokers that did not answer.
fn table_of(
    speeds: &Speeds,
    listed: &Listed,
    stored: BTreeSet<String>,
    waiting: &Waiting,
    warnings: Vec<String>,
) -> Table {
    let mut keys = stored;
    keys.extend(
        listed
            .runners
            .iter()
            .map(|(broker, runner)| format!("{broker}:{runner}")),
    );
    let rows = keys
        .into_iter()
        .filter_map(|key| {
            let (broker, runner) = key.split_once(':')?;
            let fixed = listed.here.contains(&key);
            let unit_missing =
                waiting.unit && speeds.unit.is_none() && waiting.brokers.contains(broker);
            let value = match speeds.measured.get(&key) {
                _ if fixed => Some("this machine".to_string()),
                Some(m) if m.stale() => Some(format!("{} stale", speed_text(m.milli))),
                Some(m) => Some(speed_text(m.milli)),
                None => None,
            };
            let pending = match fixed {
                true => waiting.unit,
                false => waiting.runners.contains(&key) || (value.is_none() && unit_missing),
            };
            let measured = match (value, pending) {
                (Some(value), true) => format!("{value}, {WAITING}"),
                (Some(value), false) => value,
                (None, true) => WAITING.to_string(),
                (None, false) => "-".to_string(),
            };
            let own = speeds.own.get(&key).filter(|_| !fixed).copied();
            let applied = speeds.applied(broker, runner).filter(|_| !fixed);
            Some(Row {
                runner: key.clone(),
                measured,
                own: own.map(speed_text),
                speed: speed_text(applied.unwrap_or(SPEED_ONE)),
                fixed,
            })
        })
        .collect();
    Table { rows, warnings }
}

/// The runners a broker has not measured yet, and whether its own machine waits.
#[derive(Default)]
struct Waiting {
    /// `broker:runner`.
    runners: BTreeSet<String>,
    unit: bool,
    /// The brokers that keep a measurement, and so may still give a value.
    brokers: BTreeSet<String>,
}

impl Waiting {
    fn add(&mut self, broker: &str, state: &MeasurementState) {
        let keys = state
            .waiting
            .iter()
            .map(|r| format!("{broker}:{}", bare(r)));
        self.runners.extend(keys);
        self.brokers.insert(broker.to_string());
        self.unit |= broker == LOCAL_BROKER && state.unit_waiting;
    }
}

async fn measurement(
    client: &IpcClient,
    broker: &str,
    queue: bool,
    cancel: bool,
) -> Result<Option<MeasurementState>, String> {
    let request = ReadRequest::Measurement {
        queue,
        unit: queue && broker == LOCAL_BROKER,
        cancel,
    };
    match read(client, broker, request).await? {
        ReadReply::Measurement(state) => Ok(Some(state)),
        ReadReply::Unknown => Ok(None),
        other => Err(problem(broker, &other)),
    }
}

/// The speeds of the runners of every broker of the hub behind `client`, without a measurement.
pub async fn table_on(root: &Path, client: &IpcClient) -> Result<Table, String> {
    let (mut listed, mut unheard) = (Listed::default(), BTreeSet::new());
    let mut waiting = Waiting::default();
    let mut warnings = Vec::new();
    for BrokerStatus {
        name, available, ..
    } in known_brokers(client).await?
    {
        let runners = match available {
            true => runners_of(client, &name).await.ok(),
            false => None,
        };
        match runners {
            Some(runners) => {
                listed.add(&name, &runners);
                if let Ok(Some(state)) = measurement(client, &name, false, false).await {
                    waiting.add(&name, &state);
                }
            }
            None => {
                warnings.push(silent(&name));
                unheard.insert(name);
            }
        }
    }
    let speeds = speed_store::read(root)?;
    let stored = stored_of(&speeds, &unheard);
    Ok(table_of(&speeds, &listed, stored, &waiting, warnings))
}

/// Puts a measurement into the queue of every broker of the hub behind `client` and returns the
/// speeds as they are, without waiting for it. A hub without a broker of its own measures its
/// machine with `bench` at once.
pub async fn measure_on(
    root: &Path,
    client: &IpcClient,
    bench: &dyn CoreBench,
) -> Result<Table, String> {
    speed_store::read(root)?;
    let brokers = known_brokers(client).await?;
    if !brokers.iter().any(|b| b.name == LOCAL_BROKER) {
        let score = bench.score().await;
        let mut speeds = speed_store::read(root)?;
        speeds.unit = Some(Unit {
            score,
            bench: BENCH_VERSION,
        });
        speed_store::write(root, &speeds)?;
    }
    let mut warnings = Vec::new();
    for BrokerStatus {
        name, available, ..
    } in brokers
    {
        if !available {
            warnings.push(no_job(&name));
            continue;
        }
        match measurement(client, &name, true, false).await {
            Ok(Some(state)) => {
                warnings.extend(state.skipped.iter().map(|r| skipped(&name, r)));
            }
            Ok(None) => warnings.push(older(&name)),
            Err(_) => warnings.push(no_job(&name)),
        }
    }
    let mut table = table_on(root, client).await?;
    table
        .warnings
        .retain(|w| !warnings.iter().any(|new| same_broker(w, new)));
    warnings.append(&mut table.warnings);
    table.warnings = warnings;
    Ok(table)
}

/// Drops the measurement of every broker of the hub behind `client`; whether there was one.
pub async fn cancel_on(client: &IpcClient) -> Result<bool, String> {
    let mut cancelled = false;
    for BrokerStatus {
        name, available, ..
    } in known_brokers(client).await?
    {
        if available {
            let state = measurement(client, &name, false, true).await?;
            cancelled |= state.is_some_and(|s| s.cancelled);
        }
    }
    Ok(cancelled)
}

/// Stores the own speed of `target` (`broker:runner`) in the state directory `root` of the hub,
/// or with no `value` removes it; the broker must be known to the hub behind `client`.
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
    let runner = bare(runner);
    let key = format!("{broker}:{runner}");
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
    let runners = match status.available {
        true => runners_of(client, broker).await.ok(),
        false => None,
    };
    let found = runners
        .as_ref()
        .map(|runners| runners.iter().find(|r| bare(&r.name) == runner));
    let here = match found.flatten() {
        Some(info) => of_this_machine(broker, info),
        None => broker == LOCAL_BROKER && !speed_store::read(root)?.own.contains_key(&key),
    };
    if here {
        return Err(format!(
            "{key}: this machine is the unit of speed: its runners are always 1.0 and take no value of their own"
        ));
    }
    let listed = found.map(|r| r.is_some());
    let warning = match listed {
        Some(true) => None,
        Some(false) => Some(format!(
            "warning: broker {broker} does not list a runner {runner} now: the speed applies when it appears"
        )),
        None => Some(format!(
            "warning: broker {broker} does not answer: the speed applies when its runner is listed"
        )),
    };
    speed_store::set(root, &key, value)?;
    let line = match milli {
        Some(milli) => format!("speed of {broker}:{runner} set to {}", speed_text(milli)),
        None => format!("speed of {broker}:{runner}: the own value is removed"),
    };
    Ok(Told { line, warning })
}

/// `runner speed` on the hub of `layout`.
pub async fn speed(
    layout: &Layout,
    target: Option<&str>,
    value: Option<f64>,
    bench: &dyn CoreBench,
) -> Result<i32, String> {
    let client = super::jobs::hub(layout).await?;
    let done = match target {
        Some(target) => speed_on(&layout.root, &client, target, value)
            .await
            .map(|told| {
                if let Some(warning) = told.warning {
                    eprintln!("{warning}");
                }
                vec![told.line]
            }),
        None => measure_on(&layout.root, &client, bench).await.map(|table| {
            table.warnings.iter().for_each(|w| eprintln!("{w}"));
            let mut lines = table.lines();
            if table.rows.iter().any(|r| r.measured.ends_with(WAITING)) {
                lines.push(format!(
                    "the measurement is queued ahead of the waiting orders: `localrunner status` shows it, `localrunner cancel {MEASUREMENT_JOB}` drops it"
                ));
            }
            lines
        }),
    };
    client.close().await;
    done?.iter().for_each(|line| println!("{line}"));
    Ok(0)
}

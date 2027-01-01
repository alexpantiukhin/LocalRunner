//! `runner speed`: the speeds of runners, measured on command or set by hand, kept by the hub
//! of this machine.

use crate::commands::view::{known_brokers, problem, read};
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use crate::speed_store;
use lr_abstractions::CoreBench;
use lr_core::{speed_milli_of, speed_text, SPEED_ONE};
use lr_hub::{of_this_machine, speed_milli, Measurement, Speeds, LOCAL_BROKER};
use lr_proto::{
    BrokerStatus, MeasuredRunner, ReadReply, ReadRequest, RunnerInfo, RunnerKind, StatusFilter,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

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

fn unmeasured(broker: &str) -> String {
    format!("warning: broker {broker} does not answer: its runners count as 1.00 unless they have a value of their own")
}

fn older(broker: &str) -> String {
    format!("warning: broker {broker} is older than speed measurement: its runners count as 1.00; upgrade localrunner on its machine")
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
            let measured = match speeds.measured.get(&key) {
                _ if fixed => "this machine".to_string(),
                Some(m) => {
                    let mut text = speed_text(m.milli);
                    if m.stale() {
                        text.push_str(" stale");
                    } else if m.loaded {
                        text.push_str(" under load");
                    }
                    text
                }
                None => "-".to_string(),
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

/// The speeds of the runners of every broker of the hub behind `client`, without a measurement.
pub async fn table_on(root: &Path, client: &IpcClient) -> Result<Table, String> {
    let (mut listed, mut unheard) = (Listed::default(), BTreeSet::new());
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
            Some(runners) => listed.add(&name, &runners),
            None => {
                warnings.push(silent(&name));
                unheard.insert(name);
            }
        }
    }
    let speeds = speed_store::read(root)?;
    let stored = stored_of(&speeds, &unheard);
    Ok(table_of(&speeds, &listed, stored, warnings))
}

/// What the brokers answered to a measurement.
#[derive(Default)]
struct Answers {
    listed: Listed,
    unheard: BTreeSet<String>,
    warnings: Vec<String>,
    /// Broker, runner, score, benchmark version and whether the broker was busy.
    scores: Vec<(String, String, u64, u16, bool)>,
    local_busy: bool,
}

impl Answers {
    fn lost(&mut self, broker: String) {
        self.warnings.push(unmeasured(&broker));
        self.unheard.insert(broker);
    }

    fn score(&mut self, broker: &str, runners: Vec<MeasuredRunner>, busy: bool) {
        for r in runners {
            let runner = bare(&r.name).to_string();
            if self.listed.here.contains(&format!("{broker}:{runner}")) {
                continue;
            }
            if let (Some(score), Some(bench)) = (r.score, r.bench) {
                let scored = (broker.to_string(), runner, score, bench, busy);
                self.scores.push(scored);
            }
        }
    }

    /// The broker of this machine: only its runners of other machines are measured.
    async fn ask_local(&mut self, client: &IpcClient, name: String) {
        let status = ReadRequest::Status(StatusFilter::default());
        if let Ok(ReadReply::Status(view)) = read(client, &name, status).await {
            self.local_busy =
                view.pool.used_cpu > 0 || view.pool.used_mem_mb > 0 || !view.slots.is_empty();
        }
        let Ok(runners) = runners_of(client, &name).await else {
            return self.lost(name);
        };
        self.listed.add(&name, &runners);
        if !runners.iter().any(|r| r.other_machine) {
            return;
        }
        match read(client, &name, ReadRequest::MeasureSpeeds).await {
            Ok(ReadReply::Speeds { runners, busy }) => self.score(&name, runners, busy),
            Ok(ReadReply::Unknown) => self.warnings.push(older(&name)),
            _ => self.lost(name),
        }
    }

    async fn ask_other(&mut self, client: &IpcClient, name: String) {
        match read(client, &name, ReadRequest::MeasureSpeeds).await {
            Ok(ReadReply::Speeds { runners, busy }) => {
                let listed = runners
                    .iter()
                    .map(|r| (name.clone(), bare(&r.name).to_string()));
                self.listed.runners.extend(listed);
                self.score(&name, runners, busy);
            }
            Ok(ReadReply::Unknown) => {
                self.warnings.push(older(&name));
                match runners_of(client, &name).await {
                    Ok(runners) => self.listed.add(&name, &runners),
                    Err(_) => self.lost(name),
                }
            }
            _ => self.lost(name),
        }
    }
}

async fn ask_brokers(client: &IpcClient) -> Result<Answers, String> {
    let mut answers = Answers::default();
    for BrokerStatus {
        name, available, ..
    } in known_brokers(client).await?
    {
        match name.as_str() {
            _ if !available => answers.lost(name),
            LOCAL_BROKER => answers.ask_local(client, name).await,
            _ => answers.ask_other(client, name).await,
        }
    }
    Ok(answers)
}

/// Measures one core of this machine with `bench` and then of the runners of other machines of
/// every broker of the hub behind `client`, stores the speeds in the state directory `root` and
/// returns them. Values measured earlier are dropped: a runner that did not answer counts as 1.
pub async fn measure_on(
    root: &Path,
    client: &IpcClient,
    bench: &dyn CoreBench,
) -> Result<Table, String> {
    speed_store::read(root)?;
    let here = bench.score().await;
    let answers = ask_brokers(client).await?;
    let mut speeds = speed_store::read(root)?;
    let stored = stored_of(&speeds, &answers.unheard);
    speeds.measured.clear();
    for key in &answers.listed.here {
        speeds.own.remove(key);
    }
    for (broker, runner, score, version, busy) in answers.scores {
        let measured = Measurement {
            milli: speed_milli_of(score, here).clamp(10, 100_000),
            bench: version,
            loaded: busy || answers.local_busy,
        };
        speeds
            .measured
            .insert(format!("{broker}:{runner}"), measured);
    }
    speed_store::write(root, &speeds)?;
    Ok(table_of(&speeds, &answers.listed, stored, answers.warnings))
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
            "{key}: this machine is the unit of speed: its runners are always 1.00 and take no value of their own"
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
            table.lines()
        }),
    };
    client.close().await;
    done?.iter().for_each(|line| println!("{line}"));
    Ok(0)
}

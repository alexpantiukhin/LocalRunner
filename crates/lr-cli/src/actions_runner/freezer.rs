//! Freezes the idle listeners of the runners that must not take new work and lets them run again.
//!
//! A listener stopped after it took a job and before its worker runs loses the job: GitHub ends it
//! as failed after 10 minutes, and a resumed listener may still run the steps of the failed job. So
//! a listener is checked before and right after the stop, and one that has been frozen for
//! [`TOO_LATE`] is resumed only when its log says that it works on no request; else it is killed.

use super::record::{self, Frozen};
use super::{diag, runs_in, ProcessTable, LISTENER, WORKER};
use crate::os_service::Os;
use lr_abstractions::Clock;
use lr_exec::{ControlError, RunState, RunningProcess};
use lr_proto::{Freezable, PausedRunner, UnmanagedKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long a listener that may have a job can have been frozen to be resumed. GitHub ends the job
/// 10 minutes after the listener last renewed it.
pub const TOO_LATE: Duration = Duration::from_secs(9 * 60);

/// What the freezer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The listener is frozen.
    Frozen {
        /// Name of the runner.
        runner: String,
        /// Pid of the listener.
        pid: u32,
    },
    /// The listener runs again.
    Resumed {
        /// Name of the runner.
        runner: String,
        /// Pid of the listener.
        pid: u32,
        /// Why.
        why: String,
    },
    /// The listener was frozen too long and may have a job that GitHub has ended or is about to
    /// end: it was killed, so that the job cannot run.
    Killed {
        /// Name of the runner.
        runner: String,
        /// Pid of the listener.
        pid: u32,
    },
    /// The listener was left running; told once per reason.
    Skipped {
        /// Name of the runner.
        runner: String,
        /// Pid of the listener.
        pid: u32,
        /// Why.
        why: String,
    },
    /// The listener could not be let go and stays in the record; told once per reason.
    Failed {
        /// Name of the runner.
        runner: String,
        /// Pid of the listener.
        pid: u32,
        /// Why.
        error: String,
    },
    /// The record of the frozen listeners could not be read or written.
    Record(String),
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Frozen { runner, pid } => write!(f, "{runner}: listener {pid} is frozen"),
            Event::Resumed { runner, pid, why } => {
                write!(f, "{runner}: listener {pid} runs again: {why}")
            }
            Event::Killed { runner, pid } => write!(
                f,
                "{runner}: listener {pid} was killed: it was frozen too long and may have a job that has failed"
            ),
            Event::Skipped { runner, pid, why } => {
                write!(f, "{runner}: listener {pid} is not frozen: {why}")
            }
            Event::Failed { runner, pid, error } => {
                write!(f, "{runner}: listener {pid} stays frozen: {error}")
            }
            Event::Record(error) => write!(f, "the record of the frozen listeners: {error}"),
        }
    }
}

type Id = (u32, u64);

/// How far one pass over the listeners has got, see [`Freezer::step`].
#[derive(Debug, Default)]
pub struct Round {
    begun: bool,
    over: bool,
    seen: BTreeSet<Id>,
}

/// The frozen listeners of this machine and their record. It resumes what it holds when dropped.
pub struct Freezer {
    os: Os,
    table: Arc<dyn ProcessTable>,
    clock: Arc<dyn Clock>,
    record: PathBuf,
    held: Vec<Frozen>,
    recovered: bool,
    told: BTreeMap<Id, String>,
    denied: BTreeSet<Id>,
}

impl Freezer {
    /// A freezer with the record `record`, which only it writes. The listeners an earlier one left
    /// frozen are let go first, and the events say so.
    pub fn start(
        table: Arc<dyn ProcessTable>,
        clock: Arc<dyn Clock>,
        record: PathBuf,
    ) -> (Freezer, Vec<Event>) {
        let mut freezer = Freezer {
            os: Os::current(),
            table,
            clock,
            record,
            held: Vec::new(),
            recovered: false,
            told: BTreeMap::new(),
            denied: BTreeSet::new(),
        };
        let events = freezer.recover();
        (freezer, events)
    }

    /// The listeners that are frozen now.
    pub fn held(&self) -> &[Frozen] {
        &self.held
    }

    /// Which of `runners` have a listener that can be frozen, and whether it is now.
    pub fn coverage(&self, runners: &[PausedRunner]) -> Vec<Freezable> {
        let processes = self.table.processes();
        let held = |p: &RunningProcess| {
            self.held
                .iter()
                .any(|h| (h.pid, h.start) == (p.pid, p.start))
        };
        runners
            .iter()
            .filter(|r| r.kind == UnmanagedKind::Actions)
            .filter_map(|r| {
                let dir = Path::new(&r.dir);
                let mut frozen = None;
                for p in &processes {
                    if !runs_in(self.os, dir, &p.exe, LISTENER) {
                        continue;
                    }
                    if held(p) {
                        frozen = Some(true);
                    } else if !self.denied.contains(&(p.pid, p.start))
                        && self.table.state(p.pid, p.start) != RunState::Unknown
                    {
                        frozen = frozen.or(Some(false));
                    }
                }
                Some(Freezable {
                    name: r.name.clone(),
                    frozen: frozen?,
                })
            })
            .collect()
    }

    fn recover(&mut self) -> Vec<Event> {
        match record::read(&self.record) {
            Ok(left) => {
                self.held = left;
                self.recovered = true;
                self.release(|_| Some("it was left frozen by an earlier process".into()))
            }
            Err(e) => vec![Event::Record(e)],
        }
    }

    /// Makes the frozen listeners those of `paused`, the whole set of the broker: lets go the
    /// others and those that got a job, and freezes the idle ones, also those started since the last
    /// call. Nothing is frozen while the record of an earlier process cannot be read.
    pub fn apply(&mut self, paused: &[PausedRunner]) -> Vec<Event> {
        let mut round = Round::default();
        std::iter::from_fn(|| self.step(paused, &mut round))
            .flatten()
            .collect()
    }

    /// One step of [`Freezer::apply`], which is a `round` of them: the first lets go what is to
    /// be let go, and each freezes one listener at most, so a caller can turn to a newer set
    /// between two of them. `None` when the round has nothing left to do.
    pub fn step(&mut self, paused: &[PausedRunner], round: &mut Round) -> Option<Vec<Event>> {
        if round.over {
            return None;
        }
        let first = !std::mem::replace(&mut round.begun, true);
        let mut events = Vec::new();
        if first && !self.recovered {
            events = self.recover();
            if !self.recovered {
                round.over = true;
                return Some(events);
            }
        }
        let wanted: BTreeMap<&str, &Path> = paused
            .iter()
            .filter(|r| r.kind == UnmanagedKind::Actions)
            .map(|r| (r.name.as_str(), Path::new(r.dir.as_str())))
            .collect();
        let os = self.os;
        let processes = self.table.processes();
        if first {
            events.extend(self.release(|held| {
                if wanted.get(held.runner.as_str()) != Some(&held.dir.as_path()) {
                    return Some("the runner may take work".into());
                }
                worker_of(os, &held.dir, &processes)
            }));
            let live: Vec<Id> = processes.iter().map(|p| (p.pid, p.start)).collect();
            self.told.retain(|id, _| live.contains(id));
            self.denied.retain(|id| live.contains(id));
        }
        let held: Vec<Id> = self.held.iter().map(|h| (h.pid, h.start)).collect();
        let next = wanted.into_iter().find_map(|(runner, dir)| {
            let p = processes.iter().find(|p| {
                let id = (p.pid, p.start);
                !held.contains(&id)
                    && !round.seen.contains(&id)
                    && runs_in(os, dir, &p.exe, LISTENER)
            })?;
            Some((runner, dir, p))
        });
        match next {
            Some((runner, dir, p)) => {
                round.seen.insert((p.pid, p.start));
                events.extend(self.freeze(runner, dir, p, &processes));
                Some(events)
            }
            None => {
                round.over = true;
                (!events.is_empty()).then_some(events)
            }
        }
    }

    /// Lets every frozen listener go.
    pub fn resume_all(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        if !self.recovered {
            events = self.recover();
        }
        events.extend(self.release(|_| Some("the freezer stops".into())));
        events
    }

    fn release(&mut self, why: impl Fn(&Frozen) -> Option<String>) -> Vec<Event> {
        let before = self.held.len();
        let mut events = Vec::new();
        for held in std::mem::take(&mut self.held) {
            match self.table.state(held.pid, held.start) {
                RunState::Gone | RunState::Running => continue,
                RunState::Suspended | RunState::Unknown => {}
            }
            match why(&held) {
                Some(why) => events.extend(self.let_go(held, why)),
                None => self.held.push(held),
            }
        }
        if self.held.len() != before {
            events.extend(self.save().err().map(Event::Record));
        }
        events
    }

    fn save(&self) -> Result<(), String> {
        record::write(&self.record, &self.held)
    }

    fn too_late(&self, held: &Frozen) -> bool {
        if self.clock.now().millis_since(held.since) < TOO_LATE.as_millis() as u64 {
            return false;
        }
        match self.table.state(held.pid, held.start) {
            RunState::Suspended => !matches!(diag::open_request(&held.dir), Ok(None)),
            RunState::Unknown => true,
            RunState::Running | RunState::Gone => false,
        }
    }

    fn let_go(&mut self, held: Frozen, why: String) -> Option<Event> {
        let (runner, pid) = (held.runner.clone(), held.pid);
        let (done, event) = if self.too_late(&held) {
            let done = self.table.kill(held.pid, held.start);
            (done, Event::Killed { runner, pid })
        } else {
            let done = self.table.resume(held.pid, held.start);
            (done, Event::Resumed { runner, pid, why })
        };
        match done {
            Ok(()) => {
                self.told.remove(&(held.pid, held.start));
                Some(event)
            }
            Err(ControlError::Gone) => None,
            Err(ControlError::Failed(error) | ControlError::MaybeSuspended(error)) => {
                let event = Event::Failed {
                    runner: held.runner.clone(),
                    pid,
                    error,
                };
                let id = (held.pid, held.start);
                self.held.push(held);
                self.once(id, event)
            }
        }
    }

    fn once(&mut self, id: Id, event: Event) -> Option<Event> {
        let text = event.to_string();
        if self.told.get(&id) == Some(&text) {
            return None;
        }
        self.told.insert(id, text);
        Some(event)
    }

    fn busy(&self, dir: &Path, processes: &[RunningProcess]) -> Option<String> {
        if let Some(why) = worker_of(self.os, dir, processes) {
            return Some(why);
        }
        match diag::open_request(dir) {
            Ok(None) => None,
            Ok(Some(_)) => Some("it works on a job request".into()),
            Err(e) => Some(e),
        }
    }

    fn freeze(
        &mut self,
        runner: &str,
        dir: &Path,
        p: &RunningProcess,
        processes: &[RunningProcess],
    ) -> Vec<Event> {
        let id = (p.pid, p.start);
        let skipped = |why: String| Event::Skipped {
            runner: runner.to_string(),
            pid: p.pid,
            why,
        };
        if let Some(why) = self.busy(dir, processes) {
            return self.once(id, skipped(why)).into_iter().collect();
        }
        let held = Frozen {
            runner: runner.to_string(),
            dir: dir.to_path_buf(),
            pid: p.pid,
            start: p.start,
            since: self.clock.now(),
        };
        self.held.push(held.clone());
        if let Err(e) = self.save() {
            self.held.pop();
            return self.once(id, skipped(e)).into_iter().collect();
        }
        let stopped = self.table.suspend(p.pid, p.start);
        match &stopped {
            Err(ControlError::Failed(_)) => self.denied.insert(id),
            _ => self.denied.remove(&id),
        };
        let why = match stopped {
            Ok(()) => match self.busy(dir, &self.table.processes()) {
                Some(why) => why,
                None => {
                    self.told.remove(&id);
                    return vec![Event::Frozen {
                        runner: runner.to_string(),
                        pid: p.pid,
                    }];
                }
            },
            Err(e) => {
                self.held.pop();
                let mut events: Vec<Event> = Vec::new();
                let unsure = matches!(e, ControlError::MaybeSuspended(_));
                if unsure || self.table.state(p.pid, p.start) == RunState::Suspended {
                    events.extend(self.let_go(held, e.to_string()));
                } else if e != ControlError::Gone {
                    events.extend(self.once(id, skipped(e.to_string())));
                }
                events.extend(self.save().err().map(Event::Record));
                return events;
            }
        };
        self.held.pop();
        let mut events: Vec<Event> = self.let_go(held, why).into_iter().collect();
        events.extend(self.save().err().map(Event::Record));
        events
    }
}

impl Drop for Freezer {
    fn drop(&mut self) {
        self.release(|_| Some("the freezer stops".into()));
    }
}

fn worker_of(os: Os, dir: &Path, processes: &[RunningProcess]) -> Option<String> {
    processes
        .iter()
        .find(|p| runs_in(os, dir, &p.exe, WORKER))
        .map(|p| format!("it runs a job ({WORKER} {})", p.pid))
}

//! The speed measurement the broker keeps in its own queue: it goes ahead of every waiting order,
//! starts when no job runs and nothing holds the pool, and asks the runners one after another.
//! While it is there the planner starts nothing.

use super::conn::{Command, ConnId};
use super::{Client, Engine, Role};
use lr_core::{JobId, JobState, Plan, Timestamp, Wait};
use lr_proto::{
    BrokerToHub, BrokerToRunner, JobSummary, MeasurementState, QueueEvent, ReasonCode, RunningView,
    SkippedRunner, SpeedScore, SpeedScores, MEASUREMENT_JOB,
};
use std::collections::{BTreeSet, VecDeque};

/// How long a runner, or the own benchmark, has to answer.
const MEASURE_WAIT_S: u64 = 20;

/// What is measured: a runner by name, or with `None` the machine of the broker.
type Target = Option<String>;

pub(crate) struct Measurement {
    by: String,
    queued_at: Timestamp,
    unit: bool,
    every: bool,
    run: Option<Run>,
}

struct Run {
    started_at: Timestamp,
    todo: VecDeque<Target>,
    at: Option<Target>,
    attempt: u64,
    until: Timestamp,
    covered: BTreeSet<Target>,
}

impl Engine {
    pub(crate) fn runs_elsewhere(&self, name: &str) -> bool {
        self.runners.get(name).is_some_and(|slot| {
            slot.persisted
                && slot
                    .elsewhere
                    .unwrap_or_else(|| self.gate.as_ref().is_some_and(|g| g.allows(name)))
        })
    }

    /// The runners a measurement takes and those it leaves out.
    fn targets(&self, unit: bool, every: bool) -> (Vec<String>, Vec<SkippedRunner>) {
        let (mut taken, mut skipped) = (Vec::new(), Vec::new());
        for (name, slot) in &self.runners {
            if unit && !every && !self.runs_elsewhere(name) {
                continue;
            }
            match (slot.conn, slot.wire.bench) {
                (Some(_), Some(_)) => taken.push(name.clone()),
                (conn, _) => skipped.push(SkippedRunner {
                    name: name.clone(),
                    older: conn.is_some(),
                }),
            }
        }
        (taken, skipped)
    }

    fn measurement_state(&self) -> MeasurementState {
        let Some(m) = &self.measurement else {
            return MeasurementState::default();
        };
        let left: Vec<Target> = match &m.run {
            Some(run) => run.at.iter().chain(run.todo.iter()).cloned().collect(),
            None => {
                let unit = (m.unit && self.bench.is_some()).then_some(None);
                let runners = self.targets(m.unit, m.every).0.into_iter().map(Some);
                unit.into_iter().chain(runners).collect()
            }
        };
        MeasurementState {
            pending: true,
            unit_waiting: left.contains(&None),
            waiting: left.into_iter().flatten().collect(),
            cancelled: false,
            skipped: Vec::new(),
        }
    }

    pub(crate) async fn measurement(
        &mut self,
        client: &Client,
        queue: bool,
        unit: bool,
        cancel: bool,
    ) -> MeasurementState {
        if cancel {
            let taken = self.measurement.take();
            let cancelled = taken.is_some();
            if let Some(Some(name)) = taken.and_then(|m| m.run).and_then(|r| r.at) {
                self.unanswered.insert(name);
            }
            if cancelled {
                self.measurement_ended(JobState::Cancelled, Some(ReasonCode::CancelledByUser));
                self.plan().await;
            }
            return MeasurementState {
                cancelled,
                ..MeasurementState::default()
            };
        }
        if !queue {
            return self.measurement_state();
        }
        let (taken, skipped) = self.targets(unit, !unit);
        let own = (unit && self.bench.is_some()).then_some(None);
        let wanted: Vec<Target> = own
            .into_iter()
            .chain(taken.iter().cloned().map(Some))
            .collect();
        match &mut self.measurement {
            Some(m) => {
                m.unit |= unit;
                m.every |= !unit;
                if let Some(run) = &mut m.run {
                    for target in wanted {
                        if run.covered.insert(target.clone()) {
                            run.todo.push_back(target);
                        }
                    }
                }
            }
            None if taken.is_empty() && !(unit && self.bench.is_some()) => {}
            None => {
                self.measurement = Some(Measurement {
                    by: client.label.clone(),
                    queued_at: self.now(),
                    unit,
                    every: !unit,
                    run: None,
                });
                if let Some((summary, _)) = self.measurement_row() {
                    self.publish(
                        None,
                        QueueEvent::JobQueued {
                            job: Box::new(summary),
                        },
                    );
                }
                self.plan().await;
            }
        }
        MeasurementState {
            skipped,
            ..self.measurement_state()
        }
    }

    fn measurement_ended(&self, state: JobState, reason: Option<ReasonCode>) {
        self.publish(
            None,
            QueueEvent::JobFinished {
                job: JobId(MEASUREMENT_JOB.into()),
                state,
                reason,
            },
        );
    }

    /// Starts the waiting measurement once the pool is free, and moves a running one on.
    pub(crate) async fn advance_measurement(&mut self) {
        let Some(mut m) = self.measurement.take() else {
            return;
        };
        let now = self.now();
        if m.run.is_none() {
            if !self.active.is_empty() || !self.reserves.is_empty() {
                self.measurement = Some(m);
                return;
            }
            let unit = (m.unit && self.bench.is_some()).then_some(None);
            let runners = self.targets(m.unit, m.every).0.into_iter().map(Some);
            let todo: VecDeque<Target> = unit.into_iter().chain(runners).collect();
            m.run = Some(Run {
                started_at: now,
                covered: todo.iter().cloned().collect(),
                todo,
                at: None,
                attempt: 0,
                until: now,
            });
        }
        let Some(run) = m.run.as_mut() else {
            return;
        };
        let answers = match &run.at {
            Some(Some(name)) => self.runners.get(name).is_some_and(|s| s.conn.is_some()),
            Some(None) => true,
            None => false,
        };
        if answers && now < run.until {
            self.measurement = Some(m);
            return;
        }
        if let Some(Some(name)) = run.at.take() {
            self.unanswered.insert(name);
        }
        while let Some(target) = run.todo.pop_front() {
            let attempt = self.next_attempt();
            if !self.ask(&target, attempt) {
                continue;
            }
            run.at = Some(target);
            run.attempt = attempt;
            run.until = now.plus_secs(MEASURE_WAIT_S);
            self.measurement = Some(m);
            return;
        }
        self.measurement_ended(JobState::Passed, None);
        self.plan().await;
    }

    /// A number no earlier request of this broker had, also across its restarts.
    fn next_attempt(&mut self) -> u64 {
        self.attempts = (self.attempts + 1).max(self.now().0);
        self.attempts
    }

    fn ask(&mut self, target: &Target, attempt: u64) -> bool {
        match target {
            Some(name) => {
                let Some(conn) = self
                    .runners
                    .get(name)
                    .filter(|s| s.wire.bench.is_some())
                    .and_then(|s| s.conn)
                else {
                    return false;
                };
                self.send(
                    conn,
                    &BrokerToRunner::Measure {
                        attempt: Some(attempt),
                    },
                );
                true
            }
            None => {
                let (Some(bench), Some(commands)) = (self.bench.clone(), self.commands.clone())
                else {
                    return false;
                };
                tokio::spawn(async move {
                    let score = bench.score().await;
                    let _ = commands.send(Command::Scored { score, attempt }).await;
                });
                true
            }
        }
    }

    /// Takes a score when it answers the request the running measurement waits for. An answer
    /// without an attempt from a runner that still owes one to a given up request may be that old
    /// one: it is dropped, and the runner is asked again when it is the one awaited.
    pub(crate) fn measured(
        &mut self,
        target: Target,
        attempt: Option<u64>,
        score: u64,
        bench: u16,
    ) {
        if let (Some(name), None) = (&target, attempt) {
            if self.unanswered.remove(name) {
                self.ask_again(&target);
                return;
            }
        }
        let Some(run) = self.measurement.as_mut().and_then(|m| m.run.as_mut()) else {
            return;
        };
        if run.at.as_ref() != Some(&target) || attempt.is_some_and(|a| a != run.attempt) {
            return;
        }
        run.at = None;
        self.scores.insert(target.clone(), (score, bench));
        let scores = SpeedScores {
            scores: vec![SpeedScore {
                runner: target,
                score,
                bench,
            }],
        };
        let message = BrokerToHub::SpeedScores(scores);
        let hubs: Vec<ConnId> = self
            .conns
            .iter()
            .filter(|(_, c)| matches!(c.role, Role::Hub(_)))
            .map(|(id, _)| *id)
            .collect();
        for conn in hubs {
            self.send(conn, &message);
        }
    }

    fn ask_again(&mut self, target: &Target) {
        let awaited = |m: &Measurement| {
            m.run
                .as_ref()
                .is_some_and(|r| r.at.as_ref() == Some(target))
        };
        if !self.measurement.as_ref().is_some_and(awaited) {
            return;
        }
        let attempt = self.next_attempt();
        if !self.ask(target, attempt) {
            return;
        }
        let until = self.now().plus_secs(MEASURE_WAIT_S);
        if let Some(run) = self.measurement.as_mut().and_then(|m| m.run.as_mut()) {
            run.attempt = attempt;
            run.until = until;
        }
    }

    /// Tells a hub that has just connected what was measured since the broker started.
    pub(crate) fn tell_scores(&self, conn: ConnId) {
        if self.scores.is_empty() {
            return;
        }
        let scores = self
            .scores
            .iter()
            .map(|(runner, &(score, bench))| SpeedScore {
                runner: runner.clone(),
                score,
                bench,
            })
            .collect();
        self.send(conn, &BrokerToHub::SpeedScores(SpeedScores { scores }));
    }

    /// Takes the starts out of `plan` while a measurement is there.
    pub(crate) fn hold_for_measurement(&self, plan: &mut Plan) {
        if self.measurement.is_none() {
            return;
        }
        let held = std::mem::take(&mut plan.assignments)
            .into_iter()
            .map(|a| (a.job, Wait::Measurement));
        plan.waiting.splice(0..0, held);
        plan.reservation = None;
    }

    /// The measurement as a run of `status`, and whether it runs.
    fn measurement_row(&self) -> Option<(JobSummary, bool)> {
        let m = self.measurement.as_ref()?;
        let run = m.run.as_ref();
        let summary = JobSummary {
            job: JobId(MEASUREMENT_JOB.into()),
            client_label: m.by.clone(),
            state: match run {
                Some(_) => JobState::Running,
                None => JobState::Queued,
            },
            platform: None,
            runner: run.and_then(|r| r.at.clone().flatten()),
            queued_at: m.queued_at,
            started_at: run.map(|r| r.started_at),
            finished_at: None,
            exit_code: None,
            reason: None,
            project: None,
            label: Some("speed measurement".into()),
            profile: None,
            source: None,
            note: None,
            cwd: None,
            timeout_s: None,
            github_run_url: None,
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
            labels: Vec::new(),
            cancelled_by: None,
            zone: None,
            priority: None,
            rule: None,
        };
        Some((summary, run.is_some()))
    }

    pub(crate) fn running_measurement(&self) -> Option<RunningView> {
        let (summary, running) = self.measurement_row()?;
        running.then(|| RunningView {
            summary,
            steps: Vec::new(),
            last_lines: Vec::new(),
            last_output_ago_ms: None,
            requested: None,
            needs: None,
        })
    }

    pub(crate) fn waiting_measurement(&self) -> Option<JobSummary> {
        let (summary, running) = self.measurement_row()?;
        (!running).then_some(summary)
    }
}

use crate::engine::{Due, Engine, Event, EXCLUDE_S, LOCAL_BROKER};
use crate::limits::{Overflow, RECENT_MAX};
use crate::orders::order_payload;
use crate::rank::queue_entry;
use crate::select::{allowed_zones, broker_zone, Attempt, Candidate, Choice, Decision};
use crate::track::{Finished, Stage};
use crate::turns::Turn;
use lr_abstractions::{Level, OutboxKind, StoreError};
use lr_core::{CpuHeld, JobId, JobState, RunnerStage, Timestamp};
use lr_proto::{
    CliReply, DiskRetry, DryRunVerdict, OrderSpec, ProtocolErrorCode, ReasonCode, RejectReason,
    TriedRunner,
};
use crate::speeds::Speeds;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

struct End {
    line: String,
    reply: CliReply,
    state: JobState,
}

fn refused_end(code: ReasonCode, detail: String) -> End {
    End {
        line: crate::logs::rejected_line(&code, &detail),
        reply: CliReply::Rejected { code, detail },
        state: JobState::Cancelled,
    }
}

fn result_end(
    job: &JobId,
    state: JobState,
    exit_code: Option<i32>,
    reason: Option<ReasonCode>,
    cpu_held: Option<CpuHeld>,
) -> End {
    End {
        line: crate::logs::result_line(state, exit_code, reason.as_ref()),
        reply: CliReply::Exit {
            job: job.clone(),
            state,
            exit_code,
            reason,
            cpu_held,
        },
        state,
    }
}

pub(crate) const UP_HINT: &str = "no runner on your installation, start it: localrunner up";

/// The outcome of `work`, or `None` as soon as the order it is done for needs it no longer.
pub(crate) async fn unless_stopped<T>(
    stopped: oneshot::Receiver<()>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = stopped => None,
        done = work => Some(done),
    }
}

fn aimed_at(
    job: &JobId,
    spec: &mut OrderSpec,
    broker: &str,
    speeds: &Speeds,
    knows_formulas: bool,
) -> Option<String> {
    if let Some(retry) = &mut spec.disk_retry {
        retry.avoid = retry.tried_at(broker);
    }
    let mut sent = spec.clone();
    crate::speeds::aim(&mut sent.requirements, broker, speeds, knows_formulas);
    serde_json::to_string(&order_payload(job, &sent)).ok()
}

/// The warning for an order with formulas that goes to a broker of an earlier version: that
/// broker gives it the values of speed 1.
fn formula_warning(spec: &OrderSpec, broker: &str) -> Option<String> {
    spec.requirements.scaling.as_ref().map(|_| {
        format!(
            "warning: broker {broker} is older than speed formulas: runners there get the values of speed 1; upgrade localrunner on its machine"
        )
    })
}

/// The warning for an order that wants its directory for itself and goes to a broker of an
/// earlier version: that broker would run it next to another order of the directory.
fn directory_warning(spec: &OrderSpec, broker: &str) -> Option<String> {
    spec.requirements.exclusive_dir.as_ref().map(|_| {
        format!(
            "warning: broker {broker} is older than the profile key `exclusive_dir`: orders of this directory may run there at the same time; upgrade localrunner on its machine"
        )
    })
}

impl Engine {
    /// `submit --dry-run`: asks the brokers of the order's zones what they would do with it and
    /// answers `reply` with the verdict and the runners looked at. Nothing is stored, no job id
    /// is taken, no broker gets the order.
    pub(crate) fn dry_run(
        &self,
        spec: OrderSpec,
        mut warnings: Vec<String>,
        reply: mpsc::Sender<CliReply>,
    ) {
        let mut choice = self.choice(JobId(String::new()), None, spec.clone(), &Speeds::default());
        choice.patient = true;
        let older = self.older_brokers();
        let plain: BTreeSet<String> = self
            .links
            .iter()
            .filter(|(_, l)| !l.speed_formulas)
            .map(|(n, _)| n.clone())
            .collect();
        tokio::spawn(async move {
            let runners = choice.survey(&spec).await;
            let verdict = match choice.run().await {
                Decision::Chosen {
                    broker,
                    in_directory,
                } => {
                    if in_directory && older.contains(&broker) {
                        warnings.extend(directory_warning(&spec, &broker));
                    }
                    if plain.contains(&broker) {
                        warnings.extend(formula_warning(&spec, &broker));
                    }
                    DryRunVerdict::Accepted { broker }
                }
                Decision::Wait(reason) => DryRunVerdict::Waits { reason },
                Decision::Reject(
                    ReasonCode::Rejected(RejectReason::BrokersUnreachable),
                    detail,
                ) => {
                    DryRunVerdict::Waits {
                        reason: format!(
                            "{detail}; no broker that answered has a fit, so `submit` queues the order and refuses it after its attempts if the others stay silent"
                        ),
                    }
                }
                Decision::Reject(code, detail) => DryRunVerdict::Refused { code, detail },
            };
            let _ = reply
                .send(CliReply::DryRun {
                    spec: Box::new(spec),
                    verdict,
                    runners,
                    warnings,
                })
                .await;
        });
    }

    fn older_brokers(&self) -> BTreeSet<String> {
        self.links
            .iter()
            .filter(|(_, l)| !l.exclusive_dir)
            .map(|(n, _)| n.clone())
            .collect()
    }

    async fn warn_about_directory(&mut self, job: &JobId, broker: &str) {
        let older = self.links.get(broker).is_some_and(|l| !l.exclusive_dir);
        let spec = self.tracks.get(job).and_then(|t| t.spec.as_ref());
        let warning = spec
            .filter(|_| older)
            .and_then(|s| directory_warning(s, broker));
        self.warn_order(job, warning).await;
    }

    async fn warn_about_formulas(&mut self, job: &JobId, broker: &str) {
        let plain = self.links.get(broker).is_some_and(|l| !l.speed_formulas);
        let spec = self.tracks.get(job).and_then(|t| t.spec.as_ref());
        let warning = spec
            .filter(|_| plain)
            .and_then(|s| formula_warning(s, broker));
        self.warn_order(job, warning).await;
    }

    async fn warn_order(&mut self, job: &JobId, warning: Option<String>) {
        let Some(warning) = warning else {
            return;
        };
        let text = format!("=== {warning} ===\n");
        if let Some(intake) = self.tracks.get_mut(job).and_then(|t| t.intake.as_mut()) {
            intake.warnings.push(warning);
        }
        self.log_copy(job, &text).await;
        let reply = CliReply::Output {
            job: job.clone(),
            text,
        };
        self.notify(job, &reply);
    }

    /// The question about `spec` to the brokers connected now, without the `excluded` ones.
    pub(crate) fn choice(
        &self,
        job: JobId,
        gen: Option<u64>,
        mut spec: OrderSpec,
        excluded: &BTreeMap<String, Timestamp>,
    ) -> Choice {
        spec.runner_stages = self.runner_stages(&spec);
        let candidates = self
            .links
            .iter()
            .filter(|(n, _)| !excluded.contains_key(*n))
            .map(|(n, l)| Candidate {
                name: n.clone(),
                zone: broker_zone(n, l.zone),
                out: l.out.clone(),
                variant_programs: l.variant_programs,
                speed_formulas: l.speed_formulas,
            })
            .collect();
        Choice {
            entry: queue_entry(job.clone(), &spec),
            job: gen.map(|gen| (job, gen)),
            policy: self.policy.brokers.clone(),
            req: spec.requirements.clone(),
            probe: Some(Box::new(spec)),
            candidates,
            shared: self.s.clone(),
            patient: false,
            speeds: Default::default(),
        }
    }

    /// The stages the broker of `spec` is to order its runners by, as the policy says now.
    pub(crate) fn runner_stages(&self, spec: &OrderSpec) -> Vec<RunnerStage> {
        let entry = queue_entry(JobId(String::new()), spec);
        self.policy.brokers.preference(&entry).runner_stages()
    }

    /// Puts the order in the line of those that choose a broker: the next one asks the brokers
    /// only after the one before it was sent to its broker, or got none.
    pub(crate) fn start_selection(&mut self, job: &JobId) {
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        if track.spec.is_none() {
            return;
        }
        track.gen = track.gen.wrapping_add(1);
        track.stage = Stage::Selecting;
        track.next_select = None;
        let gen = track.gen;
        self.s.ledger().begin(job.clone(), gen);
        self.await_turn(
            Due::Choice {
                job: job.clone(),
                gen,
                attempt: 1,
            },
            0,
        );
    }

    /// Sends [`Event::Turn`] when the turn of `due` comes. The place in the line is taken after
    /// the pause, so nobody waits for a pausing order.
    pub(crate) fn await_turn(&self, due: Due, pause_s: u64) {
        let (turns, clock, tx) = (self.turns.clone(), self.s.clock.clone(), self.tx.clone());
        let ticket = (pause_s == 0).then(|| turns.ticket());
        tokio::spawn(async move {
            let ticket = match ticket {
                Some(t) => t,
                None => {
                    clock.sleep(Duration::from_secs(pause_s)).await;
                    turns.ticket()
                }
            };
            if let Some(turn) = ticket.wait().await {
                let _ = tx.send(Event::Turn { due, turn }).await;
            }
        });
    }

    /// The order asks the brokers now, in its turn; the receiver ends when [`Engine::stop_asking`]
    /// is called for it.
    pub(crate) fn asks_now(&mut self, job: &JobId) -> oneshot::Receiver<()> {
        let (stop, stopped) = oneshot::channel();
        self.asking = Some((job.clone(), stop));
        stopped
    }

    /// The order is cancelled or over: its questions end at once and the turn passes on.
    pub(crate) fn stop_asking(&mut self, job: &JobId) {
        self.asking.take_if(|(asking, _)| asking == job);
    }

    pub(crate) async fn on_turn(&mut self, due: Due, turn: Turn) {
        match due {
            Due::Choice { job, gen, attempt } => self.choose(job, gen, attempt, turn).await,
            Due::Move { job } => self.ask_move(job, turn),
        }
    }

    fn selecting(&self, job: &JobId, gen: u64) -> bool {
        self.tracks
            .get(job)
            .is_some_and(|t| t.gen == gen && t.stage == Stage::Selecting)
    }

    async fn choose(&mut self, job: JobId, gen: u64, attempt: u32, turn: Turn) {
        if !self.selecting(&job, gen) {
            return;
        }
        let now = self.now();
        let Some(track) = self.tracks.get_mut(&job) else {
            return;
        };
        let Some(spec) = track.spec.clone() else {
            return;
        };
        track.expire_exclusions(now);
        let excluded = track.excluded.clone();
        let last_rejection = track.last_rejection.clone();
        let allowed = allowed_zones(&spec.requirements);
        let choice = self.choice(job.clone(), Some(gen), spec, &excluded);
        let any_allowed = choice.candidates.iter().any(|c| allowed.contains(&c.zone));
        if !any_allowed && !excluded.is_empty() {
            let code = last_rejection.map_or(
                ReasonCode::Rejected(RejectReason::NoMatchingRunner),
                |(code, _)| code,
            );
            let decision = Decision::Reject(code, String::new());
            return self.on_decision(&job, gen, decision).await;
        }
        let tx = self.tx.clone();
        let stopped = self.asks_now(&job);
        tokio::spawn(async move {
            let outcome = unless_stopped(stopped, choice.attempt(attempt)).await;
            let _ = tx
                .send(Event::Selected {
                    job,
                    gen,
                    attempt,
                    outcome,
                    turn,
                })
                .await;
        });
    }

    /// The outcome of one attempt, `None` when it was stopped; without a decision the order takes
    /// a new place in the line after the pause.
    pub(crate) async fn on_selected(
        &mut self,
        job: &JobId,
        gen: u64,
        attempt: u32,
        outcome: Option<Attempt>,
    ) {
        let pause_s = match outcome {
            Some(Attempt::Decided(decision)) => return self.on_decision(job, gen, decision).await,
            Some(Attempt::Again { pause_s }) => pause_s,
            None => return,
        };
        if self.selecting(job, gen) {
            let due = Due::Choice {
                job: job.clone(),
                gen,
                attempt: attempt.saturating_add(1),
            };
            self.await_turn(due, pause_s);
        }
    }

    fn locally_refused(&self) -> Option<String> {
        self.links
            .get(LOCAL_BROKER)
            .and_then(|l| l.refused.as_ref())
            .filter(|e| e.code == ProtocolErrorCode::Unauthorized)
            .map(|e| e.message.clone())
    }

    pub(crate) async fn on_decision(&mut self, job: &JobId, gen: u64, decision: Decision) {
        if !self.selecting(job, gen) {
            return;
        }
        self.move_ended(job);
        let refused = self.locally_refused();
        let scaled = self
            .tracks
            .get(job)
            .and_then(|t| t.spec.as_ref())
            .is_some_and(|s| s.requirements.scaling.is_some());
        let speeds = match scaled {
            true => self.s.speeds().await,
            false => Speeds::default(),
        };
        if !self.selecting(job, gen) {
            return;
        }
        let plain: BTreeSet<String> = self
            .links
            .iter()
            .filter(|(_, l)| !l.speed_formulas)
            .map(|(n, _)| n.clone())
            .collect();
        let stages = self
            .tracks
            .get(job)
            .and_then(|t| t.spec.as_ref())
            .map(|spec| self.runner_stages(spec));
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        let unreachable = ReasonCode::Rejected(RejectReason::BrokersUnreachable);
        let decision = match decision {
            Decision::Reject(code, detail) if code == unreachable && track.tried_on_disk() => {
                Decision::Wait(detail)
            }
            other => other,
        };
        match decision {
            Decision::Chosen {
                broker: name,
                in_directory,
            } => {
                let mut saved = Ok(());
                let restaged = track.spec.as_mut().zip(stages).is_some_and(|(spec, now)| {
                    let old = std::mem::replace(&mut spec.runner_stages, now);
                    old != spec.runner_stages
                });
                if restaged || track.tried_on_disk() || scaled {
                    let knows = !plain.contains(&name);
                    let payload = track
                        .spec
                        .as_mut()
                        .and_then(|s| aimed_at(job, s, &name, &speeds, knows));
                    if let Some(payload) = payload {
                        let now = self.s.clock.now();
                        let store = &self.s.store;
                        saved = store
                            .rebroker(job, OutboxKind::Order, payload, now)
                            .await
                            .map(|_| ());
                    }
                }
                if saved.is_ok() {
                    saved = self.s.store.set_broker(job, Some(&name)).await;
                }
                if let Err(e) = saved {
                    self.s.ledger().release(job, gen);
                    let pause = self.policy.brokers.query_retry_s.max(1);
                    track.stage = Stage::Waiting;
                    track.wait_reason = Some("the broker choice was not saved, retrying".into());
                    track.next_select = Some(self.s.clock.now().plus_secs(pause));
                    self.store_failed("storage failed: broker choice not recorded", job, &e);
                    return;
                }
                track.order.broker = Some(name.clone());
                track.asked_back = 0;
                track.stage = Stage::Sent;
                track.wait_reason = None;
                if in_directory {
                    self.warn_about_directory(job, &name).await;
                }
                self.warn_about_formulas(job, &name).await;
                self.flush(&name).await;
            }
            Decision::Wait(reason) => {
                if let (true, Some(why)) = (track.local_only(), refused) {
                    let code = ReasonCode::Rejected(RejectReason::LocalUserUnknown);
                    return self.final_reject(job, code, why).await;
                }
                track.stage = Stage::Waiting;
                track.wait_reason = Some(reason);
                let pause = self.policy.brokers.query_retry_s.max(1);
                track.next_select = Some(self.s.clock.now().plus_secs(pause));
            }
            Decision::Reject(code, detail) => {
                let detail = self
                    .tracks
                    .get(job)
                    .map_or(detail.clone(), |t| t.rejection_detail(detail));
                if self.tracks.get(job).is_some_and(|t| t.tried_on_disk()) {
                    let line = format!("=== no other runner takes the order: {detail} ===\n");
                    self.log_copy(job, &line).await;
                    let reason = Some(ReasonCode::DiskInsufficient);
                    return self.final_result(job, JobState::Failed, None, reason).await;
                }
                self.final_reject(job, code, detail).await
            }
        }
    }

    pub(crate) async fn local_user_refused(&mut self) {
        let Some(why) = self.locally_refused() else {
            return;
        };
        let jobs: Vec<JobId> = self
            .tracks
            .iter()
            .filter(|(_, t)| t.local_only() && matches!(t.stage, Stage::Selecting | Stage::Waiting))
            .map(|(j, _)| j.clone())
            .collect();
        for job in jobs {
            let code = ReasonCode::Rejected(RejectReason::LocalUserUnknown);
            self.final_reject(&job, code, why.clone()).await;
        }
    }

    pub(crate) async fn retry_after_disk(
        &mut self,
        job: &JobId,
        from: &str,
        runner: &str,
        detail: String,
    ) -> bool {
        self.s.ledger().give_back(job);
        let Some(track) = self.tracks.get(job) else {
            return true;
        };
        if track.cancelled {
            let reason = Some(ReasonCode::CancelledByUser);
            let end = result_end(job, JobState::Cancelled, None, reason, None);
            return self.finish_stored(job, end).await;
        }
        let Some(mut spec) = track.spec.clone() else {
            return true;
        };
        let retry = spec.disk_retry.get_or_insert_with(DiskRetry::default);
        let tried = TriedRunner {
            broker: from.to_string(),
            runner: runner.to_string(),
        };
        if !retry.tried.contains(&tried) {
            retry.tried.push(tried);
        }
        retry.avoid.clear();
        if let Err(e) = self.store_retry(job, &spec).await {
            self.s.diag(
                Level::Error,
                "storage failed: the retry after a disk failure is not recorded, the order ends",
                &[("job", &job.0), ("error", &e)],
            );
            let reason = Some(ReasonCode::DiskInsufficient);
            let end = result_end(job, JobState::Failed, None, reason, None);
            return self.finish_stored(job, end).await;
        }
        if let Some(l) = self.links.get_mut(from) {
            l.forget(job);
        }
        if let Some(track) = self.tracks.get_mut(job) {
            track.spec = Some(spec);
            track.order.broker = None;
            track.order.last_seq = 0;
            track.runner = None;
            track.started_at = None;
            track.wait_reason = None;
            track.last_output.clear();
        }
        let line = format!(
            "=== retry: runner {runner} of broker {from} ran out of disk: {detail}; the order is placed again ===\n"
        );
        self.log_copy(job, &line).await;
        let reply = CliReply::Output {
            job: job.clone(),
            text: line,
        };
        self.notify(job, &reply);
        self.start_selection(job);
        true
    }

    async fn store_retry(&self, job: &JobId, spec: &OrderSpec) -> Result<(), String> {
        let json = serde_json::to_string(spec).map_err(|e| e.to_string())?;
        let payload =
            serde_json::to_string(&order_payload(job, spec)).map_err(|e| e.to_string())?;
        let store = &self.s.store;
        store
            .set_spec(job, &json)
            .await
            .map_err(|e| e.to_string())?;
        store
            .rebroker(job, OutboxKind::Order, payload, self.now())
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub(crate) async fn rebroker(
        &mut self,
        job: &JobId,
        from: &str,
        code: ReasonCode,
        detail: String,
    ) -> bool {
        self.s.ledger().give_back(job);
        let Some(track) = self.tracks.get_mut(job) else {
            return true;
        };
        if track.cancelled {
            let reason = Some(ReasonCode::CancelledByUser);
            let end = result_end(job, JobState::Cancelled, None, reason, None);
            return self.finish_stored(job, end).await;
        }
        let Some(spec) = track.spec.clone().filter(|_| !track.local_only()) else {
            let detail = if track.local_only() {
                format!("{detail}; {UP_HINT}")
            } else {
                detail
            };
            return self.finish_stored(job, refused_end(code, detail)).await;
        };
        let payload = match serde_json::to_string(&order_payload(job, &spec)) {
            Ok(p) => p,
            Err(e) => {
                self.s.diag(
                    Level::Error,
                    "order not serialisable",
                    &[("job", &job.0), ("error", &e.to_string())],
                );
                return false;
            }
        };
        let now = self.s.clock.now();
        if let Err(e) = self
            .s
            .store
            .rebroker(job, OutboxKind::Order, payload, now)
            .await
        {
            self.store_failed("storage failed: order not re-brokered", job, &e);
            return false;
        }
        if let Some(l) = self.links.get_mut(from) {
            l.forget(job);
        }
        let moved = code == ReasonCode::Moved;
        let refused = (!moved).then(|| {
            track
                .excluded
                .insert(from.to_string(), now.plus_secs(EXCLUDE_S));
            track.rejections.push((from.to_string(), detail.clone()));
            let line = format!(
                "=== refused: broker {from} refused the order at intake: {detail}; it is offered there again in {EXCLUDE_S} s ===\n"
            );
            track.last_rejection = Some((code, detail));
            line
        });
        track.order.broker = None;
        track.order.last_seq = 0;
        track.runner = None;
        if moved {
            let line =
                format!("=== moved: {from} gave the order back, it starts elsewhere now ===\n");
            self.log_copy(job, &line).await;
        }
        self.start_selection(job);
        if let Some(line) = refused {
            self.s.diag(
                Level::Info,
                "a broker refused an order at intake",
                &[("job", &job.0), ("broker", from)],
            );
            self.log_copy(job, &line).await;
        }
        true
    }

    async fn finish(&mut self, job: &JobId, end: End) {
        self.announce(job, &end).await;
        if let Err(e) = self.s.store.finish(job).await {
            self.store_failed("storage failed: finished job stays in hub.db", job, &e);
        }
        self.close_track(job, end);
    }

    async fn finish_stored(&mut self, job: &JobId, end: End) -> bool {
        match self.s.store.finish(job).await {
            Ok(()) | Err(StoreError::NotFound(_)) => {}
            Err(e) => {
                self.store_failed(
                    "storage failed: the order given back is not over yet",
                    job,
                    &e,
                );
                return false;
            }
        }
        self.announce(job, &end).await;
        self.close_track(job, end);
        true
    }

    async fn announce(&mut self, job: &JobId, end: &End) {
        self.s.ledger().forget(job);
        self.log_copy(job, &end.line).await;
        let refusal = matches!(end.reply, CliReply::Rejected { .. }).then(|| end.reply.clone());
        self.release_intake(job, refusal);
        self.notify(job, &end.reply);
    }

    fn close_track(&mut self, job: &JobId, end: End) {
        let End { reply, state, .. } = end;
        self.stop_asking(job);
        for l in self.links.values_mut() {
            l.forget(job);
        }
        let Some(track) = self.tracks.remove(job) else {
            return;
        };
        let mut summary = track.summary(state);
        match &reply {
            CliReply::Exit {
                exit_code,
                reason,
                cpu_held,
                ..
            } => {
                summary.cpu_held = *cpu_held;
                summary.exit_code = *exit_code;
                summary.reason = reason.clone();
            }
            CliReply::Rejected { code, .. } => summary.reason = Some(code.clone()),
            _ => {}
        }
        if self.recent.len() >= RECENT_MAX {
            if let Some((old, _)) = self.recent.pop_front() {
                self.s.overflow(
                    Overflow::Result,
                    Level::Debug,
                    "finished job forgotten: more than 1024 results in memory",
                    &[("job", &old.0)],
                );
            }
        }
        self.recent.push_back((
            job.clone(),
            Finished {
                label: track.order.label.clone(),
                os_user: track.order.os_user.clone(),
                summary,
                reply,
            },
        ));
    }

    pub(crate) async fn final_reject(&mut self, job: &JobId, code: ReasonCode, detail: String) {
        self.finish(job, refused_end(code, detail)).await;
    }

    pub(crate) async fn final_result(
        &mut self,
        job: &JobId,
        state: JobState,
        exit_code: Option<i32>,
        reason: Option<ReasonCode>,
    ) {
        self.reported_result(job, state, exit_code, reason, None)
            .await;
    }

    pub(crate) async fn reported_result(
        &mut self,
        job: &JobId,
        state: JobState,
        exit_code: Option<i32>,
        reason: Option<ReasonCode>,
        cpu_held: Option<CpuHeld>,
    ) {
        self.finish(job, result_end(job, state, exit_code, reason, cpu_held))
            .await;
    }
}

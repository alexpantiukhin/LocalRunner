use crate::engine::{
    Engine, Event, EXCLUDE_S, LOCAL_BROKER, MAX_ASKED_BACK, MOVE_CHECK_S, MOVE_PAUSE_S,
};
use crate::limits::{Overflow, RECENT_MAX};
use crate::orders::order_payload;
use crate::rank::queue_entry;
use crate::select::{allowed_zones, broker_zone, Candidate, Choice, Decision};
use crate::track::{Finished, Stage};
use lr_abstractions::{Frame, Level, OutboxKind, StoreError};
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::{
    CliReply, DiskRetry, DryRunVerdict, HubToBroker, OrderSpec, ProtocolErrorCode, ReasonCode,
    RejectReason, TriedRunner, Withdraw,
};
use tokio::sync::mpsc;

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
) -> End {
    End {
        line: crate::logs::result_line(state, exit_code, reason.as_ref()),
        reply: CliReply::Exit {
            job: job.clone(),
            state,
            exit_code,
            reason,
        },
        state,
    }
}

pub(crate) const UP_HINT: &str = "no runner on your installation, start it: localrunner up";

fn aimed_at(job: &JobId, spec: &mut OrderSpec, broker: &str) -> Option<String> {
    let retry = spec.disk_retry.as_mut()?;
    retry.avoid = retry.tried_at(broker);
    serde_json::to_string(&order_payload(job, spec)).ok()
}

impl Engine {
    /// `submit --dry-run`: asks the brokers of the order's zones what they would do with it and
    /// answers `reply` with the verdict and the runners looked at. Nothing is stored, no job id
    /// is taken, no broker gets the order.
    pub(crate) fn dry_run(
        &self,
        spec: OrderSpec,
        warnings: Vec<String>,
        reply: mpsc::Sender<CliReply>,
    ) {
        let candidates: Vec<Candidate> = self
            .links
            .iter()
            .map(|(n, l)| Candidate {
                name: n.clone(),
                zone: broker_zone(n, l.zone),
                out: l.out.clone(),
            })
            .collect();
        let choice = Choice {
            job: None,
            policy: self.policy.brokers.clone(),
            req: spec.requirements.clone(),
            entry: queue_entry(JobId(String::new()), &spec),
            probe: Some(Box::new(spec.clone())),
            candidates,
            shared: self.s.clone(),
        };
        tokio::spawn(async move {
            let runners = choice.survey().await;
            let verdict = match choice.run().await {
                Decision::Chosen(broker) => DryRunVerdict::Accepted { broker },
                Decision::Wait(reason) => DryRunVerdict::Waits { reason },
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

    pub(crate) fn start_selection(&mut self, job: &JobId) {
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        let Some(spec) = track.spec.clone() else {
            return;
        };
        track.gen = track.gen.wrapping_add(1);
        track.stage = Stage::Selecting;
        track.next_select = None;
        track.expire_exclusions(self.s.clock.now());
        let gen = track.gen;
        self.s.ledger().begin(job.clone(), gen);
        let candidates: Vec<Candidate> = self
            .links
            .iter()
            .filter(|(n, _)| !track.excluded.contains_key(*n))
            .map(|(n, l)| Candidate {
                name: n.clone(),
                zone: broker_zone(n, l.zone),
                out: l.out.clone(),
            })
            .collect();
        let allowed = allowed_zones(&spec.requirements);
        let any_allowed = candidates.iter().any(|c| allowed.contains(&c.zone));
        if !any_allowed && !track.excluded.is_empty() {
            let code = track.last_rejection.clone().map_or(
                ReasonCode::Rejected(RejectReason::NoMatchingRunner),
                |(code, _)| code,
            );
            let (tx, job) = (self.tx.clone(), job.clone());
            let decision = Decision::Reject(code, String::new());
            tokio::spawn(async move {
                let _ = tx.send(Event::Selected { job, gen, decision }).await;
            });
            return;
        }
        let choice = Choice {
            job: Some((job.clone(), gen)),
            policy: self.policy.brokers.clone(),
            req: spec.requirements.clone(),
            entry: queue_entry(job.clone(), &spec),
            probe: Some(Box::new(spec)),
            candidates,
            shared: self.s.clone(),
        };
        let (tx, job) = (self.tx.clone(), job.clone());
        tokio::spawn(async move {
            let decision = choice.run().await;
            let _ = tx.send(Event::Selected { job, gen, decision }).await;
        });
    }

    /// Looks for waiting orders that another broker would start now: asks the allowed brokers
    /// about each and gives the order back from the one that holds it (spec 3.1).
    pub(crate) fn check_moves(&mut self, now: Timestamp) {
        let jobs: Vec<JobId> = self
            .tracks
            .iter()
            .filter(|(_, t)| {
                t.stage == Stage::Accepted
                    && !t.cancelled
                    && t.spec.is_some()
                    && !t.local_only()
                    && t.moved_until.is_none_or(|at| at <= now)
                    && t.move_declined.as_deref() != t.order.broker.as_deref()
                    && t.order
                        .broker
                        .as_ref()
                        .and_then(|b| self.links.get(b))
                        .is_some_and(|l| l.out.is_some())
            })
            .map(|(j, _)| j.clone())
            .collect();
        for job in jobs {
            let Some(track) = self.tracks.get_mut(&job) else {
                continue;
            };
            let (Some(spec), Some(from)) = (track.spec.clone(), track.order.broker.clone()) else {
                continue;
            };
            track.moved_until = Some(now.plus_secs(MOVE_CHECK_S));
            track.expire_exclusions(now);
            let gen = track.gen;
            let candidates: Vec<Candidate> = self
                .links
                .iter()
                .filter(|(n, _)| !track.excluded.contains_key(*n))
                .map(|(n, l)| Candidate {
                    name: n.clone(),
                    zone: broker_zone(n, l.zone),
                    out: l.out.clone(),
                })
                .collect();
            let choice = Choice {
                job: None,
                policy: self.policy.brokers.clone(),
                req: spec.requirements.clone(),
                entry: queue_entry(job.clone(), &spec),
                probe: Some(Box::new(spec)),
                candidates,
                shared: self.s.clone(),
            };
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let target = choice.move_target(&from).await;
                let _ = tx
                    .send(Event::MoveTarget {
                        job,
                        gen,
                        from,
                        target,
                    })
                    .await;
            });
        }
    }

    pub(crate) async fn on_move_target(
        &mut self,
        job: &JobId,
        gen: u64,
        from: &str,
        target: Option<String>,
    ) {
        let now = self.now();
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        let Some(target) = target else {
            return;
        };
        if track.gen != gen
            || track.stage != Stage::Accepted
            || track.cancelled
            || track.order.broker.as_deref() != Some(from)
        {
            return;
        }
        let Some(out) = self.links.get(from).and_then(|l| l.out.clone()) else {
            return;
        };
        let msg = HubToBroker::Withdraw(Withdraw { job: job.clone() });
        let Ok(frame) = Frame::json(&msg) else {
            return;
        };
        if out.try_send(frame).is_err() {
            return;
        }
        track.moved_until = Some(now.plus_secs(MOVE_PAUSE_S));
        track.asked_back += 1;
        if track.asked_back >= MAX_ASKED_BACK {
            track.move_declined = Some(from.to_string());
        }
        self.s.diag(
            Level::Info,
            "a waiting order is asked back to start at another broker",
            &[("job", &job.0), ("from", from), ("target", &target)],
        );
    }

    fn locally_refused(&self) -> Option<String> {
        self.links
            .get(LOCAL_BROKER)
            .and_then(|l| l.refused.as_ref())
            .filter(|e| e.code == ProtocolErrorCode::Unauthorized)
            .map(|e| e.message.clone())
    }

    pub(crate) async fn on_decision(&mut self, job: &JobId, gen: u64, decision: Decision) {
        let refused = self.locally_refused();
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        if track.gen != gen || track.stage != Stage::Selecting {
            return;
        }
        let unreachable = ReasonCode::Rejected(RejectReason::BrokersUnreachable);
        let decision = match decision {
            Decision::Reject(code, detail) if code == unreachable && track.tried_on_disk() => {
                Decision::Wait(detail)
            }
            other => other,
        };
        match decision {
            Decision::Chosen(name) => {
                let mut saved = Ok(());
                if track.tried_on_disk() {
                    if let Some(payload) = track.spec.as_mut().and_then(|s| aimed_at(job, s, &name))
                    {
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
            let end = result_end(job, JobState::Cancelled, None, reason);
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
            let end = result_end(job, JobState::Failed, None, reason);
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
            let end = result_end(job, JobState::Cancelled, None, reason);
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
        for l in self.links.values_mut() {
            l.forget(job);
        }
        let Some(track) = self.tracks.remove(job) else {
            return;
        };
        let mut summary = track.summary(state);
        match &reply {
            CliReply::Exit {
                exit_code, reason, ..
            } => {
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
        self.finish(job, result_end(job, state, exit_code, reason))
            .await;
    }
}

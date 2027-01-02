use super::conn::ConnId;
use super::hello::peer_kind;
use super::retry::Retry;
use super::slot::slot_name;
use super::wire::log_pieces;
use super::{Engine, Job};
use crate::policy::CacheShare;
use lr_abstractions::{
    Applied, Frame, Inbound, JobKey, Level, OutboxKind, StepUpdate, StoreError, Usage,
};
use lr_core::{Assignment, JobId, JobState, RunningJob, Timestamp, Wait};
use lr_proto::{
    receive, Ack, Assign, AssignSpec, BrokerToHub, BrokerToRunner, Chunk, JobResult, ProtocolError,
    ProtocolErrorCode, QueueEvent, ReasonCode, Received, RunnerToBroker, StepResult, StepView,
    SHARED_CACHE_CLIENT,
};
use serde_json::Value;

pub(crate) fn with_seq(payload: &str, seq: u64) -> Option<Frame> {
    let mut v: Value = serde_json::from_str(payload).ok()?;
    v.as_object_mut()?.insert("seq".into(), seq.into());
    Frame::json(&v).ok()
}

impl Engine {
    pub(crate) fn wait_text(&self, wait: &Wait) -> String {
        self.wait_text_with(wait, |id| self.public_id(id))
    }

    /// [`Engine::wait_text`] with the jobs it names worded by `named`.
    pub(crate) fn wait_text_with(&self, wait: &Wait, named: impl Fn(&JobId) -> JobId) -> String {
        match wait.clone() {
            Wait::Exclusive { tag, holder } => Wait::Exclusive {
                tag,
                holder: named(&holder),
            },
            Wait::Directory { holder } => Wait::Directory {
                holder: named(&holder),
            },
            Wait::HeadReserved { head, at } => Wait::HeadReserved {
                head: named(&head),
                at,
            },
            other => other,
        }
        .to_string()
    }

    fn order_wait_text(&self, job: &Job, wait: &Wait) -> String {
        let text = self.wait_text(wait);
        let avoid = &job.entry.order.avoid;
        if avoid.is_empty() {
            return text;
        }
        let tried: Vec<&str> = avoid.iter().map(String::as_str).collect();
        format!(
            "retry after {} (not on {}): {text}",
            ReasonCode::DiskInsufficient,
            tried.join(", ")
        )
    }

    pub(crate) fn running_jobs(&self) -> Vec<RunningJob> {
        let mut running: Vec<RunningJob> = self
            .active
            .iter()
            .map(|j| RunningJob {
                entry: j.entry.clone(),
                runner: j.runner.clone().unwrap_or_default(),
                zone: j.zone,
                started_at: j.started_at.unwrap_or(j.assigned_at),
            })
            .collect();
        running.extend(self.reserve_jobs());
        running
    }

    pub(crate) async fn plan(&mut self) {
        let now = self.now();
        let mut queue = std::mem::take(&mut self.queue);
        for job in &mut queue {
            self.limit_scaling(&mut job.entry.order.requirements);
            self.drop_own_speeds(
                &mut job.entry.order.requirements,
                &job.entry.client.endpoint,
            );
        }
        self.queue = queue;
        let plan = self.plan_pass(now);
        self.waits = plan
            .waiting
            .iter()
            .filter_map(|(id, wait)| {
                let job = self.queue.iter().find(|j| &j.internal == id)?;
                Some((job.key.clone(), self.order_wait_text(job, wait)))
            })
            .collect();
        self.wait_codes = plan
            .waiting
            .iter()
            .filter_map(|(id, wait)| {
                let key = self.queue.iter().find(|j| &j.internal == id)?.key.clone();
                Some((key, super::metrics::wait_code(wait)))
            })
            .collect();
        self.slot_wait_reasons = plan
            .waiting
            .iter()
            .filter_map(|(id, wait)| {
                let name = slot_name(id)?.to_string();
                Some((
                    name,
                    (self.wait_text(wait), super::metrics::wait_code(wait)),
                ))
            })
            .collect();
        let waiting_ids: Vec<JobId> = plan.waiting.iter().map(|(id, _)| id.clone()).collect();
        self.tell_slot_waiters(&waiting_ids, now);
        self.evict_idle(plan.waiting.first().map(|(_, w)| w));
        self.note_waits(&plan.waiting);
        self.note_offline(&plan.waiting, now);
        self.note_rules(&plan.waiting);
        let mut again = false;
        for a in plan.assignments {
            again |= self.assign(a, now).await;
        }
        self.report();
        if again {
            Box::pin(self.plan()).await;
        }
    }

    async fn assign(&mut self, a: Assignment, now: Timestamp) -> bool {
        if let Some(name) = slot_name(&a.job) {
            let name = name.to_string();
            return self.grant_slot(&name, now).await;
        }
        self.assign_order(a, now).await;
        false
    }

    async fn assign_order(&mut self, a: Assignment, now: Timestamp) {
        let Some(i) = self.queue.iter().position(|j| j.internal == a.job) else {
            return;
        };
        let Some(conn) = self.runner_conn(&a.runner) else {
            return;
        };
        let origin = self.policy.policy().priority_origin(&self.queue[i].entry);
        let rule = origin.rule.map(|r| r.name);
        let own = self.runners.contains_key(&a.runner).then(|| {
            self.queue[i]
                .entry
                .order
                .requirements
                .for_runner(&a.runner)
                .into_owned()
        });
        let placement = lr_abstractions::Placement {
            zone: Some(a.zone.as_str().to_string()),
            priority: Some(origin.priority),
            rule: rule.clone(),
            runner_os: self
                .runners
                .get(&a.runner)
                .and_then(|slot| slot.wire.os.clone()),
            ran_with: own.as_ref().and_then(|r| r.ran_with()),
        };
        if self
            .store
            .grant_with(&self.queue[i].key, &a.runner, placement)
            .await
            .is_err()
        {
            return;
        }
        self.diag(
            Level::Info,
            "order assigned to a runner",
            &[("job", &self.queue[i].key.job.0), ("runner", &a.runner)],
        );
        let mut job = self.queue.remove(i);
        if let Some(own) = own {
            job.entry.order.requirements = own;
        }
        job.zone = Some(a.zone);
        job.priority = Some(origin.priority);
        job.rule = rule;
        let seq = match self.store.next_seq_to_runner(&job.key).await {
            Ok(seq) => seq,
            Err(e) => {
                self.store_failed(
                    "number the assignment; the run goes back to the queue",
                    &job.key,
                    &e,
                );
                job.runner = Some(a.runner);
                return self.requeue_or_retry(job).await;
            }
        };
        let spec = &job.spec;
        let (steps, code) = if spec.zone_steps.is_empty() {
            (spec.steps.clone(), spec.code.clone())
        } else {
            let steps = spec.zone_steps.get(&a.zone).unwrap_or(&spec.steps).clone();
            let code = if matches!(a.zone, lr_core::Zone::Local | lr_core::Zone::Shared) {
                spec.code.clone()
            } else {
                lr_proto::WireCode::Own
            };
            (steps, code)
        };
        let steps = match self.runners.get(&a.runner) {
            Some(slot) if !spec.variants.is_empty() => spec
                .variants
                .iter()
                .find(|v| {
                    v.when.matches(
                        a.zone,
                        &slot.wire.platforms,
                        &slot.wire.tags,
                        &slot.wire.programs,
                        &slot.wire.program_versions,
                        &a.runner,
                    )
                })
                .map_or(steps, |v| v.steps.clone()),
            _ => steps,
        };
        let mut requirements = job.entry.order.requirements.clone();
        if let Some(slot) = self.runners.get(&a.runner) {
            requirements.programs = requirements
                .programs_for(a.zone, &slot.caps, &a.runner)
                .to_vec();
        }
        requirements.variant_programs.clear();
        let mut sent = steps.clone();
        for step in &mut sent {
            step.timeout_s = requirements.step_timeout_s(step.timeout_s);
        }
        let cache_client = (self.policy.file().cache.share == CacheShare::Project)
            .then(|| SHARED_CACHE_CLIENT.to_string());
        let enforce_limit = self
            .runners
            .get(&a.runner)
            .is_some_and(|s| s.wire.enforce_limit);
        self.send(
            conn,
            &BrokerToRunner::Assign(Assign {
                job: job.key.job.clone(),
                seq,
                spec: Box::new(AssignSpec {
                    client: job.key.client.clone(),
                    project: spec.identity.project.clone(),
                    requirements,
                    steps: sent,
                    secrets: job
                        .entry
                        .order
                        .requirements
                        .secrets
                        .iter()
                        .cloned()
                        .collect(),
                    code,
                    broker_lost_kill_s: Some(self.lost_kill_s()),
                    named_commands: !job.entry.order.requirements.commands.is_empty(),
                    cache_client,
                    limits: self
                        .policy
                        .file()
                        .resources
                        .as_ref()
                        .map(|r| r.wire_for(enforce_limit)),
                    profile: Some(spec.profile.clone()).filter(|p| !p.is_empty()),
                    client_label: Some(job.entry.client.label.clone()).filter(|l| !l.is_empty()),
                }),
            }),
        );
        job.platform_label = Some(self.platform_label(&job));
        self.note_assigned(&job, &a.runner);
        self.observe_wait(&job, now);
        let group = self.policy.policy().group_of(&job.entry.client);
        self.served.record(&group, now);
        job.spec.steps = steps;
        job.runner = Some(a.runner);
        job.assigned_at = now;
        self.waits.remove(&job.key);
        self.wait_codes.remove(&job.key);
        self.active.push(job);
    }

    pub(crate) async fn notify_hub(
        &mut self,
        client: &str,
        job: &JobId,
        kind: OutboxKind,
        msg: &BrokerToHub,
    ) {
        if !self.delivers_to(client, job) {
            return;
        }
        let Ok(payload) = serde_json::to_string(msg) else {
            return;
        };
        let key = JobKey {
            client: client.to_string(),
            job: job.clone(),
        };
        self.push_hub(&key, kind, payload).await;
    }

    pub(crate) async fn push_hub(&mut self, key: &JobKey, kind: OutboxKind, payload: String) {
        let limit = self.outbox_limit();
        let pushed = self
            .store
            .push_result(
                &key.client,
                &key.job,
                kind,
                payload.clone(),
                self.now(),
                limit,
            )
            .await;
        match pushed {
            Ok(Some(seq)) => {
                if let Some(&conn) = self.hubs.get(&key.client) {
                    if let Some(frame) = with_seq(&payload, seq) {
                        self.send_ordered(conn, [frame]);
                    }
                }
            }
            Ok(None) => {}
            Err(e) if kind == OutboxKind::Chunk => self.store_failed(
                "keep a log chunk for the hub; the chunk is dropped",
                key,
                &e,
            ),
            Err(e) => self.retry_later(
                "keep a message for the hub",
                &e,
                Retry::Notify(key.clone(), kind, payload),
            ),
        }
    }

    pub(crate) async fn finish(
        &mut self,
        job: &Job,
        state: JobState,
        exit_code: Option<i32>,
        reason: Option<ReasonCode>,
        detail: Option<String>,
    ) {
        self.finish_with_usage(job, state, exit_code, reason, detail, Usage::default())
            .await
    }

    pub(crate) async fn finish_with_usage(
        &mut self,
        job: &Job,
        state: JobState,
        exit_code: Option<i32>,
        reason: Option<ReasonCode>,
        detail: Option<String>,
        usage: Usage,
    ) {
        let msg = BrokerToHub::JobResult(JobResult {
            job: job.key.job.clone(),
            seq: 0,
            state,
            exit_code,
            reason: reason.clone(),
            detail,
            peak_mem_mb: usage.peak_mem_mb,
            peak_disk_mb: usage.peak_disk_mb,
            cpu_held: usage.cpu_held,
            finished_at: Some(self.now()),
        });
        self.close_run(job, state, reason, &msg).await;
    }

    pub(crate) async fn close_run(
        &mut self,
        job: &Job,
        state: JobState,
        reason: Option<ReasonCode>,
        msg: &BrokerToHub,
    ) {
        self.count_end(job, state);
        let key = &job.key;
        self.notify_hub(&key.client, &key.job, OutboxKind::JobResult, msg)
            .await;
        self.silenced.remove(key);
        self.end_follows(key);
        self.publish(
            Some(&key.client),
            QueueEvent::JobFinished {
                job: key.job.clone(),
                state,
                reason,
            },
        );
    }

    fn ack_runner(&self, conn: ConnId, job: &JobId, seq: u64) {
        self.send(
            conn,
            &BrokerToRunner::Ack(Ack {
                job: job.clone(),
                seq,
            }),
        );
    }

    async fn runner_seq(
        &mut self,
        conn: ConnId,
        runner: &str,
        job: &JobId,
        seq: u64,
    ) -> Option<usize> {
        let found = self
            .active
            .iter()
            .position(|j| j.runner.as_deref() == Some(runner) && &j.key.job == job);
        let Some(i) = found else {
            self.diag(
                Level::Info,
                "late message for a job not assigned to this runner, ignored",
                &[
                    ("runner", runner),
                    ("job", &job.0),
                    ("seq", &seq.to_string()),
                ],
            );
            self.ack_runner(conn, job, seq);
            return None;
        };
        let key = self.active[i].key.clone();
        match self.store.accept_seq(&key, Inbound::Runner, seq).await {
            Ok(true) => Some(i),
            Ok(false) => {
                self.ack_runner(conn, job, seq);
                None
            }
            Err(StoreError::SeqGap { expected, got }) => {
                self.send(
                    conn,
                    &BrokerToRunner::Error(ProtocolError {
                        code: ProtocolErrorCode::SeqGap,
                        message: format!("job {job}: expected seq {expected}, got {got}"),
                        supported: None,
                    }),
                );
                None
            }
            Err(e) => {
                self.store_failed(
                    "record a message seq from the runner; the connection is closed so the runner sends it again",
                    &key,
                    &e,
                );
                self.close(conn);
                None
            }
        }
    }

    pub(crate) async fn on_runner(&mut self, conn: ConnId, name: String, frame: Frame) {
        let Some(kind) = self.conns.get(&conn).map(|c| peer_kind(&c.peer.endpoint)) else {
            return;
        };
        let msg = match receive::<RunnerToBroker>(frame.as_bytes(), kind) {
            Ok(Received::Message(m)) => m,
            Ok(Received::Ignored(_)) => return,
            Err(e) => {
                if let Some(r) = e.refusal() {
                    self.send(conn, &BrokerToRunner::Error(r));
                }
                return;
            }
        };
        let now = self.now();
        match msg {
            RunnerToBroker::Heartbeat { load } => self.runner_heartbeat(&name, load).await,
            RunnerToBroker::Bye(_) => {
                self.runner_gone(&name, "the runner said bye").await;
                self.close(conn);
            }
            RunnerToBroker::Started(s) => {
                let Some(i) = self.runner_seq(conn, &name, &s.job, s.seq).await else {
                    return;
                };
                self.started(i, &name, now).await;
                self.ack_runner(conn, &s.job, s.seq);
            }
            RunnerToBroker::Chunk(c) => {
                let Some(i) = self.runner_seq(conn, &name, &c.job, c.seq).await else {
                    return;
                };
                let key = self.active[i].key.clone();
                self.active[i].last_output_at = Some(now);
                let limit = self.log_limit();
                if let Err(e) = self
                    .store
                    .append_log(&key, c.text.as_bytes(), now, limit)
                    .await
                {
                    self.store_failed(
                        "append a log chunk; the chunk is missing from the stored log",
                        &key,
                        &e,
                    );
                }
                self.feed_follows(&key, c.step, &c.text);
                for piece in log_pieces(&c.text) {
                    let msg = BrokerToHub::Chunk(Chunk {
                        job: c.job.clone(),
                        seq: 0,
                        step: c.step,
                        text: piece.to_string(),
                    });
                    self.notify_hub(&key.client, &key.job, OutboxKind::Chunk, &msg)
                        .await;
                }
                self.ack_runner(conn, &c.job, c.seq);
            }
            RunnerToBroker::StepResult(s) => {
                let Some(i) = self.runner_seq(conn, &name, &s.job, s.seq).await else {
                    return;
                };
                self.step_result(i, &s, now).await;
                self.ack_runner(conn, &s.job, s.seq);
            }
            RunnerToBroker::JobResult(r) => {
                let Some(i) = self.runner_seq(conn, &name, &r.job, r.seq).await else {
                    return;
                };
                let job = self.active.remove(i);
                if r.reason == Some(ReasonCode::DiskInsufficient) {
                    self.distrust_free_disk(&name);
                }
                if r.reason == Some(ReasonCode::RunnerDraining) && job.started_at.is_none() {
                    self.requeue_or_retry(job).await;
                } else {
                    self.job_result(job, &r, now).await;
                }
                self.ack_runner(conn, &r.job, r.seq);
                self.plan().await;
            }
            RunnerToBroker::Ack(a) => self.confirm_assign(&name, &a.job),
            RunnerToBroker::Resume(r) => self.runner_resumed(&name, &r.points, r.incomplete).await,
            RunnerToBroker::Drain { reason } => self.drain(&name, reason).await,
            RunnerToBroker::CapabilitiesUpdate(u) => {
                self.capabilities_update(&name, u.capabilities).await
            }
            RunnerToBroker::ServicesReport(r) => self.services_report(&name, r).await,
            RunnerToBroker::Measured {
                score,
                bench,
                attempt,
            } => self.measured(Some(name), attempt, score, bench),
            RunnerToBroker::Hello(_) | RunnerToBroker::Join(_) => self.send(
                conn,
                &BrokerToRunner::Error(ProtocolError {
                    code: ProtocolErrorCode::Malformed,
                    message: "already registered on this connection".into(),
                    supported: None,
                }),
            ),
            _ => {}
        }
    }

    async fn step_result(&mut self, i: usize, s: &StepResult, now: Timestamp) {
        let key = self.active[i].key.clone();
        let timeout_s = self.active[i]
            .spec
            .steps
            .get(s.ord as usize)
            .map_or(0, |st| {
                self.active[i]
                    .entry
                    .order
                    .requirements
                    .step_timeout_s(st.timeout_s)
            });
        let begun = Timestamp(now.0.saturating_sub(s.duration_ms));
        let not_run = s.state == lr_core::StepState::Skipped
            || (s.duration_ms == 0
                && matches!(
                    s.state,
                    lr_core::StepState::Timeout | lr_core::StepState::Cancelled
                ));
        let started_at =
            (!not_run).then(|| self.active[i].started_at.map_or(begun, |j| begun.max(j)));
        let update = StepUpdate {
            ord: s.ord,
            state: s.state,
            exit_code: s.exit_code,
            started_at,
            finished_at: Some(now),
        };
        match self.store.update_step(&key, update).await {
            Ok(Applied::Changed) => {}
            Ok(Applied::Ignored) => return,
            Err(e) => {
                return self.store_failed(
                    "record a step result; the step stays without a result",
                    &key,
                    &e,
                )
            }
        }
        let msg = BrokerToHub::StepResult(StepResult {
            seq: 0,
            ..s.clone()
        });
        self.notify_hub(&key.client, &key.job, OutboxKind::StepResult, &msg)
            .await;
        self.publish(
            Some(&key.client),
            QueueEvent::StepChanged {
                job: key.job.clone(),
                step: StepView {
                    ord: s.ord,
                    name: s.name.clone(),
                    state: s.state,
                    exit_code: s.exit_code,
                    started_at,
                    finished_at: Some(now),
                    timeout_s,
                },
            },
        );
    }
}

use crate::engine::{refusal, BrokerEvent, Engine, LOCAL_BROKER, MOVE_PAUSE_S};
use crate::limits::Overflow;
use crate::track::Stage;
use lr_abstractions::{Frame, Level, StoreError};
use lr_core::{JobId, JobState};
use lr_proto::{
    Ack, BrokerToHub, CancelOutcome, CliReply, HubToBroker, ProtocolErrorCode, ReasonCode, Resume,
    ResumePoint, Returned,
};

const RESEND_AFTER_S: u64 = 5;
const SEQ_GAP_LIMIT: u32 = 3;

fn sequenced(m: &BrokerToHub) -> Option<(JobId, u64)> {
    match m {
        BrokerToHub::Started(x) => Some((x.job.clone(), x.seq)),
        BrokerToHub::Chunk(x) => Some((x.job.clone(), x.seq)),
        BrokerToHub::StepResult(x) => Some((x.job.clone(), x.seq)),
        BrokerToHub::JobResult(x) => Some((x.job.clone(), x.seq)),
        BrokerToHub::Returned(x) => Some((x.job.clone(), x.seq)),
        BrokerToHub::CancelAck(x) if x.seq > 0 => Some((x.job.clone(), x.seq)),
        _ => None,
    }
}

impl Engine {
    fn send_now(&mut self, name: &str, msg: &HubToBroker) {
        let Some(link) = self.links.get_mut(name) else {
            return;
        };
        let Some(out) = &link.out else {
            return;
        };
        let sent = Frame::json(msg).is_ok_and(|f| out.try_send(f).is_ok());
        if !sent {
            self.s.overflow(
                Overflow::BrokerQueue,
                Level::Warn,
                "send queue to broker full, reconnecting",
                &[("broker", name)],
            );
            link.close();
        }
    }

    pub(crate) fn send_resume(&mut self, name: &str) {
        let points = self
            .tracks
            .values()
            .filter(|t| t.order.broker.as_deref() == Some(name))
            .map(|t| ResumePoint {
                job: t.order.job.clone(),
                last_seq: t.order.last_seq,
            })
            .collect();
        let resume = Resume {
            points,
            incomplete: false,
        };
        self.send_now(name, &HubToBroker::Resume(resume));
    }

    fn is_current(&self, job: &JobId, name: &str) -> bool {
        self.tracks
            .get(job)
            .is_some_and(|t| t.order.broker.as_deref() == Some(name))
    }

    pub(crate) async fn on_broker(&mut self, name: &str, ev: BrokerEvent) {
        match ev {
            BrokerEvent::Connected {
                zone,
                version,
                exclusive_dir,
                variant_programs,
                speed_formulas,
                out,
                kill,
            } => {
                let link = self.links.entry(name.to_string()).or_default();
                link.out = Some(out);
                link.kill = Some(kill);
                link.sent.clear();
                link.resume_at = None;
                link.refused = None;
                link.since = Some(self.s.clock.now());
                link.version = version;
                link.exclusive_dir = exclusive_dir;
                link.variant_programs = variant_programs;
                link.speed_formulas = speed_formulas;
                if let Some(z) = zone {
                    link.zone = Some(z);
                    if name != LOCAL_BROKER {
                        if let Err(e) = self.s.store.set_zone(name, z).await {
                            self.s.diag(
                                Level::Error,
                                "storage failed: broker zone not recorded",
                                &[("broker", name), ("error", &e.to_string())],
                            );
                        }
                    }
                }
                self.send_resume(name);
                self.flush(name).await;
                let waiting: Vec<JobId> = self
                    .tracks
                    .iter()
                    .filter(|(_, t)| t.stage == Stage::Waiting)
                    .map(|(j, _)| j.clone())
                    .collect();
                for job in waiting {
                    self.start_selection(&job);
                }
                crate::bus::reread(&self.s, name);
            }
            BrokerEvent::Disconnected => {
                if let Some(link) = self.links.get_mut(name) {
                    link.out = None;
                    link.kill = None;
                    link.sent.clear();
                    link.since = Some(self.s.clock.now());
                }
                crate::bus::reread(&self.s, name);
            }
            BrokerEvent::Refused(e) => {
                if let Some(link) = self.links.get_mut(name) {
                    link.refused = Some(e);
                }
                if name == LOCAL_BROKER {
                    self.local_user_refused().await;
                }
            }
            BrokerEvent::Message(m) => self.on_message(name, *m).await,
        }
    }

    async fn on_message(&mut self, name: &str, m: BrokerToHub) {
        if let Some((job, seq)) = sequenced(&m) {
            return self.on_sequenced(name, job, seq, m).await;
        }
        match m {
            BrokerToHub::Accepted(a) if self.is_current(&a.job, name) => {
                self.ack_sent(name, &a.job, a.order_seq).await;
                let mut trimmed = None;
                if let Some(t) = self.tracks.get_mut(&a.job) {
                    if t.stage == Stage::Sent {
                        t.stage = Stage::Accepted;
                        let asked = t.spec.as_ref().map(|s| s.requirements.timeout_s);
                        trimmed = a.timeout_trimmed_to.map(|to| (asked, to));
                    }
                    t.wait_reason = a.waiting;
                }
                self.release_intake(&a.job, None);
                if let Some((asked, to)) = trimmed {
                    let line = crate::logs::trimmed_line(asked, to);
                    self.log_copy(&a.job, &line).await;
                    let reply = CliReply::Output {
                        job: a.job.clone(),
                        text: line,
                    };
                    self.notify(&a.job, &reply);
                }
            }
            BrokerToHub::NotWaiting(n) if self.is_current(&n.job, name) => {
                self.on_not_waiting(name, &n.job);
                self.move_ended(&n.job);
            }
            BrokerToHub::Rejected(r) if self.is_current(&r.job, name) => {
                if !self.rebroker(&r.job, name, r.code, r.detail).await {
                    self.resend_later(name);
                }
            }
            BrokerToHub::CancelAck(c) if self.is_current(&c.job, name) => {
                let never_accepted = self
                    .tracks
                    .get(&c.job)
                    .is_some_and(|t| t.cancelled && !t.stage.accepted());
                if never_accepted {
                    let reason = Some(ReasonCode::CancelledByUser);
                    return self
                        .final_result(&c.job, JobState::Cancelled, None, reason)
                        .await;
                }
                self.cancel_answered(name, &c.job, c.cancel_seq, c.outcome, c.denial.as_deref())
                    .await;
            }
            BrokerToHub::Ack(a) if self.is_current(&a.job, name) => {
                self.ack_sent(name, &a.job, a.seq).await;
            }
            BrokerToHub::Resume(r) => {
                for p in &r.points {
                    if self.is_current(&p.job, name) {
                        self.ack_sent(name, &p.job, p.last_seq).await;
                    }
                }
                if let Some(link) = self.links.get_mut(name) {
                    link.sent.clear();
                }
                self.flush(name).await;
            }
            BrokerToHub::Error(e) => {
                self.s.diag(
                    Level::Warn,
                    "broker reported an error",
                    &[("broker", name), ("error", &e.message)],
                );
                if e.code == ProtocolErrorCode::Unavailable {
                    self.resend_later(name);
                }
            }
            BrokerToHub::SpeedScores(scores) => self.s.take_scores(name, scores).await,
            _ => {}
        }
    }

    fn resend_later(&mut self, name: &str) {
        let at = self.now().plus_secs(RESEND_AFTER_S);
        if let Some(link) = self.links.get_mut(name) {
            link.resend_at = Some(at);
        }
    }

    async fn ack_sent(&mut self, name: &str, job: &JobId, seq: u64) {
        let Some(top) = self.links.get_mut(name).map(|l| l.acked(job, seq)) else {
            return;
        };
        if top == 0 {
            return;
        }
        if let Err(e) = self.s.store.ack_outbox(job, top).await {
            self.store_failed(
                "storage failed: acknowledged entry stays in outbox",
                job,
                &e,
            );
        }
    }

    async fn cancel_answered(
        &mut self,
        name: &str,
        job: &JobId,
        cancel_seq: u64,
        outcome: CancelOutcome,
        denial: Option<&str>,
    ) {
        if outcome == CancelOutcome::Denied {
            let text = format!("=== cancel denied: {} ===\n", denial.unwrap_or("-"));
            self.log_copy(job, &text).await;
        }
        self.ack_sent(name, job, cancel_seq).await;
    }

    async fn is_next(&self, job: &JobId, seq: u64) -> Result<bool, StoreError> {
        let order = self.s.store.active(job).await?;
        let Some(last) = order.map(|o| o.last_seq) else {
            return Err(StoreError::NotFound(format!("active order {job}")));
        };
        if seq > last.saturating_add(1) {
            return Err(StoreError::SeqGap {
                expected: last + 1,
                got: seq,
            });
        }
        Ok(seq > last)
    }

    async fn on_sequenced(&mut self, name: &str, job: JobId, seq: u64, m: BrokerToHub) {
        let ack = HubToBroker::Ack(Ack {
            job: job.clone(),
            seq,
        });
        if !self.is_current(&job, name) {
            return self.send_now(name, &ack);
        }
        let accepted = match &m {
            BrokerToHub::Returned(_) => self.is_next(&job, seq).await,
            _ => self.s.store.accept_seq(&job, seq).await,
        };
        match accepted {
            Ok(true) => {
                if let Some(t) = self.tracks.get_mut(&job) {
                    t.gap = None;
                }
                if let BrokerToHub::Returned(r) = m {
                    if !self.on_returned(name, &job, r).await {
                        return self.await_redelivery(name, &job);
                    }
                } else {
                    if let Some(t) = self.tracks.get_mut(&job) {
                        t.order.last_seq = seq;
                    }
                    self.apply(name, &job, m).await;
                }
                self.send_now(name, &ack);
            }
            Ok(false) | Err(StoreError::NotFound(_)) => self.send_now(name, &ack),
            Err(StoreError::SeqGap { expected, got }) => {
                self.s.diag(
                    Level::Warn,
                    "seq gap from broker, reconnecting",
                    &[
                        ("broker", name),
                        ("job", &job.0),
                        ("expected", &expected.to_string()),
                        ("got", &got.to_string()),
                    ],
                );
                let repeats = self.tracks.get_mut(&job).map_or(0, |t| {
                    let n = match t.gap {
                        Some((e, g, n)) if (e, g) == (expected, got) => n + 1,
                        _ => 1,
                    };
                    t.gap = Some((expected, got, n));
                    n
                });
                if repeats >= SEQ_GAP_LIMIT {
                    self.s.diag(
                        Level::Warn,
                        "seq gap does not heal, the order is closed as lost",
                        &[("broker", name), ("job", &job.0)],
                    );
                    let reason = Some(ReasonCode::BrokerUnavailable);
                    self.final_result(&job, JobState::Lost, None, reason).await;
                    if let Some(link) = self.links.get_mut(name) {
                        link.close();
                    }
                    return;
                }
                let e = refusal(
                    ProtocolErrorCode::SeqGap,
                    format!("job {job}: expected seq {expected}, got {got}"),
                );
                self.send_now(name, &HubToBroker::Error(e));
                if let Some(link) = self.links.get_mut(name) {
                    link.close();
                }
            }
            Err(e) => self.store_failed("storage failed: broker message not recorded", &job, &e),
        }
    }

    async fn on_returned(&mut self, name: &str, job: &JobId, r: Returned) -> bool {
        let detail = r.detail.unwrap_or_else(|| r.code.to_string());
        let retried = self
            .tracks
            .get(job)
            .and_then(|t| t.spec.as_ref())
            .is_some_and(|s| s.disk_retry.is_some());
        match r.runner {
            Some(runner) if retried && r.code == ReasonCode::DiskInsufficient => {
                self.retry_after_disk(job, name, &runner, detail).await
            }
            _ => self.rebroker(job, name, r.code, detail).await,
        }
    }

    fn await_redelivery(&mut self, name: &str, job: &JobId) {
        let now = self.now();
        if let Some(link) = self.links.get_mut(name) {
            link.resume_at = Some(now.plus_secs(RESEND_AFTER_S));
        }
        if let Some(t) = self.tracks.get_mut(job) {
            t.moved_until = Some(now.plus_secs(MOVE_PAUSE_S));
        }
    }

    async fn apply(&mut self, name: &str, job: &JobId, m: BrokerToHub) {
        match m {
            BrokerToHub::Started(s) => {
                if let Some(t) = self.tracks.get_mut(job) {
                    t.stage = Stage::Started;
                    t.runner = Some(s.runner.clone());
                    t.started_at = Some(s.started_at);
                }
                let line = crate::logs::started_line(&s.runner, s.started_at);
                self.log_copy(job, &line).await;
            }
            BrokerToHub::Chunk(c) => {
                if let Some(t) = self.tracks.get_mut(job) {
                    crate::logs::keep_tail(&mut t.last_output, &c.text);
                }
                self.log_copy(job, &c.text).await;
                let reply = CliReply::Output {
                    job: job.clone(),
                    text: c.text,
                };
                self.notify(job, &reply);
            }
            BrokerToHub::StepResult(r) => {
                let mut line = crate::logs::step_line(&r);
                let mut hinted = None;
                if let Some(t) = self.tracks.get_mut(job) {
                    let runner = t.runner.clone().unwrap_or_default();
                    if let Some(hint) =
                        crate::logs::not_found_hint(&runner, r.exit_code, &t.last_output)
                    {
                        line.push_str(&hint);
                        hinted = Some(hint);
                    }
                    t.last_output.clear();
                }
                self.log_copy(job, &line).await;
                if let Some(text) = hinted {
                    self.notify(
                        job,
                        &CliReply::Output {
                            job: job.clone(),
                            text,
                        },
                    );
                }
            }
            BrokerToHub::JobResult(r) => {
                if let Some(d) = &r.detail {
                    self.log_copy(job, &format!("=== {d} ===\n")).await;
                }
                if let Some(t) = self.tracks.get_mut(job) {
                    t.finished_at = r.finished_at;
                }
                self.reported_result(job, r.state, r.exit_code, r.reason, r.cpu_held)
                    .await;
            }
            BrokerToHub::CancelAck(c) => {
                self.cancel_answered(name, job, c.cancel_seq, c.outcome, c.denial.as_deref())
                    .await;
            }
            _ => {}
        }
    }
}

use crate::engine::{refusal, CliEvent, ConnId, Engine, Shared, LOCAL_BROKER};
use crate::handles::{handle_path, log_path, write_handle};
use crate::limits::Overflow;
use crate::orders::{build, order_payload, Refusal};
use crate::relay::{relay_log, LogRead};
use crate::track::{Stage, Track};
use lr_abstractions::{ActiveOrder, Level, OutboxKind, StoreError};
use lr_core::{Identity, JobId, JobState, SeenProject, Timestamp};
use lr_proto::{
    BrokerStatus, CancelRequest, CancelTarget, CliRead, CliReply, CliRequest, HubOrder,
    HubToBroker, ProtocolErrorCode, ReadCall, ReadRequest, ReasonCode, RejectReason, SubmitRequest,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

pub(crate) struct CancelBy<'a> {
    pub(crate) by: &'a Identity,
    pub(crate) name: &'a str,
    pub(crate) force: bool,
    pub(crate) code: ReasonCode,
    pub(crate) reason: Option<&'a str>,
}

/// How long a broker may take to answer a measurement: it waits for its runners.
const MEASURE_REPLY_WAIT: Duration = Duration::from_secs(30);

fn error(code: ProtocolErrorCode, text: impl Into<String>) -> CliReply {
    CliReply::Error(refusal(code, text))
}

impl Engine {
    pub(crate) async fn on_cli(&mut self, e: CliEvent) {
        let reply = e.reply.clone();
        let answer = match e.req {
            CliRequest::Submit(req) => {
                self.submit(e.conn, &e.os_user, req, &e.reply, &e.hangup)
                    .await
            }
            CliRequest::Done { job } => self.done(e.conn, &job),
            CliRequest::Wait { job } => self.wait(e.conn, &job, &e.reply, &e.hangup),
            CliRequest::Cancel(req) => Some(self.cancel(&e.os_user, req).await),
            CliRequest::Read(r) => self.read(&e.os_user, r, &e.reply),
            CliRequest::SeeProject { project, root } => {
                let now = self.now();
                Some(match self.see_project(project, root, now).await {
                    Ok(()) => CliReply::Seen,
                    Err(e) => error(ProtocolErrorCode::Unavailable, e.to_string()),
                })
            }
            CliRequest::Projects => Some(match self.s.store.projects().await {
                Ok(projects) => CliReply::Projects { projects },
                Err(e) => error(ProtocolErrorCode::Unavailable, e.to_string()),
            }),
            CliRequest::ForgetProject { project } => {
                Some(match self.s.store.forget_project(&project).await {
                    Ok(()) => CliReply::Forgotten,
                    Err(e) => error(ProtocolErrorCode::Unavailable, e.to_string()),
                })
            }
            CliRequest::Brokers => Some(self.brokers().await),
            CliRequest::Jobs { label, active } => Some(self.jobs(&e.os_user, &label, active)),
            CliRequest::Orders => Some(self.orders(&e.os_user)),
            CliRequest::Shutdown { .. } => None,
            CliRequest::LoggingReload => Some(self.reload_logging()),
            CliRequest::PolicyReload => Some(self.reload_policy().await),
            CliRequest::Events if !self.watching.insert(e.conn) => Some(CliReply::Watching),
            CliRequest::Events => {
                crate::bus::watch(&self.s, e.reply.clone());
                None
            }
        };
        if let Some(a) = answer {
            if reply.try_send(a).is_err() {
                self.s.overflow(
                    Overflow::CliReply,
                    Level::Warn,
                    "CLI reply dropped: client not reading",
                    &[],
                );
            }
        }
    }

    async fn see_project(
        &self,
        project: String,
        root: String,
        seen_at: Timestamp,
    ) -> Result<(), StoreError> {
        let seen = SeenProject {
            project,
            root,
            seen_at,
        };
        self.s.store.see_project(seen).await
    }

    async fn submit(
        &mut self,
        conn: ConnId,
        os_user: &str,
        mut req: SubmitRequest,
        reply: &mpsc::Sender<CliReply>,
        hangup: &Arc<Notify>,
    ) -> Option<CliReply> {
        req.identity.os_user = os_user.to_string();
        let now = self.now();
        let layers = self
            .policy
            .profiles_dir
            .as_ref()
            .unwrap_or(&self.s.profiles_dir);
        let built = match build(&req, self.s.files.as_ref(), layers, now).await {
            Ok(b) => b,
            Err(Refusal::Invalid(m)) => return Some(error(ProtocolErrorCode::Malformed, m)),
        };
        let (project, root) = (built.project, built.root.display().to_string());
        let (mut spec, mut warnings) = (built.spec, built.warnings);
        warnings.extend(
            req.args
                .iter()
                .filter(|(_, value)| value.is_empty())
                .map(|(name, _)| {
                    format!("warning: argument `{name}` is empty and counts as not given")
                }),
        );
        warnings.extend(self.duplicate_warning(&spec));
        if crate::select::local_only(&spec.requirements) && !self.links.contains_key(LOCAL_BROKER) {
            return Some(CliReply::Rejected {
                code: ReasonCode::Rejected(RejectReason::NoLocalBroker),
                detail:
                    "заказ на эту машину, а брокер на этой машине не настроен: закажите платформу \
                     удалённого брокера (--platform; hub подключается к нему через hub join) или \
                     настройте брокер здесь: localrunner init --role broker, затем localrunner up"
                        .into(),
            });
        }
        spec.runner_stages = self.runner_stages(&spec);
        if req.dry_run {
            self.dry_run(spec, warnings, reply.clone());
            return None;
        }
        let job = self.ids.next(now);
        let id = &req.identity;
        let (handle, log) = match (handle_path(&id.cwd, &job), log_path(&id.cwd, &job)) {
            (Ok(h), Ok(l)) => (h, l),
            (Err(m), _) | (_, Err(m)) => return Some(error(ProtocolErrorCode::Malformed, m)),
        };
        if let Err(e) = self.s.store.raise_job_id_floor(self.ids.last_ms()).await {
            self.store_failed("storage failed: job-id floor not raised", &job, &e);
        }
        let mut order = ActiveOrder::new(
            job.clone(),
            &id.label,
            os_user,
            id.sender_pid,
            id.sender_start,
        );
        order.handle_path = Some(handle.display().to_string());
        order.detached = req.detach;
        let (payload, spec_json) = match (
            serde_json::to_string(&order_payload(&job, &spec)),
            serde_json::to_string(&spec),
        ) {
            (Ok(p), Ok(s)) => (p, s),
            (Err(e), _) | (_, Err(e)) => {
                return Some(error(ProtocolErrorCode::Malformed, e.to_string()))
            }
        };
        order.spec_json = Some(spec_json);
        let stored = self
            .s
            .store
            .enqueue(order.clone(), OutboxKind::Order, payload, now)
            .await;
        if let Err(e) = stored {
            self.store_failed("storage failed: order not queued", &job, &e);
            return Some(error(ProtocolErrorCode::Unavailable, "hub storage failed"));
        }
        let files = self.s.files.as_ref();
        let written = write_handle(
            files,
            &handle,
            &job,
            &id.label,
            &spec.profile,
            now,
            req.detach,
        )
        .await;
        if let Err(m) = written {
            if let Err(e) = self.s.store.finish(&job).await {
                self.store_failed(
                    "storage failed: order without handle stays in hub.db",
                    &job,
                    &e,
                );
            }
            return Some(error(
                ProtocolErrorCode::Unavailable,
                format!("handle {} not written: {m}", handle.display()),
            ));
        }
        if let Err(e) = self.see_project(project, root, now).await {
            self.store_failed("storage failed: project not remembered", &job, &e);
        }
        let mut header = crate::logs::header(&job, &spec);
        for w in &warnings {
            header.push_str(&format!("=== {w} ===\n"));
        }
        let mut track = Track::new(order, Some(spec), Stage::Selecting);
        track.log = Some(log);
        if req.wait {
            track.watchers.push((conn, reply.clone(), hangup.clone()));
        }
        let held = req.intake_wait_s.filter(|s| *s > 0 && !req.wait);
        if let Some(seconds) = held {
            track.intake = Some(crate::track::Intake {
                reply: reply.clone(),
                warnings: warnings.clone(),
                until: now.plus_secs(u64::from(seconds)),
            });
        }
        self.tracks.insert(job.clone(), track);
        self.log_copy(&job, &header).await;
        self.submitted.entry(conn).or_default().insert(job.clone());
        if held.is_none()
            && reply
                .try_send(CliReply::Submitted {
                    job: job.clone(),
                    warnings,
                })
                .is_err()
        {
            self.s
                .diag(Level::Warn, "CLI reply dropped: client not reading", &[]);
        }
        self.start_selection(&job);
        None
    }

    fn reload_logging(&self) -> CliReply {
        let Some(reload) = &self.s.reload_logging else {
            return error(
                ProtocolErrorCode::Unavailable,
                "this hub cannot reload its logging configuration",
            );
        };
        match reload() {
            Ok(()) => {
                self.s
                    .diag(Level::Info, "logging configuration reloaded", &[]);
                CliReply::Reloaded
            }
            Err(e) => error(ProtocolErrorCode::Malformed, e),
        }
    }

    fn count_reload(&self, result: &str) {
        self.s.meter.add(
            lr_abstractions::metric::POLICY_RELOAD_TOTAL,
            &[(lr_abstractions::metric::RESULT, result)],
            1,
        );
    }

    async fn reload_policy(&mut self) -> CliReply {
        let Some(reload) = &self.s.reload_policy else {
            return error(
                ProtocolErrorCode::Unavailable,
                "this hub cannot reload its policy",
            );
        };
        match reload() {
            Ok(policy) => {
                self.policy = policy;
                self.connect_new_brokers().await;
                self.count_reload("ok");
                self.s.diag(Level::Info, "hub policy reloaded", &[]);
                CliReply::Reloaded
            }
            Err(e) => {
                self.count_reload("error");
                self.s
                    .diag(Level::Warn, "hub policy refused, the old one stays", &[]);
                error(ProtocolErrorCode::Malformed, e)
            }
        }
    }

    fn done(&mut self, conn: ConnId, job: &JobId) -> Option<CliReply> {
        let ours = self.submitted.get(&conn).is_some_and(|s| s.contains(job));
        if ours {
            return None;
        }
        Some(error(
            ProtocolErrorCode::Malformed,
            format!("job {job} was not submitted on this connection"),
        ))
    }

    fn wait(
        &mut self,
        conn: ConnId,
        job: &JobId,
        reply: &mpsc::Sender<CliReply>,
        hangup: &Arc<Notify>,
    ) -> Option<CliReply> {
        if let Some(t) = self.tracks.get_mut(job) {
            t.watchers.push((conn, reply.clone(), hangup.clone()));
            return None;
        }
        if let Some((_, f)) = self.recent.iter().find(|(j, _)| j == job) {
            return Some(f.reply.clone());
        }
        Some(error(
            ProtocolErrorCode::Malformed,
            format!("job {job} is not known to this hub"),
        ))
    }

    async fn cancel(&mut self, os_user: &str, req: CancelRequest) -> CliReply {
        let mut actor = req.actor;
        actor.os_user = os_user.to_string();
        let jobs: Vec<JobId> = match &req.target {
            CancelTarget::Job(job) => {
                let Some(t) = self.tracks.get(job) else {
                    if let Some((_, f)) = self.recent.iter().find(|(j, _)| j == job) {
                        return error(
                            ProtocolErrorCode::Malformed,
                            format!(
                                "job {job} already finished: {}",
                                format!("{:?}", f.summary.state).to_lowercase()
                            ),
                        );
                    }
                    return error(
                        ProtocolErrorCode::Malformed,
                        format!("job {job} is not known to this hub"),
                    );
                };
                if !t.owned_by(os_user, &actor.label) && !req.force {
                    return error(
                        ProtocolErrorCode::Unauthorized,
                        format!(
                            "job {job} belongs to label {}; cancel it with --force",
                            t.order.label
                        ),
                    );
                }
                vec![job.clone()]
            }
            CancelTarget::Mine => self
                .tracks
                .values()
                .filter(|t| t.owned_by(os_user, &actor.label) && !t.cancelled)
                .map(|t| t.order.job.clone())
                .collect(),
        };
        for job in &jobs {
            let by = CancelBy {
                by: &actor,
                name: &actor.label,
                force: req.force,
                code: ReasonCode::CancelledByUser,
                reason: req.reason.as_deref(),
            };
            self.cancel_job(job, by).await;
        }
        CliReply::Cancelled { jobs }
    }

    pub(crate) async fn cancel_job(&mut self, job: &JobId, c: CancelBy<'_>) {
        if self.tracks.get(job).is_none_or(|t| t.cancelled) {
            return;
        }
        let now = self.now();
        let line = crate::logs::cancel_line(c.name, now, c.force, &c.code, c.reason);
        self.log_copy(job, &line).await;
        self.stop_asking(job);
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        track.cancelled = true;
        match track.stage {
            Stage::Selecting | Stage::Waiting => {
                track.gen = track.gen.wrapping_add(1);
                self.final_result(job, JobState::Cancelled, None, Some(c.code))
                    .await;
            }
            Stage::Sent => {
                if let Err(e) = self.s.store.discard_outbox(job).await {
                    self.store_failed("storage failed: order entry not discarded", job, &e);
                }
                self.push_cancel(job, c.by, c.force, c.code, c.reason).await;
            }
            Stage::Accepted | Stage::Started => {
                self.push_cancel(job, c.by, c.force, c.code, c.reason).await;
            }
        }
    }

    fn refused_at_intake(&self, os_user: &str, filter: &lr_proto::HistoryFilter) -> CliReply {
        let limit = usize::try_from(filter.effective_limit()).unwrap_or(usize::MAX);
        let jobs: Vec<lr_proto::JobSummary> = self
            .recent
            .iter()
            .rev()
            .filter(|(_, f)| f.os_user == os_user && matches!(f.reply, CliReply::Rejected { .. }))
            .map(|(_, f)| &f.summary)
            .filter(|s| {
                filter
                    .label
                    .as_ref()
                    .is_none_or(|l| s.label.as_ref() == Some(l))
            })
            .filter(|s| {
                filter
                    .project
                    .as_ref()
                    .is_none_or(|p| s.project.as_ref() == Some(p))
            })
            .filter(|s| {
                filter
                    .profile
                    .as_ref()
                    .is_none_or(|p| s.profile.as_ref() == Some(p))
            })
            .filter(|s| filter.since.is_none_or(|t| s.queued_at >= t))
            .filter(|s| filter.state.is_none_or(|st| s.state == st))
            .filter(|_| !filter.active_only)
            .take(limit)
            .cloned()
            .collect();
        CliReply::Read {
            broker: "hub".to_string(),
            reply: lr_proto::ReadReply::History {
                jobs,
                next: None,
                total: None,
                moved: None,
                selected: false,
            },
        }
    }

    fn rejected_here(&self, os_user: &str, r: &CliRead) -> Option<CliReply> {
        let request = &r.request;
        if let (Some("hub"), ReadRequest::History(filter)) = (r.broker.as_deref(), request) {
            return Some(self.refused_at_intake(os_user, filter));
        }
        let (ReadRequest::Explain { job, .. } | ReadRequest::HistoryShow { job, .. }) = request
        else {
            return None;
        };
        let (_, f) = self.recent.iter().find(|(j, _)| j == job)?;
        let CliReply::Rejected { code, detail } = &f.reply else {
            return None;
        };
        if f.os_user != os_user {
            return None;
        }
        let reply = match request {
            ReadRequest::Explain { .. } => lr_proto::ReadReply::Explain {
                job: job.clone(),
                text: format!("rejected: {detail} ({})", code.as_str()),
                detail: None,
                fits: None,
                wait: None,
            },
            _ => lr_proto::ReadReply::Job(Box::new(lr_proto::JobDetail {
                runner_os: None,
                summary: f.summary.clone(),
                note: None,
                cwd: f.summary.cwd.clone(),
                os_user: None,
                source: f.summary.source,
                github_run_url: None,
                steps: Vec::new(),
                secrets: Vec::new(),
                cancelled_by: None,
                wait_reason: Some(format!("rejected: {detail} ({})", code.as_str())),
                cancel_text: None,
                needs: None,
            })),
        };
        Some(CliReply::Read {
            broker: "hub".to_string(),
            reply,
        })
    }

    fn read(
        &mut self,
        os_user: &str,
        r: CliRead,
        reply: &mpsc::Sender<CliReply>,
    ) -> Option<CliReply> {
        if let Some(answer) = self.rejected_here(os_user, &r) {
            return Some(answer);
        }
        if matches!(
            r.request,
            ReadRequest::Subscribe { .. }
                | ReadRequest::Unsubscribe { .. }
                | ReadRequest::Unfollow { .. }
        ) {
            return Some(error(
                ProtocolErrorCode::Malformed,
                "subscriptions on the hub's broker connections are managed by the hub",
            ));
        }
        let targets: Vec<(String, mpsc::Sender<lr_abstractions::Frame>)> = self
            .links
            .iter()
            .filter(|(n, _)| r.broker.as_deref().is_none_or(|b| b == n.as_str()))
            .filter_map(|(n, l)| l.out.clone().map(|o| (n.clone(), o)))
            .collect();
        if targets.is_empty() {
            return Some(error(
                ProtocolErrorCode::Unavailable,
                "no such broker is connected",
            ));
        }
        let wait = match r.request {
            ReadRequest::MeasureSpeeds => MEASURE_REPLY_WAIT,
            _ => Duration::from_secs(self.policy.brokers.query_timeout_s),
        };
        let mut request = r.request.clone();
        if let ReadRequest::Log {
            follow,
            small_frames,
            ..
        } = &mut request
        {
            *small_frames = true;
            let follow = *follow;
            for (broker, out) in targets {
                let read = LogRead {
                    broker,
                    out,
                    request: request.clone(),
                    follow,
                    wait,
                };
                relay_log(self.s.clone(), read, reply.clone());
            }
            return None;
        }
        for (name, out) in targets {
            let s = self.s.clone();
            let (reply, mut request) = (reply.clone(), r.request.clone());
            let knows = self.links.get(&name).is_some_and(|l| l.speed_formulas);
            tokio::spawn(async move {
                if let ReadRequest::Fits { needs } = &mut request {
                    s.aim_needs(&mut needs.requirements, &name, knows).await;
                }
                let req = s.next_req();
                let rx = s.pending.register(req, &name);
                let sent =
                    lr_abstractions::Frame::json(&HubToBroker::Read(ReadCall { req, request }))
                        .is_ok_and(|f| out.try_send(f).is_ok());
                let answer = if sent {
                    tokio::select! {
                        biased;
                        a = rx => a.ok(),
                        _ = s.clock.sleep(wait) => None,
                    }
                } else {
                    None
                };
                s.pending.forget(req, &name);
                let msg = match answer {
                    Some(lr_proto::BrokerToHub::ReadReply(mut a)) => {
                        s.fill_speeds(&name, &mut a.reply).await;
                        CliReply::Read {
                            reply: with_routing(&s, &name, a.reply),
                            broker: name,
                        }
                    }
                    _ => error(
                        ProtocolErrorCode::Unavailable,
                        format!("broker {name} did not answer"),
                    ),
                };
                let _ = reply.try_send(msg);
            });
        }
        None
    }

    async fn brokers(&mut self) -> CliReply {
        let pending = match self.s.store.pending_outbox().await {
            Ok(p) => p,
            Err(e) => {
                return error(
                    ProtocolErrorCode::Unavailable,
                    format!("outbox unreadable: {e}"),
                )
            }
        };
        let brokers = self
            .links
            .iter()
            .map(|(name, l)| {
                let outbox = pending
                    .iter()
                    .filter(|e| {
                        self.tracks
                            .get(&e.job)
                            .is_some_and(|t| t.order.broker.as_deref() == Some(name.as_str()))
                    })
                    .count();
                let zone = match name.as_str() {
                    LOCAL_BROKER => Some(lr_core::Zone::Local),
                    _ => l.zone,
                };
                BrokerStatus {
                    name: name.clone(),
                    zone,
                    available: l.out.is_some(),
                    outbox: u64::try_from(outbox).unwrap_or(u64::MAX),
                    since: l.since,
                    version: l.version.clone(),
                }
            })
            .collect();
        CliReply::Brokers { brokers }
    }

    fn jobs(&self, os_user: &str, label: &str, active: bool) -> CliReply {
        let mut jobs: Vec<lr_proto::JobSummary> = self
            .tracks
            .values()
            .filter(|t| t.owned_by(os_user, label))
            .map(|t| t.summary(t.state()))
            .collect();
        if !active {
            jobs.extend(
                self.recent
                    .iter()
                    .filter(|(_, f)| f.os_user == os_user && f.label == label)
                    .map(|(_, f)| f.summary.clone()),
            );
        }
        jobs.sort_by(|a, b| (a.queued_at, &a.job).cmp(&(b.queued_at, &b.job)));
        CliReply::Jobs { jobs }
    }

    fn orders(&self, os_user: &str) -> CliReply {
        let mut orders: Vec<HubOrder> = self
            .tracks
            .values()
            .filter(|t| t.order.os_user == os_user)
            .map(|t| HubOrder {
                broker: t.order.broker.clone(),
                outbox: !t.stage.accepted(),
                summary: t.summary(t.state()),
                log: t.log.as_ref().map(|p| p.display().to_string()),
            })
            .collect();
        orders.sort_by(|a, b| {
            (a.summary.queued_at, &a.summary.job).cmp(&(b.summary.queued_at, &b.summary.job))
        });
        CliReply::orders_within_frame(orders)
    }
}

fn with_routing(s: &Shared, broker: &str, mut reply: lr_proto::ReadReply) -> lr_proto::ReadReply {
    let ledger = s.ledger();
    let annotate = |job: &JobId, reason: &mut Option<String>| {
        if let (Some(reason), Some(why)) = (reason, ledger.why_not_moved(job, broker)) {
            reason.push_str(&format!(" (not moved: {})", why.short));
        }
    };
    match &mut reply {
        lr_proto::ReadReply::Explain {
            job, text, wait, ..
        } => {
            if let Some(why) = ledger.why_not_moved(job, broker) {
                if let Some(parts) = wait {
                    parts.not_moved = Some(why.full.clone());
                    text.push_str(&format!("\nnot moved: {}", why.full));
                }
            }
            if let Some(routing) = ledger.routing(job, broker) {
                if let Some(parts) = wait {
                    parts.routing = Some(routing.clone());
                }
                text.push('\n');
                text.push_str(&routing);
            }
        }
        lr_proto::ReadReply::Status(view) => {
            for q in &mut view.queue {
                annotate(&q.summary.job, &mut q.wait_reason);
            }
        }
        lr_proto::ReadReply::Job(detail) => {
            annotate(&detail.summary.job, &mut detail.wait_reason);
        }
        _ => {}
    }
    reply
}

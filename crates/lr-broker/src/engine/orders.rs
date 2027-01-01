use super::assign::with_seq;
use super::conn::ConnId;
use super::hello::peer_kind;
use super::local::LOCAL_RUNNER_PREFIX;
use super::{Client, Engine, Job};
use crate::policy::TimeoutAboveMax;
use lr_abstractions::{
    GithubRunRow, Inbound, Intake, JobKey, JobRecord, JobRow, JobSpecRow, Level, OrderRow,
    SourceKind, StepRow, StoreError, Transition,
};
use lr_core::{
    ClientView, Declared, Endpoint, JobId, JobState, PoolLimits, QueueEntry, Reject, Requirements,
    Source, StepState,
};
use lr_proto::{
    receive, Accepted, BrokerToHub, HubToBroker, Order, OrderSpec, ProtocolErrorCode, QueueEvent,
    ReadAnswer, ReadReply, ReadRequest, ReasonCode, Received, RejectReason, Rejected,
    ResourceOverride, Resume, UnmanagedDone,
};
use std::collections::BTreeSet;

pub(super) fn reject_reason(r: &Reject) -> RejectReason {
    match r {
        Reject::PoolMemory { .. } => RejectReason::PoolMemory,
        Reject::PoolCpu { .. } => RejectReason::PoolCpu,
        Reject::Timeout { .. } => RejectReason::Timeout,
        Reject::Reserved { .. } => RejectReason::Reserved,
        Reject::Quota { .. } => RejectReason::Quota,
        Reject::NoMatchingRunner { .. } => RejectReason::NoMatchingRunner,
        Reject::NoRunnerOnMachine => RejectReason::NoRunnerOnMachine,
    }
}

fn rejected(o: &Order, reason: RejectReason, detail: String) -> BrokerToHub {
    BrokerToHub::Rejected(Rejected {
        job: o.job.clone(),
        order_seq: o.seq,
        code: ReasonCode::Rejected(reason),
        detail,
    })
}

/// The refusal kept for a run that `record_rejected` stored, so an order sent again after the
/// answer got lost is refused again instead of being taken for an accepted one.
fn recorded_rejection(rec: &JobRecord) -> Option<(RejectReason, String)> {
    if rec.job.state != JobState::Cancelled {
        return None;
    }
    let text = rec.job.cancel_reason.as_deref()?;
    let Some(ReasonCode::Rejected(reason)) = crate::api::reason_of(Some(text)) else {
        return None;
    };
    let detail = text.split_once(": ").map_or("", |(_, d)| d).to_string();
    Some((reason, detail))
}

/// An order the broker gave back at the hub's request (`Moved`): the hub may place it here
/// again later, and then it is a new run, not a repeat of the one that went back.
fn returned_to_hub(rec: &JobRecord) -> bool {
    rec.job.state == JobState::Cancelled
        && rec.job.cancelled_by.as_deref() == Some("broker")
        && crate::api::reason_of(rec.job.cancel_reason.as_deref()) == Some(ReasonCode::Moved)
}

fn retried_after_disk(rec: &JobRecord, spec: &OrderSpec) -> bool {
    let Some(retry) = spec.disk_retry.as_ref().filter(|r| !r.tried.is_empty()) else {
        return false;
    };
    let given_back = rec.job.state == JobState::Failed
        && crate::api::reason_of(rec.job.cancel_reason.as_deref()) == Some(ReasonCode::Moved);
    let before = serde_json::from_str::<OrderSpec>(&rec.spec.resolved_json)
        .ok()
        .and_then(|s| s.disk_retry)
        .map(|r| r.tried);
    given_back && before.as_ref() != Some(&retry.tried)
}

pub(super) fn avoided(spec: &OrderSpec) -> BTreeSet<String> {
    spec.disk_retry
        .iter()
        .flat_map(|r| r.avoid.iter().cloned())
        .collect()
}

pub(super) fn overridden(
    r: &Reject,
    over: &ResourceOverride,
    req: &Requirements,
    pool: &PoolLimits,
) -> Option<(RejectReason, String)> {
    let caused = match r {
        Reject::PoolMemory { .. } => over.mem_mb.is_some(),
        Reject::PoolCpu { .. } => over.cpu.is_some(),
        _ => false,
    };
    if !caused {
        return None;
    }
    let mut parts = Vec::new();
    if over.mem_mb.is_some() && req.mem_mb > pool.mem_mb {
        parts.push(format!(
            "--mem {} MB is above the pool: the pool maximum is {} MB",
            req.mem_mb, pool.mem_mb
        ));
    }
    if over.cpu.is_some() && req.cpu > pool.cpu {
        parts.push(format!(
            "--cpu {} is above the pool: the pool maximum is {} CPU",
            req.cpu, pool.cpu
        ));
    }
    if parts.is_empty() {
        return None;
    }
    Some((RejectReason::OverrideAbovePool, parts.join("; ")))
}

fn intake(key: &JobKey, client: &Client, spec: &OrderSpec, entry: &QueueEntry) -> Intake {
    let req = &entry.order.requirements;
    let id = &spec.identity;
    let (source, github) = match &id.source {
        Source::Session => (SourceKind::Session, None),
        Source::Github(g) => (
            SourceKind::Github,
            Some(GithubRunRow {
                repository: g.repository.clone(),
                workflow: g.workflow.clone(),
                job_name: g.job.clone(),
                run_id: g.run_id,
                attempt: g.attempt,
                git_ref: g.git_ref.clone(),
                actor: g.actor.clone(),
                run_url: g.run_url.clone(),
            }),
        ),
    };
    let json = serde_json::to_string(spec).unwrap_or_default();
    Intake {
        job: JobRow {
            key: key.clone(),
            project: id.project.clone(),
            source,
            label: id.label.clone(),
            note: id.note.clone(),
            cwd: id.cwd.display().to_string(),
            profile: spec.profile.clone(),
            platform: req.platform.clone(),
            runner: None,
            client_machine: client.machine_id.clone(),
            client_label: client.label.clone(),
            os_user: id.os_user.clone(),
            secrets: req.secrets.iter().cloned().collect(),
            queued_at: spec.enqueued_at,
            started_at: None,
            finished_at: None,
            state: JobState::Queued,
            exit_code: None,
            cancelled_by: None,
            cancel_reason: None,
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
            zone: None,
            priority: None,
            rule: None,
            runner_os: None,
            ran_with: None,
        },
        steps: spec
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| StepRow {
                ord: i as u32,
                name: s.name.clone(),
                command: s.command.clone(),
                state: StepState::Queued,
                exit_code: None,
                started_at: None,
                finished_at: None,
                timeout_s: s.timeout_s,
            })
            .collect(),
        spec: JobSpecRow {
            resolved_json: json.clone(),
        },
        github,
        order: OrderRow {
            key: key.clone(),
            client_machine: client.machine_id.clone(),
            spec_json: json,
            platform: req.platform.clone(),
            priority_hint: spec.wanted_priority,
            enqueued_at: spec.enqueued_at,
            state: "queued".into(),
        },
    }
}

impl Engine {
    pub(crate) async fn on_hub(
        &mut self,
        conn: ConnId,
        client: Client,
        frame: lr_abstractions::Frame,
    ) {
        self.client_seen.insert(client.key.clone(), self.now());
        let msg = match receive::<HubToBroker>(frame.as_bytes(), peer_kind(&client.endpoint)) {
            Ok(Received::Message(m)) => m,
            Ok(Received::Ignored(_)) => return,
            Err(e) => {
                if let Some(r) = e.refusal() {
                    self.send(conn, &BrokerToHub::Error(r));
                }
                return;
            }
        };
        if let Some(detail) = Self::counted(&msg)
            .then(|| self.rate_limited(&client.key))
            .flatten()
        {
            return self.refuse_rate(conn, msg, detail);
        }
        match msg {
            HubToBroker::Order(o) => self.order(conn, &client, o).await,
            HubToBroker::Cancel(c) => self.cancel(conn, &client, c).await,
            HubToBroker::Withdraw(w) => self.withdraw(conn, &client, w).await,
            HubToBroker::Resume(r) => self.resume(conn, &client, r).await,
            HubToBroker::Ack(a) => {
                let _ = self.store.ack_results(&client.key, &a.job, a.seq).await;
            }
            HubToBroker::Heartbeat => {
                if let Some(name) = &client.machine {
                    let _ = self.store.touch_machine(name, self.now()).await;
                }
            }
            HubToBroker::Bye(_) => self.close(conn),
            HubToBroker::Read(call) => self.read(conn, &client, call).await,
            HubToBroker::CapabilitiesQuery(q) => self.capabilities(conn, &client, q).await,
            HubToBroker::Hello(_) | HubToBroker::Join(_) => self.error(
                conn,
                ProtocolErrorCode::Malformed,
                "already registered on this connection".into(),
            ),
            HubToBroker::SlotAcquire(_)
            | HubToBroker::SlotRelease(_)
            | HubToBroker::UnmanagedAdd(_)
            | HubToBroker::UnmanagedRemove(_)
            | HubToBroker::UnmanagedLabel(_)
            | HubToBroker::WatchPaused
            | HubToBroker::Freezing(_)
                if client.machine.is_some() =>
            {
                self.error(
                    conn,
                    ProtocolErrorCode::Unauthorized,
                    "slots and unmanaged runners are served only to a local client on the broker's machine".into(),
                )
            }
            m @ (HubToBroker::SlotAcquire(_)
            | HubToBroker::SlotRelease(_)
            | HubToBroker::UnmanagedAdd(_)
            | HubToBroker::UnmanagedRemove(_)
            | HubToBroker::UnmanagedLabel(_)
            | HubToBroker::WatchPaused
            | HubToBroker::Freezing(_)) => self.slot_message(conn, m).await,
            HubToBroker::Error(_) => {}
        }
    }

    pub(crate) async fn on_slot(
        &mut self,
        conn: ConnId,
        client: Client,
        frame: lr_abstractions::Frame,
    ) {
        let msg = match receive::<HubToBroker>(frame.as_bytes(), peer_kind(&client.endpoint)) {
            Ok(Received::Message(m)) => m,
            Ok(Received::Ignored(_)) => return,
            Err(e) => {
                if let Some(r) = e.refusal() {
                    self.send(conn, &BrokerToHub::Error(r));
                }
                return;
            }
        };
        match msg {
            HubToBroker::Heartbeat | HubToBroker::Error(_) => {}
            HubToBroker::Bye(_) => self.close(conn),
            HubToBroker::Read(call)
                if matches!(
                    call.request,
                    ReadRequest::Status(_) | ReadRequest::Runners | ReadRequest::MeasureSpeeds
                ) =>
            {
                match self.rate_limited(&client.key) {
                    Some(detail) => self.refuse_rate(conn, HubToBroker::Read(call), detail),
                    None => self.read(conn, &client, call).await,
                }
            }
            m @ (HubToBroker::SlotAcquire(_)
            | HubToBroker::SlotRelease(_)
            | HubToBroker::UnmanagedAdd(_)
            | HubToBroker::UnmanagedRemove(_)
            | HubToBroker::UnmanagedLabel(_)
            | HubToBroker::WatchPaused
            | HubToBroker::Freezing(_)) => self.slot_message(conn, m).await,
            _ => self.error(
                conn,
                ProtocolErrorCode::Unauthorized,
                "a slot-only connection serves only slots, unmanaged runners and the reads of status and runners".into(),
            ),
        }
    }

    async fn slot_message(&mut self, conn: ConnId, msg: HubToBroker) {
        match msg {
            HubToBroker::WatchPaused => self.watch_paused(conn),
            HubToBroker::Freezing(report) => self.freezing(conn, report),
            HubToBroker::SlotAcquire(s) => self.slot_acquire(conn, s).await,
            HubToBroker::SlotRelease(s) => self.slot_release(conn, &s.name, s.job.as_deref()).await,
            HubToBroker::UnmanagedAdd(a) => {
                let name = a.name.clone();
                let reply = match self.unmanaged_add(a).await {
                    Ok(warnings) => BrokerToHub::UnmanagedDone(UnmanagedDone {
                        name,
                        warnings,
                        dir: None,
                    }),
                    Err(e) => BrokerToHub::Error(e),
                };
                self.send(conn, &reply);
            }
            HubToBroker::UnmanagedRemove(r) => {
                let reply = match self.unmanaged_remove(&r.name).await {
                    Ok(dir) => BrokerToHub::UnmanagedDone(UnmanagedDone {
                        name: r.name,
                        warnings: Vec::new(),
                        dir,
                    }),
                    Err(e) => BrokerToHub::Error(e),
                };
                self.send(conn, &reply);
            }
            HubToBroker::UnmanagedLabel(l) => {
                let reply = match self.unmanaged_label(&l.name, l.label).await {
                    Ok(()) => BrokerToHub::UnmanagedDone(UnmanagedDone {
                        name: l.name,
                        warnings: Vec::new(),
                        dir: None,
                    }),
                    Err(e) => BrokerToHub::Error(e),
                };
                self.send(conn, &reply);
            }
            _ => {}
        }
    }

    fn counted(msg: &HubToBroker) -> bool {
        match msg {
            HubToBroker::Read(call) => !matches!(
                call.request,
                ReadRequest::Unsubscribe { .. } | ReadRequest::Unfollow { .. }
            ),
            _ => false,
        }
    }

    fn refuse_rate(&mut self, conn: ConnId, msg: HubToBroker, detail: String) {
        let code = ReasonCode::Rejected(RejectReason::RateLimited);
        self.diag(
            Level::Info,
            "request refused",
            &[("conn", &conn.to_string()), ("reason", &code.to_string())],
        );
        let reply = match msg {
            HubToBroker::Order(o) => BrokerToHub::Rejected(Rejected {
                job: o.job,
                order_seq: o.seq,
                code,
                detail,
            }),
            HubToBroker::Read(call) => {
                let answer = BrokerToHub::ReadReply(ReadAnswer {
                    req: call.req,
                    reply: ReadReply::Denied {
                        reason: format!("{code}: {detail}"),
                    },
                });
                return self.answer(conn, &answer);
            }
            _ => return,
        };
        self.send(conn, &reply);
    }

    pub(crate) fn unavailable(&self, conn: ConnId, key: &JobKey, what: &str, e: &StoreError) {
        let error = e.to_string();
        self.diag(
            Level::Error,
            &format!("storage failed: could not {what}"),
            &[
                ("client", &key.client),
                ("job", &key.job.0),
                ("error", &error),
            ],
        );
        self.error(
            conn,
            ProtocolErrorCode::Unavailable,
            format!(
                "broker storage failed, could not {what} for {}; retry later",
                key.job
            ),
        );
    }

    pub(super) fn admit(
        &self,
        entry: &QueueEntry,
        spec: &OrderSpec,
    ) -> Result<(), (RejectReason, String)> {
        self.queue_limit(&entry.client.key)?;
        Self::zones_have_steps(spec)?;
        self.allowed(entry, spec)?;
        self.admit_fit(entry, &spec.overrides)
    }

    pub(super) fn queue_limit(&self, client: &str) -> Result<(), (RejectReason, String)> {
        let limit = self.policy.file().limits.max_active_per_client.get() as usize;
        let active = self
            .queue
            .iter()
            .chain(self.active.iter())
            .filter(|j| j.key.client == client)
            .count();
        if active >= limit {
            return Err((
                RejectReason::QueueLimit,
                format!("the client has {active} active orders, the limit is {limit}"),
            ));
        }
        Ok(())
    }

    /// An order with steps per zone may only allow zones it has steps for.
    fn zones_have_steps(spec: &OrderSpec) -> Result<(), (RejectReason, String)> {
        if spec.zone_steps.is_empty() {
            return Ok(());
        }
        let missing: Vec<&str> = match &spec.requirements.zones {
            Some(zones) => zones
                .iter()
                .filter(|z| !spec.zone_steps.contains_key(z))
                .map(|z| z.as_str())
                .collect(),
            None => lr_core::Zone::ALL
                .iter()
                .filter(|z| !spec.zone_steps.contains_key(z))
                .map(|z| z.as_str())
                .collect(),
        };
        if missing.is_empty() {
            return Ok(());
        }
        Err((
            RejectReason::NoMatchingRunner,
            format!(
                "the order allows the zones {} but has no steps for them",
                missing.join(", ")
            ),
        ))
    }

    /// Gives the formulas of `requirements` the limits of this broker as they are now.
    pub(crate) fn limit_scaling(&self, requirements: &mut Requirements) {
        let Some(scaling) = &mut requirements.scaling else {
            return;
        };
        let limits = &self.policy.file().limits;
        scaling.limit_timeout_s = limits.max_job_timeout_s.map(|max| max.get());
        scaling.limit_trim = limits.timeout_above_max == TimeoutAboveMax::Trim;
        scaling.limit_cpu = Some(self.policy.policy().pool().cpu);
    }

    /// Takes the speeds of the runners of this machine out of an order of the hub of this
    /// machine, which is the one that comes over the local channel: they are the unit of speed.
    pub(crate) fn drop_own_speeds(&self, requirements: &mut Requirements, from: &Endpoint) {
        let Some(scaling) = &mut requirements.scaling else {
            return;
        };
        if !matches!(from, Endpoint::Ipc { .. }) {
            return;
        }
        for (name, slot) in &self.runners {
            if slot.elsewhere == Some(false) {
                let bare = name.strip_prefix(LOCAL_RUNNER_PREFIX).unwrap_or(name);
                scaling.speeds_milli.remove(bare);
            }
        }
    }

    /// The order as the planner reads it; `spec.requirements.commands` is already filled.
    pub(crate) fn queue_entry(&self, client: &Client, spec: &OrderSpec, id: JobId) -> QueueEntry {
        let mut requirements = spec.requirements.clone();
        self.limit_scaling(&mut requirements);
        self.drop_own_speeds(&mut requirements, &client.endpoint);
        QueueEntry {
            order: lr_core::Order {
                job: id,
                requirements,
                enqueued_at: spec.enqueued_at,
                declared: Declared::from_spec(&spec.identity, &spec.profile, &spec.labels),
                wanted_priority: spec.wanted_priority,
                avoid: avoided(spec),
                runner_stages: spec.runner_stages.clone(),
            },
            client: ClientView {
                key: client.key.clone(),
                label: client.label.clone(),
                machine_id: client.machine_id.clone(),
                endpoint: client.endpoint.clone(),
            },
            accepted_at: self.now(),
        }
    }

    fn job_of(&mut self, client: &Client, key: &JobKey, mut spec: OrderSpec) -> Job {
        spec.requirements.commands = self.command_names(&client.key, &client.label, &spec);
        let id = self.internal_id();
        let entry = self.queue_entry(client, &spec, id);
        Job {
            key: key.clone(),
            internal: entry.order.job.clone(),
            entry,
            spec,
            runner: None,
            assigned_at: self.now(),
            started_at: None,
            cancel: None,
            start_unsaved: false,
            queued_since: self.now(),
            platform_label: None,
            confirmed: false,
            gone_since: None,
            lost_floor: None,
            last_output_at: None,
            zone: None,
            priority: None,
            rule: None,
        }
    }

    async fn enqueue(&mut self, job: Job) {
        let summary = crate::api::summary_of_job(&job);
        let client = job.key.client.clone();
        self.queue.push(job);
        self.publish(
            Some(&client),
            QueueEvent::JobQueued {
                job: Box::new(summary),
            },
        );
        self.plan().await;
    }

    fn accepted(&self, key: &JobKey, o: &Order, trimmed: Option<u64>) -> BrokerToHub {
        BrokerToHub::Accepted(Accepted {
            job: o.job.clone(),
            order_seq: o.seq,
            waiting: self.waits.get(key).cloned(),
            timeout_trimmed_to: trimmed,
        })
    }

    fn trim_timeout(&self, spec: &mut OrderSpec) -> Option<u64> {
        let limits = &self.policy.file().limits;
        let max = limits.max_job_timeout_s?.get();
        if limits.timeout_above_max != TimeoutAboveMax::Trim || spec.requirements.timeout_s <= max {
            return None;
        }
        spec.requirements.timeout_s = max;
        if spec
            .requirements
            .scaling
            .as_ref()
            .is_some_and(|s| s.timeout.is_some())
        {
            return Some(max);
        }
        for step in spec
            .steps
            .iter_mut()
            .chain(spec.zone_steps.values_mut().flatten())
            .chain(spec.variants.iter_mut().flat_map(|v| v.steps.iter_mut()))
        {
            step.timeout_s = step.timeout_s.min(max);
        }
        Some(max)
    }

    /// Keeps a refused order in the history as a cancelled run whose reason is the rejection
    /// code and the explanation, so `history`, `stats` and the dashboard can answer what was
    /// asked for and why it was refused. A storage failure only costs the record.
    async fn record_rejected(
        &mut self,
        client: &Client,
        job: &Job,
        reason: &RejectReason,
        detail: &str,
    ) {
        let code = ReasonCode::Rejected(reason.clone());
        let stored = intake(&job.key, client, &job.spec, &job.entry);
        let recorded = match self.store.accept(stored).await {
            Ok(_) => {
                let mut end = Transition::to(JobState::Cancelled, self.now());
                end.cancelled_by = Some("broker".into());
                end.cancel_reason = Some(format!("{code}: {detail}"));
                self.store.transition(&job.key, end).await.map(|_| ())
            }
            Err(e) => Err(e),
        };
        if let Err(e) = recorded {
            self.diag(
                Level::Warn,
                "storage failed: the rejected order is not in the history",
                &[
                    ("client", &job.key.client),
                    ("job", &job.key.job.0),
                    ("error", &e.to_string()),
                ],
            );
        }
    }

    async fn order(&mut self, conn: ConnId, client: &Client, mut o: Order) {
        let trimmed = self.trim_timeout(&mut o.spec);
        o.spec.enqueued_at = self.now();
        let key = JobKey {
            client: client.key.clone(),
            job: o.job.clone(),
        };
        match self.store.job(&key).await {
            Ok(Some(rec)) if returned_to_hub(&rec) || retried_after_disk(&rec, &o.spec) => {
                if let Err(e) = self.store.forget_run(&key).await {
                    return self.unavailable(conn, &key, "forget the returned order", &e);
                }
            }
            Ok(Some(rec)) => {
                return self
                    .repeated_order(conn, client, &key, rec, o, trimmed)
                    .await
            }
            Ok(None) => {}
            Err(e) => return self.unavailable(conn, &key, "read the order", &e),
        }
        if let Some(detail) = self.rate_limited(&client.key) {
            return self.refuse_rate(conn, HubToBroker::Order(o), detail);
        }
        if o.seq != 1 {
            return self.error(
                conn,
                ProtocolErrorCode::SeqGap,
                format!(
                    "order {} must open its stream at seq 1, got {}",
                    o.job, o.seq
                ),
            );
        }
        let job = self.job_of(client, &key, *o.spec.clone());
        if let Err((reason, detail)) = self.admit(&job.entry, &job.spec) {
            self.count_rejected(&job);
            self.note_rejected(&job, &reason);
            self.record_rejected(client, &job, &reason, &detail).await;
            return self.send(conn, &rejected(&o, reason, detail));
        }
        let intake = intake(&key, client, &job.spec, &job.entry);
        if let Err(e) = self.store.accept(intake).await {
            return self.unavailable(conn, &key, "store the order", &e);
        }
        if let Err(e) = self.store.accept_seq(&key, Inbound::Hub, o.seq).await {
            return self.unavailable(conn, &key, "record the order seq", &e);
        }
        self.note_accepted(&job);
        self.enqueue(job).await;
        self.send(conn, &self.accepted(&key, &o, trimmed));
    }

    async fn repeated_order(
        &mut self,
        conn: ConnId,
        client: &Client,
        key: &JobKey,
        rec: JobRecord,
        o: Order,
        trimmed: Option<u64>,
    ) {
        let last = match self.store.last_seq(key, Inbound::Hub).await {
            Ok(last) => last,
            Err(e) => return self.unavailable(conn, key, "read the order seq", &e),
        };
        if o.seq == 0 || o.seq > last.max(1) {
            return self.error(
                conn,
                ProtocolErrorCode::Malformed,
                format!(
                    "order {} is already accepted; a repeated order keeps seq 1, got {}",
                    o.job, o.seq
                ),
            );
        }
        if last == 0 {
            if let Some((reason, detail)) = recorded_rejection(&rec) {
                return self.send(conn, &rejected(&o, reason, detail));
            }
            if let Err(e) = self.store.accept_seq(key, Inbound::Hub, o.seq).await {
                return self.unavailable(conn, key, "record the order seq", &e);
            }
        }
        let parked = self.parked_keys().any(|k| k == key);
        if rec.job.state == JobState::Queued && self.find(key).is_none() && !parked {
            let job = match self.stored_job(&rec) {
                Some(mut job) => {
                    job.runner = None;
                    job.entry.client.endpoint = client.endpoint.clone();
                    job
                }
                None => {
                    let mut spec = *o.spec.clone();
                    spec.enqueued_at = rec.job.queued_at;
                    let job = self.job_of(client, key, spec);
                    if let Err((reason, detail)) = self.admit(&job.entry, &job.spec) {
                        self.count_rejected(&job);
                        self.note_rejected(&job, &reason);
                        let mut end = Transition::to(JobState::Cancelled, self.now());
                        end.cancelled_by = Some("broker".into());
                        end.cancel_reason = Some(format!(
                            "{}: {detail}",
                            ReasonCode::Rejected(reason.clone())
                        ));
                        if let Err(e) = self.store.transition(key, end).await {
                            return self.unavailable(conn, key, "end the unreadable order", &e);
                        }
                        return self.send(conn, &rejected(&o, reason, detail));
                    }
                    let restored = intake(key, client, &job.spec, &job.entry).spec;
                    if let Err(e) = self.store.replace_spec(key, restored).await {
                        return self.unavailable(conn, key, "restore the order spec", &e);
                    }
                    job
                }
            };
            self.enqueue(job).await;
        }
        self.send(conn, &self.accepted(key, &o, trimmed));
    }

    async fn resume(&mut self, conn: ConnId, client: &Client, r: Resume) {
        let Ok(pending) = self.store.pending_results(&client.key).await else {
            return;
        };
        let mut acked = Vec::new();
        let mut frames = Vec::new();
        for entry in pending {
            let last = r.last_seq(&entry.job);
            if entry.seq <= last {
                if !acked.contains(&entry.job) {
                    let _ = self.store.ack_results(&client.key, &entry.job, last).await;
                    acked.push(entry.job.clone());
                }
                continue;
            }
            frames.extend(with_seq(&entry.payload, entry.seq));
        }
        self.send_ordered(conn, frames);
    }
}

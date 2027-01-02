use super::conn::ConnId;
use super::wire::log_read_pieces;
use super::{Client, Engine};
use crate::api::{
    access, detail_of, mask_detail, mask_summary, others_of, peaks_text, record_summary,
    source_kind, stats_view, summary_of_job, Access, Viewer,
};
use crate::policy::OthersOrders;
use crate::MAX_SUBSCRIPTIONS;
use lr_abstractions::{Frame, JobFilter, JobKey, JobRecord, JobRow, StatsQuery, StoreError};
use lr_core::{JobId, JobState};
use lr_proto::{
    BlockingJob, BrokerToHub, DrainReason, JobNeeds, JobSummary, LogChunk, PoolLoad, QueueItem,
    ReadAnswer, ReadCall, ReadReply, ReadRequest, ReasonCode, RejectReason, Requested,
    RunnerLiveness, RunningView, StatsFilter, StatsView, StatusFilter, StatusView, WaitDetail,
    WaitParts, WireSource,
};

const CAPACITY_WAITS: [&str; 5] = ["runner_busy", "memory", "cpu", "tag", "directory"];

fn requested_of(job: &super::Job) -> Requested {
    let want = &job.entry.order.requirements;
    Requested {
        mem_mb: want.mem_mb,
        cpu: want.cpu,
        tags: want.tags.iter().cloned().collect(),
    }
}

fn needs_of(job: &super::Job) -> JobNeeds {
    JobNeeds {
        requirements: job.entry.order.requirements.clone(),
        args: job.spec.args.iter().cloned().collect(),
        bound_args: job.spec.bound_args.clone(),
        zones_default: job.spec.zones_default,
        ran_with: job.entry.order.requirements.ran_with(),
    }
}

pub(super) const SCAN_LIMIT: usize = 10_000;
const TAIL_BYTES: u64 = 64 * 1024;
const HEADER: &str = "=== step ";

pub(super) fn passes(
    project: &Option<String>,
    source: &Option<WireSource>,
    label: &Option<String>,
    s: &JobSummary,
    s_source: Option<WireSource>,
) -> bool {
    project
        .as_ref()
        .is_none_or(|p| s.project.as_ref() == Some(p))
        && label.as_ref().is_none_or(|l| s.label.as_ref() == Some(l))
        && source.is_none_or(|w| s_source == Some(w))
}

pub(super) fn offset_of(cursor: &Option<String>) -> usize {
    let number = cursor.as_deref().and_then(|c| c.parse().ok());
    number.unwrap_or(0)
}

pub(super) fn page<T>(
    items: Vec<T>,
    cursor: &Option<String>,
    limit: u64,
) -> (Vec<T>, Option<String>) {
    let start = offset_of(cursor);
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let total = items.len();
    let out: Vec<T> = items.into_iter().skip(start).take(limit).collect();
    let end = start.saturating_add(limit);
    let next = (end < total).then(|| end.to_string());
    (out, next)
}

fn header_of(line: &str, step: &str) -> Option<bool> {
    let rest = line.strip_prefix(HEADER)?;
    if !line.trim_end().ends_with("===") {
        return None;
    }
    let after = rest.strip_prefix(step);
    Some(after.is_some_and(|a| {
        a.starts_with(" |") || a.starts_with(" ===") || a.starts_with(" cancelled at ")
    }))
}

fn step_section(text: &str, step: &str) -> String {
    let mut inside = false;
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        if let Some(mine) = header_of(line, step) {
            inside = mine;
        }
        if inside {
            out.push_str(line);
        }
    }
    out
}

fn last_lines(text: &str, n: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(n);
    lines[from..].to_vec()
}

impl Engine {
    pub(crate) fn viewer(client: &Client) -> Viewer {
        Viewer {
            key: client.key.clone(),
            owner: client.owner,
        }
    }

    pub(crate) fn access_to(&self, viewer: &Viewer, run_client: &str) -> Access {
        access(
            viewer,
            run_client,
            self.policy.file().visibility.others_orders,
        )
    }

    /// Whether the runs of other clients may be read; `by_fields` when they are selected by a
    /// project, label, profile or source.
    pub(super) fn others_readable(&self, by_fields: bool) -> bool {
        match self.policy.file().visibility.others_orders {
            OthersOrders::Hidden => false,
            OthersOrders::Summary => !by_fields,
            OthersOrders::Full => true,
        }
    }

    /// `filter` narrowed to the runs whose filtered fields `viewer` may see: a hidden run, and one
    /// whose project, label, profile or source is hidden when the filter names it, does not match.
    pub(super) fn readable(&self, viewer: &Viewer, filter: JobFilter) -> JobFilter {
        let by_fields = filter.project.is_some()
            || filter.label.is_some()
            || filter.profile.is_some()
            || filter.source.is_some();
        let own_only = !self.others_readable(by_fields);
        JobFilter {
            readable: (own_only && !viewer.owner).then(|| viewer.key.clone()),
            ..filter
        }
    }

    pub(crate) async fn read(&mut self, conn: ConnId, client: &Client, call: ReadCall) {
        let viewer = Self::viewer(client);
        let reply = match call.request {
            ReadRequest::Status(f) => ReadReply::Status(Box::new(self.status(&viewer, f).await)),
            ReadRequest::History(f) => self.history(&viewer, f).await,
            ReadRequest::HistoryDetails(f) => self.history_details(&viewer, f).await,
            ReadRequest::HistoryShow { job, client } => {
                match self.run_of(&viewer, &job, client.as_deref()).await {
                    Ok((rec, a)) => {
                        let wait = self.waits.get(&rec.job.key).cloned();
                        match mask_detail(detail_of(&rec, wait), a) {
                            Some(d) => ReadReply::Job(Box::new(d)),
                            None => not_found(&job),
                        }
                    }
                    Err(reply) => reply,
                }
            }
            ReadRequest::Explain { job, client: run } => {
                self.explain(&viewer, client, job, run.as_deref()).await
            }
            ReadRequest::SecretAccess { mut names } => {
                let allowed = self.policy.file().secrets_allowed(&client.label);
                names.retain(|n| allowed.contains(n));
                ReadReply::SecretAccess {
                    label: client.label.clone(),
                    allowed: names,
                }
            }
            ReadRequest::Fits { mut needs } => {
                let commands = std::mem::take(&mut needs.requirements.commands);
                needs.requirements.commands =
                    self.named_commands(&client.key, &client.label, commands);
                ReadReply::Fits {
                    fits: self.fit_list_for_intake(client, &needs.requirements),
                }
            }
            ReadRequest::Log {
                job,
                step,
                tail,
                client,
                follow: true,
                small_frames,
            } => match self
                .follow_log(
                    conn,
                    &viewer,
                    call.req,
                    &job,
                    client.as_deref(),
                    step,
                    tail,
                    small_frames,
                )
                .await
            {
                Ok(()) => return,
                Err(reply) => reply,
            },
            ReadRequest::Log {
                job,
                step,
                tail,
                client,
                small_frames,
                ..
            } => match self.log(&viewer, &job, client.as_deref(), step, tail).await {
                Ok(text) => return self.send_log(conn, call.req, &text, small_frames),
                Err(reply) => reply,
            },
            ReadRequest::Stats(f) => self.stats(&viewer, f).await,
            ReadRequest::Runners => ReadReply::Runners {
                runners: self.runner_infos(&viewer, client),
                pools: self.pool_infos(&viewer),
            },
            ReadRequest::Subscribe { topics } => self.subscribe(conn, topics),
            ReadRequest::Unsubscribe { sub } => {
                match self.conns.get_mut(&conn).and_then(|c| c.subs.remove(&sub)) {
                    Some(_) => ReadReply::Unsubscribed { sub },
                    None => not_found_text(format!("subscription {sub}")),
                }
            }
            ReadRequest::Unfollow { req } => match self.unfollow(conn, req) {
                true => ReadReply::Unsubscribed { sub: req },
                false => not_found_text(format!("followed log {req}")),
            },
            ReadRequest::Load(f) => {
                self.load(&viewer, &super::fits::client_view(client), f)
                    .await
            }
            ReadRequest::Measurement {
                queue,
                unit,
                cancel,
            } => ReadReply::Measurement(self.measurement(client, queue, unit, cancel).await),
            ReadRequest::Unknown => ReadReply::Unknown,
        };
        self.answer(
            conn,
            &BrokerToHub::ReadReply(ReadAnswer {
                req: call.req,
                reply,
            }),
        );
    }

    fn subscribe(&mut self, conn: ConnId, topics: Vec<lr_proto::Topic>) -> ReadReply {
        let held = self.held_streams(conn);
        if held >= MAX_SUBSCRIPTIONS {
            return ReadReply::Failed {
                message: format!("at most {MAX_SUBSCRIPTIONS} subscriptions per connection"),
            };
        }
        let sub = self.sub_id();
        if let Some(c) = self.conns.get_mut(&conn) {
            c.subs.insert(sub, topics);
        }
        ReadReply::Subscribed { sub }
    }

    pub(crate) fn send_log(&mut self, conn: ConnId, req: u64, text: &str, small_frames: bool) {
        let parts = log_read_pieces(text, small_frames);
        let last = parts.len().saturating_sub(1);
        let mut frames: Vec<_> = parts
            .into_iter()
            .enumerate()
            .filter_map(|(i, part)| Frame::json(&log_chunk(req, part.to_string(), i == last)).ok())
            .collect();
        if frames.is_empty() {
            frames.extend(Frame::json(&log_chunk(req, String::new(), true)).ok());
        }
        self.send_ordered(conn, frames);
    }

    async fn status(&self, viewer: &Viewer, f: StatusFilter) -> StatusView {
        let limit = f.effective_limit() as usize;
        let mut running = Vec::new();
        for job in &self.active {
            let a = self.access_to(viewer, &job.key.client);
            let Some(summary) = mask_summary(summary_of_job(job), a) else {
                continue;
            };
            let source = a.sees_fields().then(|| source_of(job));
            if !passes(&f.project, &f.source, &f.label, &summary, source) {
                continue;
            }
            let rec = self.store.job(&job.key).await.ok().flatten();
            let steps = match (&rec, a.sees_fields()) {
                (Some(r), true) => {
                    crate::api::live_steps(crate::api::step_views(r), summary.state, job.started_at)
                }
                _ => Vec::new(),
            };
            let last_output_ago_ms = a
                .sees_fields()
                .then_some(job.last_output_at)
                .flatten()
                .map(|at| self.now().0.saturating_sub(at.0));
            let last_lines = if a.sees_log() {
                self.tail(&job.key, 5).await
            } else {
                Vec::new()
            };
            running.push(RunningView {
                summary,
                steps,
                last_lines,
                last_output_ago_ms,
                requested: a.sees_fields().then(|| requested_of(job)),
                needs: a.sees_fields().then(|| needs_of(job)),
            });
        }
        let filtered = f.project.is_some() || f.label.is_some() || f.source.is_some();
        if !filtered {
            running.extend(self.running_measurement());
        }
        running.truncate(limit);
        let entries: Vec<_> = self.queue.iter().map(|j| j.entry.clone()).collect();
        let order = self
            .policy
            .policy()
            .order(&entries, &self.served, self.now());
        let mut queue = Vec::new();
        if let Some(summary) = self.waiting_measurement().filter(|_| !filtered) {
            queue.push(QueueItem {
                summary,
                position: 1,
                wait_reason: Some("waits for the running jobs and held slots to end".into()),
                wait_code: None,
                priority: None,
                requested: None,
                detail: None,
                needs: None,
            });
        }
        let ahead = queue.len() as u32;
        let mut blocking_slots = std::collections::BTreeSet::new();
        for (pos, i) in order.into_iter().enumerate() {
            let job = &self.queue[i];
            let a = self.access_to(viewer, &job.key.client);
            let Some(summary) = mask_summary(summary_of_job(job), a) else {
                continue;
            };
            let source = a.sees_fields().then(|| source_of(job));
            if !passes(&f.project, &f.source, &f.label, &summary, source) {
                continue;
            }
            queue.push(QueueItem {
                summary,
                position: ahead + pos as u32 + 1,
                wait_reason: a
                    .sees_fields()
                    .then(|| self.waits.get(&job.key).cloned())
                    .flatten(),
                wait_code: a
                    .sees_fields()
                    .then(|| self.wait_codes.get(&job.key).map(|c| c.to_string()))
                    .flatten(),
                priority: a
                    .sees_fields()
                    .then(|| self.policy.policy().priority_origin(&job.entry).priority),
                requested: a.sees_fields().then(|| requested_of(job)),
                detail: a
                    .sees_fields()
                    .then(|| self.wait_detail(viewer, &job.key))
                    .flatten(),
                needs: a.sees_fields().then(|| needs_of(job)),
            });
            if let Some(d) = queue.last().and_then(|q| q.detail.as_ref()) {
                blocking_slots.extend(d.blocking.iter().filter_map(|b| b.slot.clone()));
            }
        }
        let queue_total = u32::try_from(queue.len()).unwrap_or(u32::MAX);
        let (queue, next) = page(queue, &f.cursor, limit as u64);
        let recent = self.recent(viewer, &f, limit as u64).await;
        let used = self.running_jobs();
        let pool = self.policy.policy().pool();
        let now = self.now();
        let (slots, waiting_slots) = match filtered {
            true => (
                self.held_slot_rows(now)
                    .into_iter()
                    .filter(|s| blocking_slots.contains(&s.runner))
                    .collect(),
                Vec::new(),
            ),
            false => (self.held_slot_rows(now), self.waiting_slot_rows(now)),
        };
        StatusView {
            running,
            queue,
            recent,
            pool: PoolLoad {
                used_mem_mb: used.iter().map(|j| j.entry.order.requirements.mem_mb).sum(),
                total_mem_mb: pool.mem_mb,
                used_cpu: used.iter().map(|j| j.entry.order.requirements.cpu).sum(),
                total_cpu: pool.cpu,
            },
            next,
            queue_total: Some(queue_total),
            slots,
            waiting_slots,
        }
    }

    async fn recent(&self, viewer: &Viewer, f: &StatusFilter, limit: u64) -> Vec<JobSummary> {
        let wanted = f.recent.unwrap_or_default();
        let count = match f.recent {
            Some(r) => r.effective_count(limit),
            None => limit,
        };
        let filter = self.readable(
            viewer,
            JobFilter {
                project: f.project.clone(),
                source: f.source.map(source_kind),
                label: f.label.clone(),
                final_only: true,
                ended_since: wanted.since,
                limit: Some(usize::try_from(count).unwrap_or(usize::MAX)),
                by_end: true,
                ..JobFilter::default()
            },
        );
        let ended = self.store.jobs(&filter).await.unwrap_or_default();
        ended
            .iter()
            .filter_map(|rec| {
                let access = self.access_to(viewer, &rec.job.key.client);
                mask_summary(record_summary(rec), access)
            })
            .collect()
    }

    pub(crate) async fn run_of(
        &self,
        viewer: &Viewer,
        job: &JobId,
        client: Option<&str>,
    ) -> Result<(JobRecord, Access), ReadReply> {
        let named = client.unwrap_or(&viewer.key);
        let key = JobKey {
            client: named.to_string(),
            job: job.clone(),
        };
        if let Ok(Some(rec)) = self.store.job(&key).await {
            return match self.access_to(viewer, named) {
                Access::Hidden => Err(not_found(job)),
                a => Ok((rec, a)),
            };
        }
        if client.is_some() {
            return Err(not_found(job));
        }
        let named = JobFilter {
            jobs: Some(vec![job.clone()]),
            limit: Some(SCAN_LIMIT),
            ..JobFilter::default()
        };
        let rows = self.store.jobs(&named).await.unwrap_or_default();
        let mut found: Vec<(JobRecord, Access)> = rows
            .into_iter()
            .filter_map(|rec| {
                let a = self.access_to(viewer, &rec.job.key.client);
                (a != Access::Hidden).then_some((rec, a))
            })
            .collect();
        match found.len() {
            0 => Err(not_found(job)),
            1 => Ok(found.remove(0)),
            _ => {
                let clients: Vec<&str> = found
                    .iter()
                    .map(|(r, _)| r.job.key.client.as_str())
                    .collect();
                Err(not_found_text(format!(
                    "job {job}: this JobId is used by several clients ({}); name the client",
                    clients.join(", ")
                )))
            }
        }
    }

    async fn explain(
        &self,
        viewer: &Viewer,
        asker: &Client,
        job: JobId,
        client: Option<&str>,
    ) -> ReadReply {
        let (rec, a) = match self.run_of(viewer, &job, client).await {
            Ok(found) => found,
            Err(reply) => return reply,
        };
        let key = &rec.job.key;
        let mut parts = None;
        let text = match self.find(key) {
            Some(j) if j.runner.is_none() => match (a.sees_fields(), self.waits.get(key)) {
                (true, Some(w)) => {
                    let detail = self.wait_detail(viewer, key);
                    let holders = match (self.wait_codes.get(key), &detail) {
                        (Some(&"runner_busy"), Some(d)) if !d.blockers().is_empty() => {
                            format!(" with {}", d.blockers())
                        }
                        _ => String::new(),
                    };
                    let bound = detail
                        .as_ref()
                        .map(|d| format!("; {}", d.bound()))
                        .unwrap_or_default();
                    let slot_wait = detail.as_ref().and_then(|d| d.slot_wait());
                    parts = Some(Box::new(WaitParts {
                        reason: match &slot_wait {
                            Some(slot) => format!("{slot}: {w}"),
                            None => w.to_string(),
                        },
                        ..WaitParts::default()
                    }));
                    match slot_wait {
                        Some(slot) => format!("{slot}: {w}{holders}{bound}"),
                        None => format!("waits: {w}{holders}{bound}"),
                    }
                }
                _ => "waits in the queue".to_string(),
            },
            Some(j) if j.started_at.is_none() => self.granted_text(j),
            Some(j) => {
                let name = j.runner.as_deref().unwrap_or_default();
                let zone = self.runners.get(name).map(|slot| {
                    self.site.zone_between(
                        &j.entry.client.endpoint,
                        &j.entry.client.label,
                        &slot.endpoint,
                        name,
                    )
                });
                match zone {
                    Some(z) => format!("running on runner {name} (zone {z})"),
                    None => format!("running on runner {name}"),
                }
            }
            None => finished_text(&rec.job, a.sees_fields()),
        };
        let text = match self.find(key) {
            Some(j) if j.runner.is_none() && a.sees_fields() => {
                let refused = self.refused(&j.entry);
                if let Some(p) = parts.as_mut() {
                    p.unsuited = refused.clone();
                }
                if refused.is_empty() {
                    text
                } else {
                    format!(
                        "{text}; runners that do not suit it: {}",
                        refused.join("; ")
                    )
                }
            }
            _ => text,
        };
        let text = match self.find(key) {
            Some(j) if a.sees_fields() && !j.spec.labels.is_empty() => {
                if let Some(p) = parts.as_mut() {
                    p.labels = j.spec.labels.clone();
                }
                format!("{text}; profile labels: {}", j.spec.labels.join(", "))
            }
            _ => text,
        };
        let text = match self.find(key) {
            Some(j) if a.sees_fields() && j.started_at.is_none() => {
                let origin = self.policy.policy().priority_origin(&j.entry).describe();
                if let Some(p) = parts.as_mut() {
                    p.priority = Some(origin.clone());
                }
                format!("{text}; priority: {origin}")
            }
            _ => text,
        };
        let preferred = self
            .find(key)
            .filter(|_| a.sees_fields())
            .and_then(|j| self.policy.policy().runner_order_reason(&j.entry));
        if let Some(p) = parts.as_mut() {
            p.runner_order = preferred.as_ref().map(|r| r.to_string());
        }
        let text = match preferred {
            Some(reason) => format!("{text}\nrunner order: {reason}"),
            None => text,
        };
        let detail = match self.find(key) {
            Some(j) if j.runner.is_none() && a.sees_fields() => self.wait_detail(viewer, key),
            _ => None,
        };
        let fits = match (a.sees_fields(), self.find(key)) {
            (false, _) => None,
            (true, Some(j)) => Some(self.fit_list_of(&j.entry)),
            (true, None) => crate::api::stored_needs(&rec)
                .map(|needs| self.fit_list_for_intake(asker, &needs.requirements)),
        };
        ReadReply::Explain {
            job,
            text,
            detail: detail.map(Box::new),
            fits,
            wait: parts,
        }
    }

    /// Who the queued order `key` waits for and the upper bound of its wait, when it waits for
    /// capacity: the jobs that hold a runner and the orders ahead of it in the queue. Jobs the
    /// viewer may not see are summed and not named.
    fn wait_detail(&self, viewer: &Viewer, key: &JobKey) -> Option<WaitDetail> {
        let code = self.wait_codes.get(key)?;
        if !CAPACITY_WAITS.contains(code) {
            return None;
        }
        let now = self.now();
        let entries: Vec<_> = self.queue.iter().map(|j| j.entry.clone()).collect();
        let order = self.policy.policy().order(&entries, &self.served, now);
        let place = order.iter().position(|&i| &self.queue[i].key == key)?;
        let mut detail = WaitDetail::default();
        let mut add = |job: &super::Job, running: bool| {
            let timeout_s = job.entry.order.requirements.timeout_s;
            let elapsed_s = match (running, job.started_at) {
                (true, Some(at)) => now.millis_since(at) / 1000,
                _ => 0,
            };
            detail.bound_s += timeout_s.saturating_sub(elapsed_s);
            match self.access_to(viewer, &job.key.client).sees_fields() {
                true => detail.blocking.push(BlockingJob {
                    job: job.key.job.clone(),
                    label: Some(job.spec.identity.label.clone()),
                    profile: Some(job.spec.profile.clone()),
                    running,
                    elapsed_s,
                    timeout_s,
                    slot: None,
                }),
                false => detail.unnamed += 1,
            }
        };
        for job in self.active.iter().filter(|h| h.runner.is_some()) {
            add(job, true);
        }
        for &i in &order[..place] {
            add(&self.queue[i], false);
        }
        let slots = self.held_slot_blockers(now);
        let at = detail.blocking.iter().filter(|b| b.running).count();
        detail.bound_s += slots
            .iter()
            .map(|b| b.timeout_s.saturating_sub(b.elapsed_s))
            .sum::<u64>();
        detail.blocking.splice(at..at, slots);
        Some(detail)
    }

    fn granted_text(&self, j: &super::Job) -> String {
        let now = self.now();
        let runner = j.runner.as_deref().unwrap_or_default();
        let mut text = format!(
            "assigned to runner {runner}, waiting to start for {}",
            age_text(now.millis_since(j.assigned_at))
        );
        if let Some(slot) = self.runners.get(runner) {
            text.push_str(&format!(
                "; the runner answered {} ago",
                age_text(now.millis_since(slot.last_heard))
            ));
            match slot.liveness(now) {
                RunnerLiveness::Online => {}
                RunnerLiveness::Stale => text.push_str(" (stale)"),
                RunnerLiveness::Offline => text.push_str(" (offline)"),
            }
            if slot.draining {
                text.push_str(&format!(
                    "; the runner is draining{} and takes no new job",
                    match slot.drain_reason {
                        Some(DrainReason::Upgrade) => " for an upgrade",
                        Some(DrainReason::Lock) => " while an upgrade runs",
                        Some(DrainReason::Down) => " to stop",
                        None => "",
                    }
                ));
            }
        }
        if let Some(due) = super::lost::start_deadline(j, self.start_s()) {
            text.push_str(&format!(
                "; the order goes back to the queue {} if the runner has not started it",
                match due.0.saturating_sub(now.0) {
                    0 => "now".to_string(),
                    left => format!("in {}", age_text(left)),
                }
            ));
        }
        if let Some(c) = &j.cancel {
            text.push_str(&format!(
                "; cancelled by {}, the runner has not released it",
                c.by
            ));
        }
        text
    }
    pub(crate) async fn log(
        &self,
        viewer: &Viewer,
        job: &JobId,
        client: Option<&str>,
        step: Option<String>,
        tail: Option<u64>,
    ) -> Result<String, ReadReply> {
        let (rec, a) = self.run_of(viewer, job, client).await?;
        if !a.sees_log() {
            return Err(ReadReply::Denied {
                reason: "the full log goes only to the client that owns the run".into(),
            });
        }
        let bytes = self.store.read_log(&rec.job.key).await.unwrap_or_default();
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if let Some(step) = step {
            text = step_section(&text, &step);
        }
        Ok(match tail {
            Some(n) => last_lines(&text, n as usize)
                .iter()
                .map(|l| format!("{l}\n"))
                .collect(),
            None => text,
        })
    }

    async fn tail(&self, key: &JobKey, n: usize) -> Vec<String> {
        let bytes = self
            .store
            .read_log_tail(key, TAIL_BYTES)
            .await
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        last_lines(&text, n).iter().map(|l| l.to_string()).collect()
    }

    async fn stats(&self, viewer: &Viewer, f: StatsFilter) -> ReadReply {
        let by_fields = f.project.is_some() || f.profile.is_some();
        let query = StatsQuery {
            client: if viewer.owner {
                f.client
            } else {
                Some(viewer.key.clone())
            },
            project: f.project,
            profile: f.profile,
            since: f.since,
        };
        match self.stats_of(viewer, query, by_fields).await {
            Ok(view) => ReadReply::Stats(view),
            Err(e) => ReadReply::Failed {
                message: e.to_string(),
            },
        }
    }

    async fn stats_of(
        &self,
        viewer: &Viewer,
        query: StatsQuery,
        by_fields: bool,
    ) -> Result<StatsView, StoreError> {
        let mut view = stats_view(&self.store.stats(&query).await?);
        view.own_only = Some(!viewer.owner);
        if !viewer.owner && self.others_readable(by_fields) {
            let pool = self
                .store
                .stats(&StatsQuery {
                    client: None,
                    ..query
                })
                .await?;
            view.others = Some(others_of(&pool, &viewer.key));
        }
        Ok(view)
    }
}

fn source_of(job: &super::Job) -> WireSource {
    match job.spec.identity.source {
        lr_core::Source::Session => WireSource::Session,
        lr_core::Source::Github(_) => WireSource::Github,
    }
}

fn state_name(s: JobState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn finished_text(row: &JobRow, full: bool) -> String {
    let reason = crate::api::reason_of(row.cancel_reason.as_deref());
    let mut text = match (&reason, row.state) {
        (Some(code @ ReasonCode::Rejected(RejectReason::RunnerOffline)), JobState::Cancelled) => {
            format!("rejected after waiting an hour: {} ({code})", code.words())
        }
        (Some(code), JobState::Cancelled) if code.is_rejection() => {
            format!("rejected at intake: {} ({code})", code.words())
        }
        (Some(code), JobState::Cancelled) => {
            format!("cancelled: {} ({code})", code.words())
        }
        (Some(code), state) => {
            format!("finished: {}, {} ({code})", state_name(state), code.words())
        }
        (None, state) => format!("finished: {}", state_name(state)),
    };
    if !full {
        return text;
    }
    if let Some(by) = row.cancelled_by.as_deref().filter(|b| !b.is_empty()) {
        text.push_str(&format!("; by: {by}"));
    }
    let detail = row.cancel_reason.as_deref().and_then(|r| match reason {
        Some(_) => r.split_once(": ").map(|(_, d)| d),
        None => Some(r),
    });
    if let Some(d) = detail {
        text.push_str(&format!("; {d}"));
    }
    if let Some(peaks) = peaks_text(row) {
        text.push_str(&format!("; {peaks}"));
    }
    if let Some(held) = &row.cpu_held {
        text.push_str(&format!("; {}", held.note()));
    }
    text
}

fn age_text(ms: u64) -> String {
    match ms / 1000 {
        0..=59 => format!("{} s", ms / 1000),
        60..=3599 => format!("{} min", ms / 60_000),
        _ => format!("{} h {} min", ms / 3_600_000, ms / 60_000 % 60),
    }
}

fn not_found(job: &JobId) -> ReadReply {
    not_found_text(format!("job {job}"))
}

fn not_found_text(what: String) -> ReadReply {
    ReadReply::NotFound { what }
}

fn log_chunk(req: u64, text: String, end: bool) -> BrokerToHub {
    BrokerToHub::LogChunk(LogChunk { req, text, end })
}

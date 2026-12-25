//! The [`DashboardSnapshot`] model of the dashboard and of `status --html` (spec 9.2), built
//! from the answers of every reachable broker and the hub's own orders.

use crate::commands::history_cmd::is_moved;
use crate::commands::view::{known_brokers, problem, read, read_all};
use crate::dashboard_history::{history_slice, HistorySlice};
use crate::ipc_client::IpcClient;
use crate::needs_rows::{mask_needs, needs_rows};
use crate::runner_rows::{runner_jobs, runner_rows, FINISHED_JOBS};
use lr_abstractions::HistoryWindow;
use lr_core::{JobId, JobState, Timestamp};
use lr_obs::Redactor;
use lr_proto::{
    effective_limit, ending_words, BrokerRunners, BrokerStatus, CliReply, CliRequest, DashboardJob,
    DashboardList, DashboardSnapshot, GridCount, HeldSlot, HistoryFilter, HistoryPage, HubOrder,
    JobDetail, JobSummary, PoolLoad, ReadReply, ReadRequest, RunnerCardRows, SilentBroker,
    StatusFilter, StepView, WaitingSlot, HISTORY_LIMIT_MAX,
};
use std::time::Duration;

/// How long the dashboard waits for the hub's list of its orders.
pub const ORDERS_WAIT: Duration = Duration::from_secs(5);

/// How many finished runs of a broker the model carries by default; a page may ask for more, up
/// to what the broker serves at most.
pub const HISTORY_LIMIT: u64 = 100;

/// A card from a list summary: the order fields the summary carries (source, directory, note,
/// run link) are copied, so a summary its broker masked leaves them empty.
pub fn detail_of(summary: JobSummary, steps: Vec<StepView>, wait: Option<String>) -> JobDetail {
    JobDetail {
        runner_os: None,
        note: summary.note.clone(),
        cwd: summary.cwd.clone(),
        os_user: None,
        source: summary.source,
        github_run_url: summary.github_run_url.clone(),
        summary,
        steps,
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: wait,
        cancel_text: None,
        needs: None,
    }
}

fn job(broker: &str, list: DashboardList, detail: JobDetail) -> DashboardJob {
    let needs = detail.needs.as_ref().map(needs_rows).unwrap_or_default();
    let ending = ending_words(&detail);
    DashboardJob {
        slot: None,
        waiting_slot: None,
        broker: Some(broker.to_string()),
        list,
        position: None,
        detail,
        last_lines: Vec::new(),
        stale: false,
        wait_code: None,
        priority: None,
        requested: None,
        needs,
        ending,
        moved_from: Vec::new(),
    }
}

/// The running row of a held slot: `ci (slot)` on the runner `ci`, started when the slot was
/// granted, with its time to live as the timeout.
fn slot_job(broker: &str, slot: HeldSlot) -> DashboardJob {
    let mut summary = slot_summary(&slot.runner, JobState::Running, slot.held_since);
    summary.started_at = Some(slot.held_since);
    summary.timeout_s = Some(slot.ttl_s);
    let mut j = job(
        broker,
        DashboardList::Running,
        detail_of(summary, Vec::new(), None),
    );
    j.detail.summary.client_label = slot.client_label.clone().unwrap_or_default();
    j.priority = slot.priority;
    j.slot = Some(slot);
    j
}

/// The queued row of a waiting slot: `ci (slot)` for the runner `ci`, queued when its hook
/// asked, with what it waits for as the wait.
fn waiting_slot_job(broker: &str, slot: WaitingSlot) -> DashboardJob {
    let summary = slot_summary(&slot.runner, JobState::Queued, slot.waiting_since);
    let wait = crate::commands::view::waiting_slot_text(&slot);
    let mut j = job(
        broker,
        DashboardList::Queued,
        detail_of(summary, Vec::new(), Some(wait)),
    );
    j.wait_code = slot.wait_code.clone();
    j.detail.summary.client_label = slot.client_label.clone().unwrap_or_default();
    j.priority = slot.priority;
    j.waiting_slot = Some(slot);
    j
}

fn slot_summary(runner: &str, state: JobState, since: Timestamp) -> JobSummary {
    JobSummary {
        job: JobId(format!("{runner} (slot)")),
        client_label: String::new(),
        state,
        platform: None,
        runner: Some(runner.to_string()),
        queued_at: since,
        started_at: None,
        finished_at: None,
        exit_code: None,
        reason: None,
        project: None,
        label: None,
        profile: None,
        source: None,
        note: None,
        cwd: None,
        timeout_s: None,
        github_run_url: None,
        peak_mem_mb: None,
        peak_disk_mb: None,
        labels: Vec::new(),
        cancelled_by: None,
        zone: None,
        priority: None,
        rule: None,
    }
}

fn now() -> Timestamp {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    Timestamp(ms)
}

/// The finished runs of `broker` as cards: full records with steps and canceller from a broker
/// that answers [`ReadRequest::HistoryDetails`], else cards from the history list. Each card is
/// masked by its broker for this hub's key.
pub async fn finished_runs(
    client: &IpcClient,
    broker: &str,
    filter: HistoryFilter,
) -> Vec<JobDetail> {
    finished_page(client, broker, filter).await.0
}

/// As [`finished_runs`], with how many runs the broker holds in all for the filter; `None` from
/// a broker that does not report it, which also ignores an offset.
pub async fn finished_page(
    client: &IpcClient,
    broker: &str,
    filter: HistoryFilter,
) -> (Vec<JobDetail>, Option<u64>) {
    let BrokerPage { cards, total, .. } = try_read_history(client, broker, filter)
        .await
        .unwrap_or_default();
    let cards = cards
        .into_iter()
        .filter(|d| d.summary.state.is_final())
        .collect();
    (cards, total)
}

#[derive(Default)]
pub(crate) struct BrokerPage {
    pub(crate) cards: Vec<JobDetail>,
    pub(crate) total: Option<u64>,
    pub(crate) moved: Option<u64>,
}

pub(crate) async fn try_read_history(
    client: &IpcClient,
    broker: &str,
    filter: HistoryFilter,
) -> Result<BrokerPage, String> {
    let details = read(client, broker, ReadRequest::HistoryDetails(filter.clone())).await;
    match details {
        Ok(ReadReply::Details {
            jobs, total, moved, ..
        }) => Ok(BrokerPage {
            cards: jobs,
            total,
            moved,
        }),
        _ => match read(client, broker, ReadRequest::History(filter)).await? {
            ReadReply::History {
                jobs, total, moved, ..
            } => Ok(BrokerPage {
                cards: jobs
                    .into_iter()
                    .map(|s| detail_of(s, Vec::new(), None))
                    .collect(),
                total,
                moved,
            }),
            other => Err(problem(broker, &other)),
        },
    }
}

/// The model of the dashboard and of `status --html` from every reachable broker: running jobs
/// and the queue (filtered by `filter`), finished runs when `history`, runners and statistics.
/// The last lines of running jobs pass `redactor`.
pub async fn build_snapshot(
    client: &IpcClient,
    filter: &StatusFilter,
    history: bool,
    redactor: &Redactor,
) -> Result<DashboardSnapshot, String> {
    let window = history.then(HistoryWindow::default);
    build_snapshot_page(client, filter, window, redactor).await
}

/// As [`build_snapshot`], with the part of the history that `window` names (none without
/// history), searched and paged over all brokers together ([`history_slice`]). A broker that
/// does not report its total cannot page: it gives its first page only, and the snapshot then
/// carries no paging.
pub async fn build_snapshot_page(
    client: &IpcClient,
    filter: &StatusFilter,
    window: Option<HistoryWindow>,
    redactor: &Redactor,
) -> Result<DashboardSnapshot, String> {
    let brokers = known_brokers(client).await?;
    let limit = effective_limit(
        window.as_ref().and_then(|w| w.limit),
        HISTORY_LIMIT,
        HISTORY_LIMIT_MAX,
    );
    let (mut queue_shown, mut queue_all, mut queue_known) = (0u64, 0u64, true);
    let mut snap = DashboardSnapshot {
        taken_at: now(),
        brokers: brokers.clone(),
        jobs: Vec::new(),
        runners: Vec::new(),
        runner_cards: Vec::new(),
        history_page: None,
        queue_count: None,
        history_silent: Vec::new(),
        queue_silent: Vec::new(),
    };
    let live: Vec<&BrokerStatus> = brokers.iter().filter(|b| b.available).collect();
    let mut asked = Vec::new();
    for b in &live {
        asked.push((b.name.clone(), ReadRequest::Status(filter.clone())));
        asked.push((b.name.clone(), ReadRequest::Runners));
    }
    let mut answers = read_all(client, asked).await.into_iter();
    let mut answered = Vec::new();
    let mut read_from = Vec::new();
    for b in live {
        let name = b.name.as_str();
        let (status, runners_reply) = (answers.next(), answers.next());
        let status = match status {
            Some(Ok(ReadReply::Status(status))) => *status,
            other => {
                let why = match other {
                    Some(Err(e)) => e,
                    _ => "the broker gave no status".to_string(),
                };
                answered.push((name, Err(why)));
                continue;
            }
        };
        read_from.push(name.to_string());
        for mut r in status.running {
            let mut j = job(
                name,
                DashboardList::Running,
                detail_of(r.summary, r.steps, None),
            );
            j.last_lines = r
                .last_lines
                .iter()
                .map(|l| redactor.redact_text(l))
                .collect();
            j.requested = r.requested;
            if let Some(needs) = r.needs.as_mut() {
                mask_needs(needs, redactor);
                j.needs = needs_rows(needs);
            }
            snap.jobs.push(j);
        }
        queue_shown += status.queue.len() as u64;
        match status.queue_total {
            Some(t) => queue_all += u64::from(t),
            None => queue_known = false,
        }
        for mut q in status.queue {
            if let Some(needs) = q.needs.as_mut() {
                mask_needs(needs, redactor);
            }
            let wait = crate::commands::view::wait_text(&q);
            let mut j = job(
                name,
                DashboardList::Queued,
                detail_of(q.summary, Vec::new(), wait),
            );
            j.position = Some(q.position);
            j.wait_code = q.wait_code;
            j.priority = q.priority;
            j.requested = q.requested;
            j.needs = q.needs.as_ref().map(needs_rows).unwrap_or_default();
            snap.jobs.push(j);
        }
        snap.jobs
            .extend(status.slots.into_iter().map(|s| slot_job(name, s)));
        snap.jobs.extend(
            status
                .waiting_slots
                .into_iter()
                .map(|s| waiting_slot_job(name, s)),
        );
        answered.push((name, Ok((status.pool, runners_reply))));
    }
    if window.is_some() {
        snap.history_silent = unread_histories(&brokers, &answered);
    }
    if let Some(window) = window.as_ref().filter(|_| !read_from.is_empty()) {
        let HistorySlice {
            runs,
            total,
            approximate,
            silent,
        } = history_slice(client, &read_from, filter, window, snap.taken_at).await;
        for mut run in runs {
            if let Some(needs) = run.detail.needs.as_mut() {
                mask_needs(needs, redactor);
            }
            let mut row = job(&run.broker, DashboardList::History, run.detail);
            row.moved_from = run.moved_from;
            snap.jobs.push(row);
        }
        snap.history_silent.extend(silent);
        snap.history_page = total.map(|total| HistoryPage {
            offset: window.offset,
            limit,
            total,
            approximate,
            partial: false,
        });
    }
    let mut recent = match window {
        Some(_) => finished_on_runners(client, filter, &answered).await,
        None => Vec::new(),
    };
    for (name, answer) in answered {
        let (pool, runners_reply) = match answer {
            Ok(read) => read,
            Err(why) => {
                snap.runners.push(unread_runners(name, &why));
                continue;
            }
        };
        let runners_reply = match runners_reply {
            Some(Ok(reply)) => Ok(reply),
            Some(Err(e)) => Err(e),
            None => Err("no answer".to_string()),
        };
        let runners_reply = match runners_reply {
            Ok(ReadReply::Runners { runners, .. }) => Ok(runners),
            Ok(other) => Err(crate::commands::view::problem(name, &other)),
            Err(e) => Err(e),
        };
        match runners_reply {
            Err(why) => snap.runners.push(unread_runners(name, &why)),
            Ok(runners) => {
                let on_broker: Vec<JobSummary> = snap
                    .jobs
                    .iter()
                    .filter(|j| {
                        j.broker.as_deref() == Some(name)
                            && j.list != DashboardList::History
                            && j.slot.is_none()
                            && j.waiting_slot.is_none()
                    })
                    .map(|j| j.detail.summary.clone())
                    .chain(
                        recent
                            .extract_if(.., |(broker, _)| broker == name)
                            .map(|(_, s)| s),
                    )
                    .collect();
                snap.runner_cards
                    .extend(runners.iter().map(|r| RunnerCardRows {
                        broker: name.to_string(),
                        runner: r.name.clone(),
                        rows: runner_rows(r, &runner_jobs(&r.name, &on_broker)),
                    }));
                snap.runners.push(BrokerRunners {
                    broker: name.to_string(),
                    pool,
                    runners,
                    stale: false,
                    note: None,
                    pending: false,
                });
            }
        }
    }
    if queue_known && brokers.iter().any(|b| b.available) {
        snap.queue_count = Some(GridCount {
            shown: queue_shown,
            total: queue_all,
        });
    }
    add_hub_orders(&mut snap, hub_orders(client).await, filter);
    let order = hub_queue_order(client, filter, &snap).await;
    number_queue(&mut snap, &order);
    Ok(snap)
}

async fn finished_on_runners(
    client: &IpcClient,
    filter: &StatusFilter,
    answered: &[Answered<'_>],
) -> Vec<(String, JobSummary)> {
    let mut asked = Vec::new();
    for (name, answer) in answered {
        let Ok((_, Some(Ok(ReadReply::Runners { runners, .. })))) = answer else {
            continue;
        };
        for r in runners {
            let finished = HistoryFilter {
                project: filter.project.clone(),
                source: filter.source,
                label: filter.label.clone(),
                runner: Some(r.name.clone()),
                limit: Some(FINISHED_JOBS as u64 * 4),
                ..HistoryFilter::default()
            };
            asked.push((name.to_string(), ReadRequest::History(finished)));
        }
    }
    let brokers: Vec<String> = asked.iter().map(|(b, _)| b.clone()).collect();
    let mut found = Vec::new();
    for (broker, reply) in brokers.iter().zip(read_all(client, asked).await) {
        if let Ok(ReadReply::History { jobs, .. }) = reply {
            found.extend(
                jobs.into_iter()
                    .filter(|s| s.state.is_final())
                    .map(|s| (broker.clone(), s)),
            );
        }
    }
    found
}

type Answered<'a> = (
    &'a str,
    Result<(PoolLoad, Option<Result<ReadReply, String>>), String>,
);

/// Whether two rows are of one order: a job id is unique only within a client, and a row of the
/// hub may carry no client.
fn same_order(a: &JobSummary, b: &JobSummary) -> bool {
    let (x, y) = (&a.client_label, &b.client_label);
    a.job == b.job && (x == y || x.is_empty() || y.is_empty())
}

fn gave_back(j: &DashboardJob) -> bool {
    j.list == DashboardList::History && is_moved(&j.detail.summary)
}

pub type QueueKey = (std::cmp::Reverse<i64>, Timestamp, String, String);

/// The order of every waiting order of the hub's brokers: priority first (higher before lower),
/// then the time it was queued, then the broker and the job id so that equal keys keep one
/// stable order. With a project, source or label filter the brokers' answers hold only the
/// matching rows, so the whole queues are read once more to number the visible rows by the
/// order of all.
async fn hub_queue_order(
    client: &IpcClient,
    filter: &StatusFilter,
    snap: &DashboardSnapshot,
) -> Vec<QueueKey> {
    let filtered = filter.project.is_some() || filter.label.is_some() || filter.source.is_some();
    let mut keys: Vec<QueueKey> = Vec::new();
    if !filtered {
        for j in snap.jobs.iter().filter(|j| j.list == DashboardList::Queued) {
            if j.waiting_slot.is_none() && j.slot.is_none() {
                keys.push(key_of(
                    j.priority,
                    j.detail.summary.queued_at,
                    j.broker.as_deref().unwrap_or(""),
                    &j.detail.summary.job,
                ));
            }
        }
    } else {
        let live: Vec<String> = snap
            .brokers
            .iter()
            .filter(|b| b.available)
            .map(|b| b.name.clone())
            .collect();
        keys = whole_queue_keys(client, &live).await;
    }
    keys.sort();
    keys
}

/// The keys of the whole queues of `brokers`, read without any filter, unsorted.
pub async fn whole_queue_keys(client: &IpcClient, brokers: &[String]) -> Vec<QueueKey> {
    let whole = StatusFilter {
        limit: Some(lr_proto::STATUS_LIMIT_MAX),
        ..StatusFilter::default()
    };
    let asked = brokers
        .iter()
        .map(|b| (b.clone(), ReadRequest::Status(whole.clone())))
        .collect();
    let mut keys = Vec::new();
    for (b, reply) in brokers.iter().zip(read_all(client, asked).await) {
        if let Ok(ReadReply::Status(v)) = reply {
            for q in &v.queue {
                keys.push(key_of(q.priority, q.summary.queued_at, b, &q.summary.job));
            }
        }
    }
    keys
}

/// The key of a queued order in the one order of the hub.
pub fn queue_key(priority: Option<i64>, queued: Timestamp, broker: &str, job: &JobId) -> QueueKey {
    key_of(priority, queued, broker, job)
}

fn key_of(priority: Option<i64>, queued: Timestamp, broker: &str, job: &JobId) -> QueueKey {
    (
        std::cmp::Reverse(priority.unwrap_or(0)),
        queued,
        broker.to_string(),
        job.0.clone(),
    )
}

/// Gives the queued rows their number in the one sequence of the hub (1 for the order served
/// first), whatever filter shows them.
pub fn number_queue(snap: &mut DashboardSnapshot, order: &[QueueKey]) {
    for j in snap
        .jobs
        .iter_mut()
        .filter(|j| j.list == DashboardList::Queued && j.position.is_some())
    {
        let key = key_of(
            j.priority,
            j.detail.summary.queued_at,
            j.broker.as_deref().unwrap_or(""),
            &j.detail.summary.job,
        );
        if let Ok(at) = order.binary_search(&key) {
            j.position = Some(at as u32 + 1);
        }
    }
}

/// The placeholder row of a broker that is reachable but did not answer the read: no runners,
/// marked stale with the reason, so the page names the reason instead of "OS unknown"; the last
/// known runners replace it in [`keep_last_known`].
fn unread_runners(broker: &str, why: &str) -> BrokerRunners {
    BrokerRunners {
        broker: broker.to_string(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 0,
            used_cpu: 0,
            total_cpu: 0,
        },
        runners: Vec::new(),
        stale: true,
        note: Some(why.to_string()),
        pending: false,
    }
}

fn unread_histories(brokers: &[BrokerStatus], answered: &[Answered<'_>]) -> Vec<SilentBroker> {
    let down = brokers.iter().filter(|b| !b.available);
    let mute = answered.iter().filter_map(|(name, answer)| {
        let note = answer.as_ref().err()?.clone();
        Some(SilentBroker {
            broker: name.to_string(),
            note,
            pending: false,
        })
    });
    down.map(|b| SilentBroker {
        broker: b.name.clone(),
        note: "no connection".to_string(),
        pending: false,
    })
    .chain(mute)
    .collect()
}

/// The hub's active orders; empty when the hub does not answer within [`ORDERS_WAIT`].
pub async fn hub_orders(client: &IpcClient) -> Vec<HubOrder> {
    let call = client.call::<_, CliReply>(&CliRequest::Orders);
    match tokio::time::timeout(ORDERS_WAIT, call).await {
        Ok(Ok(CliReply::Orders { orders, .. })) => orders,
        _ => Vec::new(),
    }
}

fn matches(filter: &StatusFilter, s: &JobSummary) -> bool {
    filter
        .project
        .as_ref()
        .is_none_or(|p| s.project.as_ref() == Some(p))
        && filter
            .label
            .as_ref()
            .is_none_or(|l| s.label.as_ref() == Some(l))
        && filter.source.is_none_or(|w| s.source == Some(w))
}

/// Adds the orders of the hub the brokers did not report: those waiting in its outbox, and
/// those of an unreachable broker, marked stale (spec 9.3).
pub fn add_hub_orders(snap: &mut DashboardSnapshot, orders: Vec<HubOrder>, filter: &StatusFilter) {
    for o in orders.into_iter().filter(|o| matches(filter, &o.summary)) {
        if snap
            .jobs
            .iter()
            .any(|j| same_order(&j.detail.summary, &o.summary) && !gave_back(j))
        {
            continue;
        }
        let reachable = |b: &str| snap.brokers.iter().any(|s| s.name == b && s.available);
        let (list, stale) = match (&o.broker, o.outbox) {
            (_, true) => (DashboardList::Outbox, false),
            (Some(b), false) if !reachable(b) => match o.summary.state {
                JobState::Running => (DashboardList::Running, true),
                _ => (DashboardList::Queued, true),
            },
            _ => continue,
        };
        snap.jobs.push(DashboardJob {
            broker: o.broker,
            stale,
            ..job("", list, detail_of(o.summary, Vec::new(), None))
        });
    }
}

/// Keeps the last known rows of every broker `snap` found unreachable, marked stale: its jobs
/// (in place of the hub's thinner rows of the same jobs), its runners and their cards (spec 9.3).
/// The last known end of an order replaces the row that says only that the order was moved, also
/// when its broker is reachable but did not give its history.
pub fn keep_last_known(snap: &mut DashboardSnapshot, last: Option<&DashboardSnapshot>) {
    let Some(last) = last else {
        return;
    };
    let down: Vec<String> = snap
        .brokers
        .iter()
        .filter(|b| !b.available)
        .map(|b| b.name.clone())
        .collect();
    let of_down = |b: &Option<String>| b.as_ref().is_some_and(|b| down.contains(b));
    let mute: Vec<String> = snap
        .history_silent
        .iter()
        .map(|s| s.broker.clone())
        .collect();
    let of_mute = |b: &Option<String>| b.as_ref().is_some_and(|b| mute.contains(b));
    for old in last
        .jobs
        .iter()
        .filter(|j| of_down(&j.broker) || of_mute(&j.broker))
        .filter(|j| j.list != DashboardList::Outbox)
    {
        let same = |j: &DashboardJob| same_order(&j.detail.summary, &old.detail.summary);
        let ended = old.list == DashboardList::History && !gave_back(old);
        let known = snap.jobs.iter().position(|j| same(j) && !gave_back(j));
        let moved = snap.jobs.iter().position(|j| same(j) && gave_back(j));
        let mut kept = DashboardJob {
            stale: true,
            ..old.clone()
        };
        match (known, moved) {
            (Some(i), _) if snap.jobs[i].stale && of_down(&old.broker) => snap.jobs[i] = kept,
            (Some(_), _) => {}
            (None, Some(i)) if ended => {
                if kept.moved_from.is_empty() {
                    let row = &snap.jobs[i];
                    kept.moved_from = row.moved_from.iter().chain(&row.broker).cloned().collect();
                }
                snap.jobs[i] = kept;
            }
            (None, Some(_)) if gave_back(old) => {}
            (None, _) if of_down(&old.broker) => snap.jobs.push(kept),
            (None, _) => {}
        }
    }
    for old in last.runners.iter().filter(|r| !r.runners.is_empty()) {
        let unread = snap
            .runners
            .iter()
            .position(|r| r.broker == old.broker && r.stale && r.runners.is_empty());
        let absent =
            down.contains(&old.broker) && !snap.runners.iter().any(|r| r.broker == old.broker);
        if unread.is_none() && !absent {
            continue;
        }
        let note = unread.and_then(|i| snap.runners[i].note.clone());
        let kept = BrokerRunners {
            stale: true,
            note: note.or_else(|| old.note.clone()),
            ..old.clone()
        };
        match unread {
            Some(i) => snap.runners[i] = kept,
            None => snap.runners.push(kept),
        }
        snap.runner_cards.extend(
            last.runner_cards
                .iter()
                .filter(|c| c.broker == old.broker)
                .cloned(),
        );
    }
}

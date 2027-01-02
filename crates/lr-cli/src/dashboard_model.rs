//! The [`DashboardSnapshot`] model of the dashboard and of `status --html` (spec 9.2), built
//! from the answers of every reachable broker and the hub's own orders.

use crate::commands::history_cmd::is_moved;
use crate::commands::view::{known_brokers, problem, read, read_all};
use crate::dashboard_history::{history_slice, HistorySlice, OneClient};
use crate::dashboard_reads::{Got, Missing};
use crate::ipc_client::IpcClient;
use crate::needs_rows::{mask_needs, needs_rows};
use crate::runner_rows::{runner_jobs, runner_rows, FINISHED_JOBS};
use lr_abstractions::HistoryWindow;
use lr_core::{JobId, JobState, Timestamp};
use lr_obs::Redactor;
use lr_proto::{
    effective_limit, ending_words, BrokerRunners, BrokerStatus, CliReply, CliRequest, DashboardJob,
    DashboardList, DashboardSnapshot, GridCount, HeldSlot, HistoryFilter, HistoryPage, HubOrder,
    JobDetail, JobNeeds, JobSummary, PoolLoad, ReadReply, ReadRequest, RunnerCardRows, RunnerInfo,
    SilentBroker, StatusFilter, StatusView, StepView, WaitingSlot, HISTORY_LIMIT_MAX,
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
        cpu_held: None,
        labels: Vec::new(),
        cancelled_by: None,
        zone: None,
        priority: None,
        rule: None,
    }
}

pub(crate) fn now() -> Timestamp {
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
    pub(crate) selected: bool,
}

pub(crate) async fn try_read_history(
    client: &IpcClient,
    broker: &str,
    filter: HistoryFilter,
) -> Result<BrokerPage, String> {
    let details = read(client, broker, ReadRequest::HistoryDetails(filter.clone())).await;
    match details {
        Ok(ReadReply::Details {
            jobs,
            total,
            moved,
            selected,
            ..
        }) => Ok(BrokerPage {
            cards: jobs,
            total,
            moved,
            selected,
        }),
        _ => match read(client, broker, ReadRequest::History(filter)).await? {
            ReadReply::History {
                jobs,
                total,
                moved,
                selected,
                ..
            } => Ok(BrokerPage {
                cards: jobs
                    .into_iter()
                    .map(|s| detail_of(s, Vec::new(), None))
                    .collect(),
                total,
                moved,
                selected,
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
/// history), searched and paged over all brokers together. A broker that does not report its
/// total cannot page: it gives its first page only, and the snapshot then carries no paging.
pub async fn build_snapshot_page(
    client: &IpcClient,
    filter: &StatusFilter,
    window: Option<HistoryWindow>,
    redactor: &Redactor,
) -> Result<DashboardSnapshot, String> {
    let brokers = known_brokers(client).await?;
    let taken_at = now();
    let names = available(&brokers);
    let lives = read_lives(client, &names, filter, window.is_some()).await;
    let lives: Vec<(String, Got<Live>)> = names
        .into_iter()
        .zip(lives.into_iter().map(Got::from))
        .collect();
    let history = match window {
        None => None,
        Some(window) => {
            let answered = lives.iter().filter(|(_, got)| got.value.is_some());
            let answered: Vec<String> = answered.map(|(name, _)| name.clone()).collect();
            let reads = OneClient { client, filter };
            let mut slice = history_slice(&reads, &answered, &window, taken_at).await;
            slice.silent.splice(0..0, silent_of(&lives));
            slice.total = slice.total.filter(|_| !answered.is_empty());
            Some((window, slice))
        }
    };
    let mut snap = assemble(taken_at, brokers, lives, history, redactor);
    add_hub_orders(&mut snap, hub_orders(client).await, filter);
    let order = hub_queue_order(client, filter, &snap).await;
    number_queue(&mut snap, &order);
    Ok(snap)
}

/// The names of the brokers of `brokers` the hub is connected to.
pub(crate) fn available(brokers: &[BrokerStatus]) -> Vec<String> {
    let up = brokers.iter().filter(|b| b.available);
    up.map(|b| b.name.clone()).collect()
}

/// What one broker tells about its running and queued jobs and its runners.
pub(crate) struct Live {
    status: StatusView,
    runners: Result<Vec<RunnerInfo>, String>,
    finished: Vec<JobSummary>,
}

/// The state of each of `brokers`, all asked at once; with `finished` also the last finished
/// runs of their runners.
pub(crate) async fn read_lives(
    client: &IpcClient,
    brokers: &[String],
    filter: &StatusFilter,
    finished: bool,
) -> Vec<Result<Live, String>> {
    let mut asked = Vec::new();
    for name in brokers {
        asked.push((name.clone(), ReadRequest::Status(filter.clone())));
        asked.push((name.clone(), ReadRequest::Runners));
    }
    let mut answers = read_all(client, asked).await.into_iter();
    let mut lives: Vec<Result<Live, String>> = Vec::new();
    for name in brokers {
        let (status, runners) = (answers.next(), answers.next());
        let runners = match runners {
            Some(Ok(ReadReply::Runners { runners, .. })) => Ok(runners),
            Some(Ok(other)) => Err(problem(name, &other)),
            Some(Err(e)) => Err(e),
            None => Err("no answer".to_string()),
        };
        lives.push(match status {
            Some(Ok(ReadReply::Status(status))) => Ok(Live {
                status: *status,
                runners,
                finished: Vec::new(),
            }),
            Some(Err(e)) => Err(e),
            _ => Err("the broker gave no status".to_string()),
        });
    }
    if finished {
        read_finished(client, brokers, filter, &mut lives).await;
    }
    lives
}

async fn read_finished(
    client: &IpcClient,
    brokers: &[String],
    filter: &StatusFilter,
    lives: &mut [Result<Live, String>],
) {
    let mut asked = Vec::new();
    let mut askers = Vec::new();
    for (i, live) in lives.iter().enumerate() {
        let runners = live.as_ref().ok().and_then(|l| l.runners.as_ref().ok());
        for r in runners.into_iter().flatten() {
            let finished = HistoryFilter {
                project: filter.project.clone(),
                source: filter.source,
                label: filter.label.clone(),
                runner: Some(r.name.clone()),
                limit: Some(FINISHED_JOBS as u64 * 4),
                ..HistoryFilter::default()
            };
            asked.push((brokers[i].clone(), ReadRequest::History(finished)));
            askers.push(i);
        }
    }
    for (i, reply) in askers.into_iter().zip(read_all(client, asked).await) {
        if let (Ok(live), Ok(ReadReply::History { jobs, .. })) = (&mut lives[i], reply) {
            let ended = jobs.into_iter().filter(|s| s.state.is_final());
            live.finished.extend(ended);
        }
    }
}

fn silent_of<T>(answers: &[(String, Got<T>)]) -> Vec<SilentBroker> {
    let silent = answers
        .iter()
        .filter_map(|(name, got)| Some(got.missing.as_ref()?.of(name)));
    silent.collect()
}

/// The snapshot of what the brokers answered: a broker of `lives` that did not is named in
/// `queue_silent`, and what is shown of it is from its older answer, marked stale.
pub(crate) fn assemble(
    taken_at: Timestamp,
    brokers: Vec<BrokerStatus>,
    lives: Vec<(String, Got<Live>)>,
    history: Option<(HistoryWindow, HistorySlice)>,
    redactor: &Redactor,
) -> DashboardSnapshot {
    let mut snap = DashboardSnapshot {
        taken_at,
        queue_silent: silent_of(&lives),
        brokers,
        jobs: Vec::new(),
        runners: Vec::new(),
        runner_cards: Vec::new(),
        history_page: None,
        queue_count: None,
        history_silent: Vec::new(),
    };
    let (mut shown, mut total) = (0u64, Some(0u64));
    for (name, got) in &lives {
        let missing = got.missing.as_ref().map(|m| m.of(name));
        let Some(live) = &got.value else {
            let why = missing.unwrap_or_else(|| Missing::failed("no answer".into()).of(name));
            snap.runners.push(unread_runners(&why));
            continue;
        };
        let mut jobs = live_jobs(name, &live.status, redactor);
        let zone = snap
            .brokers
            .iter()
            .find(|b| &b.name == name)
            .and_then(|b| b.zone);
        jobs.iter_mut().for_each(|j| {
            j.stale = missing.is_some();
            j.detail.summary.zone = zone.or(j.detail.summary.zone);
        });
        shown += live.status.queue.len() as u64;
        let held = live.status.queue_total.map(u64::from);
        total = total.zip(held).map(|(sum, held)| sum + held);
        let (runners, cards) = runners_of(name, live, &jobs, missing);
        snap.runners.push(runners);
        snap.runner_cards.extend(cards);
        snap.jobs.extend(jobs);
    }
    if snap.brokers.iter().any(|b| b.available) {
        snap.queue_count = total.map(|total| GridCount { shown, total });
    }
    if let Some((window, slice)) = history {
        add_history(&mut snap, &window, slice, redactor);
    }
    snap
}

fn live_jobs(broker: &str, status: &StatusView, redactor: &Redactor) -> Vec<DashboardJob> {
    let mut jobs = Vec::new();
    let needs_of = |needs: &Option<JobNeeds>| {
        let mut needs = needs.clone();
        if let Some(needs) = needs.as_mut() {
            mask_needs(needs, redactor);
        }
        needs.as_ref().map(needs_rows).unwrap_or_default()
    };
    for r in &status.running {
        let detail = detail_of(r.summary.clone(), r.steps.clone(), None);
        let mut j = job(broker, DashboardList::Running, detail);
        j.last_lines = r
            .last_lines
            .iter()
            .map(|l| redactor.redact_job_text(l))
            .collect();
        j.requested = r.requested.clone();
        j.needs = needs_of(&r.needs);
        jobs.push(j);
    }
    for q in &status.queue {
        let wait = crate::commands::view::wait_text(q);
        let detail = detail_of(q.summary.clone(), Vec::new(), wait);
        let mut j = job(broker, DashboardList::Queued, detail);
        j.position = Some(q.position);
        j.wait_code = q.wait_code.clone();
        j.priority = q.priority;
        j.requested = q.requested.clone();
        j.needs = needs_of(&q.needs);
        jobs.push(j);
    }
    let held = status.slots.iter().cloned();
    jobs.extend(held.map(|s| slot_job(broker, s)));
    let waiting = status.waiting_slots.iter().cloned();
    jobs.extend(waiting.map(|s| waiting_slot_job(broker, s)));
    jobs
}

fn runners_of(
    broker: &str,
    live: &Live,
    jobs: &[DashboardJob],
    missing: Option<SilentBroker>,
) -> (BrokerRunners, Vec<RunnerCardRows>) {
    let runners = match &live.runners {
        Ok(runners) => runners,
        Err(why) => {
            let why = Missing::failed(why.clone()).of(broker);
            return (unread_runners(&missing.unwrap_or(why)), Vec::new());
        }
    };
    let on_broker: Vec<JobSummary> = jobs
        .iter()
        .filter(|j| j.slot.is_none() && j.waiting_slot.is_none())
        .map(|j| j.detail.summary.clone())
        .chain(live.finished.iter().cloned())
        .collect();
    let cards = runners.iter().map(|r| RunnerCardRows {
        broker: broker.to_string(),
        runner: r.name.clone(),
        rows: runner_rows(r, &runner_jobs(&r.name, &on_broker)),
    });
    let shown = BrokerRunners {
        broker: broker.to_string(),
        pool: live.status.pool.clone(),
        runners: runners.clone(),
        stale: missing.is_some(),
        pending: missing.as_ref().is_some_and(|m| m.pending),
        note: missing.map(|m| m.note),
    };
    (shown, cards.collect())
}

fn add_history(
    snap: &mut DashboardSnapshot,
    window: &HistoryWindow,
    slice: HistorySlice,
    redactor: &Redactor,
) {
    let only = window.search.broker.as_deref();
    let asked = |name: &str| only.is_none_or(|only| only == name);
    let down = snap.brokers.iter().filter(|b| !b.available);
    let mut silent: Vec<SilentBroker> = down
        .filter(|b| asked(&b.name))
        .map(|b| Missing::failed("no connection".to_string()).of(&b.name))
        .collect();
    silent.extend(slice.silent);
    let partial = silent.iter().any(|s| asked(&s.broker));
    for mut run in slice.runs {
        if let Some(needs) = run.detail.needs.as_mut() {
            mask_needs(needs, redactor);
        }
        let mut row = job(&run.broker, DashboardList::History, run.detail);
        row.moved_from = run.moved_from;
        row.stale = slice.old.contains(&run.broker);
        snap.jobs.push(row);
    }
    snap.history_silent = silent;
    snap.history_page = slice.total.map(|total| HistoryPage {
        offset: window.offset,
        limit: effective_limit(window.limit, HISTORY_LIMIT, HISTORY_LIMIT_MAX),
        total,
        approximate: slice.approximate,
        partial,
    });
}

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

/// The order of every waiting order of the hub's brokers: a speed measurement goes first, then
/// priority (higher before lower),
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
    if !filtered {
        return shown_queue_order(snap);
    }
    let mut keys = whole_queue_keys(client, &available(&snap.brokers)).await;
    keys.sort();
    keys
}

/// The order of the waiting orders `snap` shows; the one order of the hub when no filter left
/// rows out.
pub(crate) fn shown_queue_order(snap: &DashboardSnapshot) -> Vec<QueueKey> {
    let queued = snap.jobs.iter().filter(|j| {
        j.list == DashboardList::Queued && j.waiting_slot.is_none() && j.slot.is_none()
    });
    let mut keys: Vec<QueueKey> = queued
        .map(|j| {
            key_of(
                j.priority,
                j.detail.summary.queued_at,
                j.broker.as_deref().unwrap_or(""),
                &j.detail.summary.job,
            )
        })
        .collect();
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
    let rank = match job.0 == lr_proto::MEASUREMENT_JOB {
        true => i64::MAX,
        false => priority.unwrap_or(0),
    };
    (
        std::cmp::Reverse(rank),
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
fn unread_runners(why: &SilentBroker) -> BrokerRunners {
    BrokerRunners {
        broker: why.broker.clone(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 0,
            used_cpu: 0,
            total_cpu: 0,
        },
        runners: Vec::new(),
        stale: true,
        note: Some(why.note.clone()),
        pending: why.pending,
    }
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
/// those of a broker that is unreachable or has not answered, marked stale (spec 9.3).
pub fn add_hub_orders(snap: &mut DashboardSnapshot, orders: Vec<HubOrder>, filter: &StatusFilter) {
    add_newer_orders(snap, orders, filter, &[]);
}

/// As [`add_hub_orders`], also with the orders that the answers of the brokers `behind` lack:
/// they count as current but are older than the orders of the hub.
pub(crate) fn add_newer_orders(
    snap: &mut DashboardSnapshot,
    orders: Vec<HubOrder>,
    filter: &StatusFilter,
    behind: &[String],
) {
    for o in orders.into_iter().filter(|o| matches(filter, &o.summary)) {
        if snap
            .jobs
            .iter()
            .any(|j| same_order(&j.detail.summary, &o.summary) && !gave_back(j))
        {
            continue;
        }
        let answered = |b: &str| {
            snap.brokers.iter().any(|s| s.name == b && s.available)
                && !snap.queue_silent.iter().any(|s| s.broker == b)
        };
        let live = match o.summary.state {
            JobState::Running => DashboardList::Running,
            _ => DashboardList::Queued,
        };
        let (list, stale) = match (&o.broker, o.outbox) {
            (_, true) => (DashboardList::Outbox, false),
            (Some(b), false) if !answered(b) => (live, true),
            (Some(b), false) if behind.contains(b) => (live, false),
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
            pending: unread.is_some_and(|i| snap.runners[i].pending),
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

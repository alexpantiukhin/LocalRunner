//! The history of the dashboard over all brokers together: one search and one paging of the
//! merged runs. The brokers are read through their ordinary history lists, so an older broker
//! keeps working.

use crate::commands::history_cmd::{is_moved, is_rejected};
use crate::dashboard_model::{try_read_history, HISTORY_LIMIT};
use crate::dashboard_reads::Got;
use crate::ipc_client::IpcClient;
use async_trait::async_trait;
use lr_abstractions::{HistorySearch, HistoryWindow};
use lr_core::{JobState, Timestamp};
use lr_proto::{
    effective_limit, DashboardList, DashboardSnapshot, HistoryFilter, JobDetail, SilentBroker,
    StatusFilter, WireSource, HISTORY_LIMIT_MAX,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

const HISTORY_SCAN_LIMIT: u64 = 10_000;

fn shown_runner(broker: &str, runner: &str) -> String {
    match runner.strip_prefix("local:") {
        Some(name) if !broker.is_empty() && broker != "local" => format!("{broker}:{name}"),
        _ => runner.to_string(),
    }
}

fn has(value: &str, wanted: &Option<String>) -> bool {
    wanted
        .as_ref()
        .is_none_or(|w| value.to_lowercase().contains(&w.to_lowercase()))
}

fn ended_as(run: &JobDetail, result: &str) -> bool {
    if is_moved(&run.summary) {
        return result == "moved";
    }
    let state = run.summary.state;
    match result {
        "passed" => state == JobState::Passed,
        "failed" => state == JobState::Failed,
        "timeout" => state == JobState::Timeout,
        "cancelled" => state == JobState::Cancelled && !is_rejected(&run.summary),
        "rejected" => is_rejected(&run.summary),
        "lost" => state == JobState::Lost,
        _ => false,
    }
}

/// Whether the finished run `run` of `broker` is one that `search` shows at `now`. The fields
/// match as the filters of the page do: the runner by the name the page shows, the text in any
/// case.
pub fn history_matches(
    search: &HistorySearch,
    broker: &str,
    run: &JobDetail,
    now: Timestamp,
) -> bool {
    let s = &run.summary;
    let project = s.project.as_deref().unwrap_or_default();
    let label = s.label.as_deref().unwrap_or_default();
    let runner = shown_runner(broker, s.runner.as_deref().unwrap_or_default());
    let source = run.source.map(|w| match w {
        WireSource::Session => "session",
        WireSource::Github => "github",
    });
    let text = || {
        [
            s.job.0.as_str(),
            project,
            label,
            &s.labels.join(", "),
            s.profile.as_deref().unwrap_or_default(),
            run.cwd.as_deref().unwrap_or_default(),
            &runner,
            broker,
            run.wait_reason.as_deref().unwrap_or_default(),
            run.note.as_deref().unwrap_or_default(),
        ]
        .join(" ")
    };
    has(project, &search.project)
        && has(label, &search.label)
        && has(&runner, &search.runner)
        && search.source.as_deref().is_none_or(|w| source == Some(w))
        && search
            .zone
            .as_deref()
            .is_none_or(|w| s.zone.map(|z| z.as_str()) == Some(w))
        && search.broker.as_deref().is_none_or(|w| broker == w)
        && search.result.as_deref().is_none_or(|w| ended_as(run, w))
        && search
            .period_s
            .is_none_or(|p| s.queued_at.0 >= now.0.saturating_sub(p.saturating_mul(1000)))
        && (search.text.is_none() || has(&text(), &search.text))
}

/// One order of the merged history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRun {
    /// The broker that holds the record.
    pub broker: String,
    /// The final record, or the last one that says `moved` when no broker that answered has the
    /// final one.
    pub detail: JobDetail,
    /// The brokers that gave the order back before this record, the earliest first, as far as
    /// the history was read.
    pub moved_from: Vec<String>,
}

/// One page of the merged history.
pub(crate) struct HistorySlice {
    /// The orders of the page, newest first.
    pub(crate) runs: Vec<HistoryRun>,
    /// How many orders the search matches in all. `None` when a broker does not report its
    /// total, which leaves the history without paging.
    pub(crate) total: Option<u64>,
    /// Whether `total` is an upper bound: it counts moved records whose final record may lie in
    /// the part of the history that was not read.
    pub(crate) approximate: bool,
    /// The brokers whose history could not be read.
    pub(crate) silent: Vec<SilentBroker>,
    /// The brokers of `silent` whose runs here are from an older answer.
    pub(crate) old: BTreeSet<String>,
}

type OrderKey<'a> = (&'a str, &'a str);

fn order_of(d: &JobDetail) -> OrderKey<'_> {
    (&d.summary.job.0, &d.summary.client_label)
}

/// How far the history of a broker is read.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Until {
    /// One page.
    Page,
    /// This many finished orders.
    Ended(u64),
    /// All the broker serves.
    All,
    /// The runs that finished at this time.
    Back(Timestamp),
}

/// How the history of a broker is read.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Depth {
    size: u64,
    from_start: bool,
    until: Until,
}

/// Reads the histories of brokers for one view.
#[async_trait]
pub(crate) trait HistoryReads: Sync {
    /// Continues each of `held` to `depth`.
    async fn read(&self, held: Vec<BrokerHistory>, depth: Depth) -> Vec<Got<BrokerHistory>>;
}

/// The reads of a command over its one connection, a broker at a time.
pub(crate) struct OneClient<'a> {
    pub(crate) client: &'a IpcClient,
    pub(crate) filter: &'a StatusFilter,
}

#[async_trait]
impl HistoryReads for OneClient<'_> {
    async fn read(&self, held: Vec<BrokerHistory>, depth: Depth) -> Vec<Got<BrokerHistory>> {
        let mut read = Vec::new();
        for mut history in held {
            let result = history.read_to(self.client, self.filter, depth).await;
            read.push(result.map(|()| history).into());
        }
        read
    }
}

/// The newest runs of one broker as far as they were read.
#[derive(Clone)]
pub(crate) struct BrokerHistory {
    name: String,
    cards: Vec<JobDetail>,
    pos: u64,
    total: Option<u64>,
    moved: Option<u64>,
    unpaged: bool,
    more: bool,
    failed: Option<String>,
}

impl BrokerHistory {
    fn new(name: &str) -> BrokerHistory {
        BrokerHistory {
            name: name.to_string(),
            cards: Vec::new(),
            pos: 0,
            total: None,
            moved: None,
            unpaged: false,
            more: true,
            failed: None,
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn read_so_far(&self) -> u64 {
        self.pos
    }

    /// Reads on to `depth`. A failure after some runs were read keeps them and is told with
    /// them; one before any is the error.
    pub(crate) async fn read_to(
        &mut self,
        client: &IpcClient,
        filter: &StatusFilter,
        depth: Depth,
    ) -> Result<(), String> {
        while self.more {
            if matches!(depth.until, Until::Back(at) if self.reaches(at)) {
                break;
            }
            self.read_next(client, filter, depth.size, depth.from_start)
                .await;
            let enough = match depth.until {
                Until::Page => true,
                Until::Ended(want) => self.ended() >= want,
                Until::All | Until::Back(_) => false,
            };
            if enough {
                break;
            }
        }
        match &self.failed {
            Some(why) if self.pos == 0 => Err(why.clone()),
            _ => Ok(()),
        }
    }

    async fn read_next(
        &mut self,
        client: &IpcClient,
        filter: &StatusFilter,
        size: u64,
        from_start: bool,
    ) {
        let asked = HistoryFilter {
            project: filter.project.clone(),
            source: filter.source,
            label: filter.label.clone(),
            limit: Some(size),
            offset: (self.pos > 0).then_some(self.pos),
            ..HistoryFilter::default()
        };
        let page = match try_read_history(client, &self.name, asked).await {
            Ok(page) => page,
            Err(why) => {
                self.more = false;
                self.failed = Some(why);
                return;
            }
        };
        let (cards, held) = (page.cards, page.total);
        self.moved = page.moved;
        let got = cards.len() as u64;
        self.pos += got;
        self.total = held;
        self.unpaged = held.is_none();
        self.more = held.is_some_and(|t| got > 0 && self.pos < t.min(HISTORY_SCAN_LIMIT));
        if held.is_none() && !from_start {
            return;
        }
        let mut seen: BTreeSet<(String, String)> = self
            .cards
            .iter()
            .map(|d| (d.summary.job.0.clone(), d.summary.client_label.clone()))
            .collect();
        self.cards.extend(cards.into_iter().filter(|d| {
            d.summary.state.is_final()
                && seen.insert((d.summary.job.0.clone(), d.summary.client_label.clone()))
        }));
    }

    fn ended(&self) -> u64 {
        self.cards.len() as u64 - self.moved_read()
    }

    fn moved_read(&self) -> u64 {
        self.cards.iter().filter(|d| is_moved(&d.summary)).count() as u64
    }

    fn unread(&self) -> bool {
        self.total.is_some_and(|t| self.pos < t)
    }

    fn reaches(&self, at: Timestamp) -> bool {
        let oldest = self.cards.iter().filter_map(|d| d.summary.finished_at);
        oldest.min().is_some_and(|t| t <= at)
    }
}

struct Held {
    asked: bool,
    first: usize,
    history: BrokerHistory,
    silent: Option<SilentBroker>,
    old: bool,
}

impl Held {
    fn new(name: &str, asked: bool) -> Held {
        Held {
            asked,
            first: 0,
            history: BrokerHistory::new(name),
            silent: None,
            old: false,
        }
    }

    fn take(&mut self, got: Got<BrokerHistory>, first: bool) {
        if let Some(missing) = got.missing {
            self.silent = Some(missing.of(&self.history.name));
            if let Some(value) = got.value.filter(|_| first) {
                self.history = BrokerHistory::clone(&value);
                self.old = true;
            }
            self.history.more = false;
        } else if let Some(value) = got.value {
            self.history = BrokerHistory::clone(&value);
            self.silent = self.history.failed.clone().map(|note| SilentBroker {
                broker: self.history.name.clone(),
                note,
                pending: false,
            });
        }
        if first {
            self.first = self.history.cards.len();
        }
    }
}

async fn read_held(
    reads: &dyn HistoryReads,
    held: &mut [Held],
    depth: Depth,
    first: bool,
    wanted: impl Fn(&Held) -> bool,
) -> bool {
    let mut held: Vec<&mut Held> = held.iter_mut().filter(|h| wanted(h)).collect();
    if held.is_empty() {
        return false;
    }
    let asked = held.iter().map(|h| h.history.clone()).collect();
    for (held, got) in held.iter_mut().zip(reads.read(asked, depth).await) {
        held.take(got, first);
    }
    true
}

struct Folded {
    runs: Vec<HistoryRun>,
    folded: u64,
}

/// Folds the runs of the brokers whose answer is `old` or not into one row per order; the way of
/// an order is told by the records of all.
fn fold(
    brokers: &[Held],
    old: bool,
    whole: bool,
    search: &HistorySearch,
    now: Timestamp,
) -> Folded {
    let mut ends: BTreeMap<OrderKey<'_>, (Option<Timestamp>, usize, usize)> = BTreeMap::new();
    let mut moves: BTreeMap<OrderKey<'_>, Vec<(Option<Timestamp>, usize, usize)>> = BTreeMap::new();
    for (b, history) in brokers.iter().enumerate() {
        for (i, d) in history.history.cards.iter().enumerate() {
            let at = (d.summary.finished_at, b, i);
            if is_moved(&d.summary) {
                moves.entry(order_of(d)).or_default().push(at);
            } else if history.old == old {
                let end = ends.entry(order_of(d)).or_insert(at);
                *end = at.max(*end);
            }
        }
    }
    moves.values_mut().for_each(|way| way.sort());
    let row_of = |b: usize, i: usize| {
        let d = &brokers[b].history.cards[i];
        if !is_moved(&d.summary) {
            return (b, i);
        }
        let key = order_of(d);
        let mut way = moves.get(&key).into_iter().flatten().rev();
        let last = way.find(|&&(_, b, _)| brokers[b].old == old);
        ends.get(&key).or(last).map_or((b, i), |&(_, b, i)| (b, i))
    };
    let mut taken = BTreeSet::new();
    let mut folded = 0;
    let mut runs = Vec::new();
    let shown = brokers.iter().enumerate();
    for (b, history) in shown.filter(|(_, h)| h.asked && h.old == old) {
        for i in 0..history.history.cards.len() {
            let row = row_of(b, i);
            folded += u64::from(row != (b, i));
            if (whole && i >= history.first) || !taken.insert(row) {
                continue;
            }
            let held = &brokers[row.0].history;
            let (broker, detail) = (&held.name, &held.cards[row.1]);
            if !history_matches(search, broker, detail, now) {
                continue;
            }
            let way = moves.get(&order_of(detail)).into_iter().flatten();
            runs.push(HistoryRun {
                broker: broker.clone(),
                detail: detail.clone(),
                moved_from: way
                    .map(|&(_, b, _)| brokers[b].history.name.clone())
                    .filter(|b| b != broker)
                    .collect(),
            });
        }
    }
    runs.sort_by_key(|r| Reverse(place_of(r)));
    Folded { runs, folded }
}

fn place_of(run: &HistoryRun) -> (Option<Timestamp>, String) {
    let s = &run.detail.summary;
    (s.finished_at, s.job.0.clone())
}

/// The runs of the older answers that lie between the runs of a page: `after` is the last run of
/// the page before it, `until` its own last run when more pages follow. An order that a broker
/// with a current answer tells of is left out.
fn older_between(
    brokers: &[Held],
    older: Vec<HistoryRun>,
    after: Option<&HistoryRun>,
    until: Option<&HistoryRun>,
) -> Vec<HistoryRun> {
    let current = brokers.iter().filter(|h| !h.old);
    let told: BTreeSet<OrderKey<'_>> = current
        .flat_map(|h| h.history.cards.iter().map(order_of))
        .collect();
    let mut older = older;
    older.retain(|run| {
        let place = place_of(run);
        after.is_none_or(|a| place < place_of(a))
            && until.is_none_or(|u| place > place_of(u))
            && !told.contains(&order_of(&run.detail))
    });
    older
}

/// The part of the history of `brokers` that `window` names, merged newest first, one row per
/// order: the records of the brokers that gave it back are folded into its final record, and
/// while no broker that answered has that one, the last of them stands for the order. Without a
/// search each broker is read up to the end of the page; with one, all it serves is read. A
/// window with no size and no offset keeps the first page of each broker whole. For an order of
/// the page that only says `moved` every broker is read down to the time it was given back.
/// Only the brokers with a current answer are counted and paged; the runs of an older answer are
/// added to the page they fall on, at most a page of them.
pub(crate) async fn history_slice(
    reads: &dyn HistoryReads,
    brokers: &[String],
    window: &HistoryWindow,
    now: Timestamp,
) -> HistorySlice {
    let search = &window.search;
    let plain = *search == HistorySearch::default();
    let whole = plain && window.limit.is_none() && window.offset == 0;
    let limit = effective_limit(window.limit, HISTORY_LIMIT, HISTORY_LIMIT_MAX);
    let want = window.offset.saturating_add(limit);
    let depth = Depth {
        size: if plain {
            want.min(HISTORY_LIMIT_MAX)
        } else {
            HISTORY_LIMIT_MAX
        },
        from_start: window.offset == 0,
        until: match (whole, plain) {
            (true, _) => Until::Page,
            (false, true) => Until::Ended(want),
            (false, false) => Until::All,
        },
    };
    let mut read: Vec<Held> = brokers
        .iter()
        .map(|b| Held::new(b, search.broker.as_ref().is_none_or(|w| w == b)))
        .collect();
    read_held(reads, &mut read, depth, true, |h| h.asked).await;
    let page = |runs: Vec<HistoryRun>| -> Vec<HistoryRun> {
        if whole {
            return runs;
        }
        runs.into_iter()
            .skip(usize::try_from(window.offset).unwrap_or(usize::MAX))
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect()
    };
    loop {
        let merged = fold(&read, false, whole, search, now);
        let matched = merged.runs.len() as u64;
        let before = window.offset.checked_sub(1);
        let before = before.map(|i| usize::try_from(i).unwrap_or(usize::MAX));
        let after = before.and_then(|i| merged.runs.get(i)).cloned();
        let mut runs = page(merged.runs);
        let given_back = runs
            .iter()
            .filter(|r| is_moved(&r.detail.summary))
            .filter_map(|r| r.detail.summary.finished_at)
            .min();
        if let Some(at) = given_back {
            let deeper = Depth {
                until: Until::Back(at),
                ..depth
            };
            let short = |h: &Held| h.history.more && !h.history.reaches(at);
            if read_held(reads, &mut read, deeper, false, short).await {
                continue;
            }
        }
        let counted = || read.iter().filter(|h| h.asked && !h.old);
        let asked = || counted().map(|h| &h.history);
        let held: u64 = asked().filter_map(|b| b.total).sum();
        let total = match (asked().any(|b| b.unpaged), plain) {
            (true, _) => None,
            (false, true) => Some(held.saturating_sub(merged.folded)),
            (false, false) => Some(matched),
        };
        let unread = || asked().filter(|b| b.unread());
        let moved: u64 = asked()
            .map(|b| b.moved.unwrap_or_else(|| b.moved_read()))
            .sum();
        let approximate = plain
            && unread().next().is_some()
            && (moved > merged.folded || unread().any(|b| b.moved.is_none()));
        if window.offset == 0 || after.is_some() {
            let more = !whole && total.is_none_or(|t| want < t) && runs.len() as u64 >= limit;
            let until = runs.last().filter(|_| more);
            let older = fold(&read, true, whole, search, now).runs;
            let older = older_between(&read, older, after.as_ref(), until);
            let most = if whole {
                older.len()
            } else {
                usize::try_from(limit).unwrap_or(usize::MAX)
            };
            runs.extend(older.into_iter().take(most));
            runs.sort_by_key(|r| Reverse(place_of(r)));
        }
        let old = read.iter().filter(|h| h.old);
        return HistorySlice {
            runs,
            total,
            approximate,
            old: old.map(|h| h.history.name.clone()).collect(),
            silent: read.into_iter().filter_map(|h| h.silent).collect(),
        };
    }
}

/// Drops the history rows of `snap` that the search of `window` does not match and keeps at most
/// `window.limit` of the others, so that the rows kept from an unreachable broker obey both. The
/// stale rows of a reachable broker take no place on the page.
pub fn retain_history(snap: &mut DashboardSnapshot, window: &HistoryWindow) {
    let now = snap.taken_at;
    let mut left = window.limit.unwrap_or(u64::MAX);
    let up: BTreeSet<String> = snap
        .brokers
        .iter()
        .filter(|b| b.available)
        .map(|b| b.name.clone())
        .collect();
    snap.jobs.retain(|j| {
        if j.list != DashboardList::History {
            return true;
        }
        let broker = j.broker.as_deref().unwrap_or_default();
        let extra = j.stale && up.contains(broker);
        let keep = (extra || left > 0) && history_matches(&window.search, broker, &j.detail, now);
        left -= u64::from(keep && !extra);
        keep
    });
}

//! The history of the dashboard over all brokers together: one search and one paging of the
//! merged runs. The brokers are read through their ordinary history lists, so an older broker
//! keeps working.

use crate::commands::history_cmd::{is_moved, is_rejected};
use crate::dashboard_model::{try_read_history, HISTORY_LIMIT};
use crate::ipc_client::IpcClient;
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
pub struct HistorySlice {
    /// The orders of the page, newest first.
    pub runs: Vec<HistoryRun>,
    /// How many orders the search matches in all. `None` when a broker does not report its
    /// total, which leaves the history without paging.
    pub total: Option<u64>,
    /// Whether `total` is an upper bound: it counts moved records whose final record may lie in
    /// the part of the history that was not read.
    pub approximate: bool,
    /// The brokers whose history could not be read.
    pub silent: Vec<SilentBroker>,
}

type OrderKey<'a> = (&'a str, &'a str);

fn order_of(d: &JobDetail) -> OrderKey<'_> {
    (&d.summary.job.0, &d.summary.client_label)
}

struct BrokerHistory {
    name: String,
    asked: bool,
    cards: Vec<JobDetail>,
    first: usize,
    pos: u64,
    total: Option<u64>,
    moved: Option<u64>,
    unpaged: bool,
    more: bool,
    failed: Option<String>,
}

impl BrokerHistory {
    fn new(name: &str, asked: bool) -> BrokerHistory {
        BrokerHistory {
            name: name.to_string(),
            asked,
            cards: Vec::new(),
            first: 0,
            pos: 0,
            total: None,
            moved: None,
            unpaged: false,
            more: true,
            failed: None,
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

struct Folded {
    runs: Vec<HistoryRun>,
    folded: u64,
}

fn fold(brokers: &[BrokerHistory], whole: bool, search: &HistorySearch, now: Timestamp) -> Folded {
    let mut ends: BTreeMap<OrderKey<'_>, (Option<Timestamp>, usize, usize)> = BTreeMap::new();
    let mut moves: BTreeMap<OrderKey<'_>, Vec<(Option<Timestamp>, usize, usize)>> = BTreeMap::new();
    for (b, history) in brokers.iter().enumerate() {
        for (i, d) in history.cards.iter().enumerate() {
            let at = (d.summary.finished_at, b, i);
            if is_moved(&d.summary) {
                moves.entry(order_of(d)).or_default().push(at);
            } else {
                let end = ends.entry(order_of(d)).or_insert(at);
                *end = at.max(*end);
            }
        }
    }
    moves.values_mut().for_each(|way| way.sort());
    let row_of = |b: usize, i: usize| {
        let d = &brokers[b].cards[i];
        if !is_moved(&d.summary) {
            return (b, i);
        }
        let key = order_of(d);
        let last = moves.get(&key).and_then(|way| way.last());
        ends.get(&key).or(last).map_or((b, i), |&(_, b, i)| (b, i))
    };
    let mut taken = BTreeSet::new();
    let mut folded = 0;
    let mut runs = Vec::new();
    for (b, history) in brokers.iter().enumerate().filter(|(_, h)| h.asked) {
        for i in 0..history.cards.len() {
            let row = row_of(b, i);
            folded += u64::from(row != (b, i));
            if (whole && i >= history.first) || !taken.insert(row) {
                continue;
            }
            let (broker, detail) = (&brokers[row.0].name, &brokers[row.0].cards[row.1]);
            if !history_matches(search, broker, detail, now) {
                continue;
            }
            let way = moves.get(&order_of(detail)).into_iter().flatten();
            runs.push(HistoryRun {
                broker: broker.clone(),
                detail: detail.clone(),
                moved_from: way
                    .map(|&(_, b, _)| brokers[b].name.clone())
                    .filter(|b| b != broker)
                    .collect(),
            });
        }
    }
    runs.sort_by_key(|r| {
        let s = &r.detail.summary;
        Reverse((s.finished_at, s.job.0.clone()))
    });
    Folded { runs, folded }
}

/// The part of the history of `brokers` that `window` names, merged newest first, one row per
/// order: the records of the brokers that gave it back are folded into its final record, and
/// while no broker that answered has that one, the last of them stands for the order. Without a
/// search each broker is read up to the end of the page; with one, all it serves is read. A
/// window with no size and no offset keeps the first page of each broker whole. For an order of
/// the page that only says `moved` every broker is read down to the time it was given back.
pub async fn history_slice(
    client: &IpcClient,
    brokers: &[String],
    filter: &StatusFilter,
    window: &HistoryWindow,
    now: Timestamp,
) -> HistorySlice {
    let search = &window.search;
    let plain = *search == HistorySearch::default();
    let whole = plain && window.limit.is_none() && window.offset == 0;
    let limit = effective_limit(window.limit, HISTORY_LIMIT, HISTORY_LIMIT_MAX);
    let want = window.offset.saturating_add(limit);
    let size = if plain {
        want.min(HISTORY_LIMIT_MAX)
    } else {
        HISTORY_LIMIT_MAX
    };
    let from_start = window.offset == 0;
    let mut read: Vec<BrokerHistory> = brokers
        .iter()
        .map(|b| BrokerHistory::new(b, search.broker.as_ref().is_none_or(|w| w == b)))
        .collect();
    for broker in read.iter_mut().filter(|b| b.asked) {
        loop {
            broker.read_next(client, filter, size, from_start).await;
            if !broker.more || whole || (plain && broker.ended() >= want) {
                break;
            }
        }
        broker.first = broker.cards.len();
    }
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
        let merged = fold(&read, whole, search, now);
        let matched = merged.runs.len() as u64;
        let runs = page(merged.runs);
        let given_back = runs
            .iter()
            .filter(|r| is_moved(&r.detail.summary))
            .filter_map(|r| r.detail.summary.finished_at)
            .min();
        let mut deeper = false;
        if let Some(at) = given_back {
            for broker in read.iter_mut().filter(|b| b.more && !b.reaches(at)) {
                deeper = true;
                while broker.more && !broker.reaches(at) {
                    broker.read_next(client, filter, size, from_start).await;
                }
            }
        }
        if deeper {
            continue;
        }
        let asked = || read.iter().filter(|b| b.asked);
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
        let silent = read
            .iter()
            .filter_map(|b| {
                Some(SilentBroker {
                    broker: b.name.clone(),
                    note: b.failed.clone()?,
                    pending: false,
                })
            })
            .collect();
        return HistorySlice {
            runs,
            total,
            approximate,
            silent,
        };
    }
}

/// Drops the history rows of `snap` that the search of `window` does not match and keeps at most
/// `window.limit` of the others, so that the rows kept from an unreachable broker obey both.
pub fn retain_history(snap: &mut DashboardSnapshot, window: &HistoryWindow) {
    let now = snap.taken_at;
    let mut left = window.limit.unwrap_or(u64::MAX);
    snap.jobs.retain(|j| {
        if j.list != DashboardList::History {
            return true;
        }
        let broker = j.broker.as_deref().unwrap_or_default();
        let keep = left > 0 && history_matches(&window.search, broker, &j.detail, now);
        left -= u64::from(keep);
        keep
    });
}

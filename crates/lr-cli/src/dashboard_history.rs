//! The history of the dashboard over all brokers together: one search and one paging of the
//! merged runs. A broker searches its own history; one that is too old for that is read through
//! its ordinary history list and searched here.

use crate::dashboard_model::{try_read_history, HISTORY_LIMIT};
use crate::dashboard_reads::{Got, Missing};
use crate::ipc_client::IpcClient;
use async_trait::async_trait;
use lr_abstractions::{HistorySearch, HistoryWindow};
use lr_core::{JobId, Timestamp};
use lr_proto::{
    effective_limit, is_moved, DashboardList, DashboardSnapshot, HistoryFilter, HistorySelect,
    JobDetail, SilentBroker, StatusFilter, HISTORY_LIMIT_MAX,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

fn select_of(search: &HistorySearch, broker: &str, now: Timestamp) -> HistorySelect {
    let queued_after = |p: u64| Timestamp(now.0.saturating_sub(p.saturating_mul(1000)));
    HistorySelect {
        broker: broker.to_string(),
        text: search.text.clone(),
        project: search.project.clone(),
        source: search.source.clone(),
        label: search.label.clone(),
        runner: search.runner.clone(),
        zone: search.zone.clone(),
        result: search.result.clone(),
        since: search.period_s.map(queued_after),
    }
}

fn is_of(search: &HistorySearch, run: &JobDetail) -> bool {
    let same = |wanted: &Option<String>, value: &Option<String>| {
        wanted.is_none() || value.as_deref() == wanted.as_deref()
    };
    same(&search.exact_project, &run.summary.project)
        && same(&search.exact_profile, &run.summary.profile)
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
    search.broker.as_deref().is_none_or(|w| broker == w)
        && is_of(search, run)
        && select_of(search, broker, now).matches(&run.into())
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
    /// the history was read and the brokers asked for the order told it.
    pub moved_from: Vec<String>,
}

/// One page of the merged history.
pub(crate) struct HistorySlice {
    /// The orders of the page, newest first.
    pub(crate) runs: Vec<HistoryRun>,
    /// How many orders the search matches in all. `None` when a broker does not report its
    /// total, which leaves the history without paging.
    pub(crate) total: Option<u64>,
    /// Whether `total` is an upper bound: it counts moved records whose final record was not looked
    /// for or may lie in the part of the history that was not read.
    pub(crate) approximate: bool,
    /// The brokers whose history could not be read.
    pub(crate) silent: Vec<SilentBroker>,
    /// The brokers of `silent` whose runs here are from an older answer.
    pub(crate) old: BTreeSet<String>,
}

type OrderKey<'a> = (&'a str, &'a str);

fn owned(key: OrderKey<'_>) -> (String, String) {
    (key.0.to_string(), key.1.to_string())
}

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

/// Which runs of a broker are read.
#[derive(Debug, Clone)]
pub(crate) enum Asked {
    /// All of them.
    Runs,
    /// Those a search selects at a time.
    Search(Box<HistorySearch>, Timestamp),
    /// The records of these orders.
    Orders(Vec<JobId>),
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

    /// Whether `broker` is known to answer late, so that it is asked only what a page needs.
    fn is_slow(&self, _broker: &str) -> bool {
        false
    }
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
    asked: Asked,
    narrowed: Option<bool>,
    cards: Vec<JobDetail>,
    left_out: Vec<JobDetail>,
    pos: u64,
    total: Option<u64>,
    moved: Option<u64>,
    unpaged: bool,
    more: bool,
    failed: Option<String>,
}

impl BrokerHistory {
    fn new(name: &str, asked: Asked) -> BrokerHistory {
        BrokerHistory {
            name: name.to_string(),
            asked,
            narrowed: None,
            cards: Vec::new(),
            left_out: Vec::new(),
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

    pub(crate) fn asks_for_orders(&self) -> bool {
        matches!(self.asked, Asked::Orders(_))
    }

    /// What is asked and how far it was read: two reads with one question have one answer.
    pub(crate) fn question(&self) -> String {
        let asked = match &self.asked {
            Asked::Runs => String::new(),
            Asked::Search(search, _) => format!("{search:?}"),
            Asked::Orders(ids) => format!("{ids:?}"),
        };
        format!("{} {asked}", self.pos)
    }

    fn is_too_old_to_select(&self) -> bool {
        self.narrowed == Some(false)
    }

    /// Reads on to `depth`; a broker too old to select what is asked is read to its end and its
    /// runs are selected here. A failure after some runs were read keeps them and is told with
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
                _ if self.is_too_old_to_select() => false,
                Until::Page => true,
                Until::Ended(want) => self.ended() >= want,
                Until::All | Until::Back(_) => false,
            };
            if enough {
                break;
            }
        }
        self.select_here();
        match &self.failed {
            Some(why) if self.pos == 0 => Err(why.clone()),
            _ => Ok(()),
        }
    }

    fn select_here(&mut self) {
        if !self.is_too_old_to_select() {
            return;
        }
        let wanted = |d: &JobDetail| match &self.asked {
            Asked::Runs => true,
            Asked::Search(search, now) => history_matches(search, &self.name, d, *now),
            Asked::Orders(ids) => ids.contains(&d.summary.job),
        };
        let cards = std::mem::take(&mut self.cards);
        let (cards, left_out): (Vec<_>, Vec<_>) = cards.into_iter().partition(wanted);
        self.cards = cards;
        if !self.asks_for_orders() {
            self.left_out.extend(left_out);
        }
        self.total = self.total.map(|_| self.cards.len() as u64);
        self.moved = Some(self.moved_read());
    }

    async fn read_next(
        &mut self,
        client: &IpcClient,
        filter: &StatusFilter,
        size: u64,
        from_start: bool,
    ) {
        let (project, profile) = match &self.asked {
            Asked::Search(s, _) => (s.exact_project.clone(), s.exact_profile.clone()),
            _ => (None, None),
        };
        let (search, jobs) = match &self.asked {
            _ if self.is_too_old_to_select() => (None, None),
            Asked::Runs => (None, None),
            Asked::Search(search, now) => (Some(select_of(search, &self.name, *now)), None),
            Asked::Orders(ids) => (None, Some(ids.clone())),
        };
        let selecting = search.is_some() || jobs.is_some();
        let going_on = self.pos > 0 && !matches!(self.asked, Asked::Runs);
        let size = if going_on { HISTORY_LIMIT_MAX } else { size };
        let asked = HistoryFilter {
            project: project.or_else(|| filter.project.clone()),
            profile,
            source: filter.source,
            label: filter.label.clone(),
            limit: Some(size),
            offset: (self.pos > 0).then_some(self.pos),
            search: search.map(Box::new),
            jobs,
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
        if selecting {
            if self.narrowed == Some(true) && !page.selected {
                self.more = false;
                self.failed = Some("the broker was replaced while it was read".to_string());
                return;
            }
            self.narrowed = Some(page.selected);
        }
        let (cards, held) = (page.cards, page.total);
        self.moved = page.moved;
        let got = cards.len() as u64;
        self.pos += got;
        self.total = held;
        self.unpaged = held.is_none();
        self.more = held.is_some_and(|t| got > 0 && self.pos < t);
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
    looked_up: Vec<JobDetail>,
    silent: Option<SilentBroker>,
    old: bool,
}

impl Held {
    fn new(name: &str, asked: bool, runs: Asked) -> Held {
        Held {
            asked,
            first: 0,
            history: BrokerHistory::new(name, runs),
            looked_up: Vec::new(),
            silent: None,
            old: false,
        }
    }

    fn records(&self) -> impl Iterator<Item = &JobDetail> {
        self.history.cards.iter().chain(&self.looked_up)
    }

    fn record(&self, i: usize) -> &JobDetail {
        let cards = &self.history.cards;
        cards
            .get(i)
            .unwrap_or_else(|| &self.looked_up[i - cards.len()])
    }

    fn learn(&mut self, records: Vec<JobDetail>) {
        let told: BTreeSet<_> = self.records().map(|d| owned(order_of(d))).collect();
        let new = records
            .into_iter()
            .filter(|d| !told.contains(&owned(order_of(d))));
        self.looked_up.extend(new);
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

/// Adds to `held` what the brokers tell of `orders`, each named with the broker whose record is
/// known: the others are asked for their records of it, with `asked_only` only those the view asks
/// and that are not slow. A broker that was read to its end is not asked again, and one that did
/// not answer is named unless `asked_only`. `false` when there was nobody to ask.
async fn look_up(
    reads: &dyn HistoryReads,
    held: &mut [Held],
    orders: &[(String, JobId)],
    asked_only: bool,
) -> bool {
    let mut asked = Vec::new();
    let mut found = false;
    for (b, h) in held.iter_mut().enumerate() {
        let elsewhere = orders.iter().filter(|(b, _)| *b != h.history.name);
        let ids: BTreeSet<&JobId> = elsewhere.map(|(_, job)| job).collect();
        let spared = asked_only && (!h.asked || reads.is_slow(&h.history.name));
        if ids.is_empty() || h.silent.is_some() || spared {
            continue;
        }
        found = true;
        if h.history.is_too_old_to_select() {
            let known = h.history.left_out.iter();
            let known = known.filter(|d| ids.contains(&d.summary.job));
            let known = known.cloned().collect();
            h.learn(known);
        } else {
            let ids = ids.into_iter().cloned().collect();
            asked.push((b, BrokerHistory::new(&h.history.name, Asked::Orders(ids))));
        }
    }
    let depth = Depth {
        size: HISTORY_LIMIT_MAX,
        from_start: true,
        until: Until::All,
    };
    let (places, asked): (Vec<usize>, Vec<BrokerHistory>) = asked.into_iter().unzip();
    if asked.is_empty() {
        return found;
    }
    for (b, got) in places.into_iter().zip(reads.read(asked, depth).await) {
        let h = &mut held[b];
        let name = h.history.name.clone();
        let mut silent = got.missing.map(|m| m.of(&name));
        if let Some(answer) = got.value {
            let failed = answer.failed.clone().map(Missing::failed);
            silent = silent.or(failed.map(|m| m.of(&name)));
            h.learn(answer.cards.clone());
        }
        if !asked_only {
            h.silent = silent;
        }
    }
    found
}

struct Folded {
    runs: Vec<HistoryRun>,
    folded: u64,
}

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
        for (i, d) in history.records().enumerate() {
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
        let d = brokers[b].record(i);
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
            let held = &brokers[row.0];
            let (broker, detail) = (&held.history.name, held.record(row.1));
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

fn older_between(
    brokers: &[Held],
    older: Vec<HistoryRun>,
    after: Option<&HistoryRun>,
    until: Option<&HistoryRun>,
) -> Vec<HistoryRun> {
    let current = brokers.iter().filter(|h| !h.old);
    let told: BTreeSet<OrderKey<'_>> = current.flat_map(|h| h.records().map(order_of)).collect();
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
/// while no broker that answered has that one, the last of them stands for the order. Each broker is
/// read up to the end of the page, with a search only the runs it selects; a broker too old to
/// search is then read to its end. A window with no size and no offset keeps the first page of each
/// broker whole. For an order of the page that only says `moved` every broker is read down to the
/// time it was given back; with a search every other broker is asked for the order instead, and the
/// brokers that gave back the orders of the page are asked for the same way, except slow ones.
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
        size: want.min(HISTORY_LIMIT_MAX),
        from_start: window.offset == 0,
        until: if whole {
            Until::Page
        } else {
            Until::Ended(want)
        },
    };
    let runs = match plain {
        true => Asked::Runs,
        false => Asked::Search(Box::new(search.clone()), now),
    };
    let mut read: Vec<Held> = brokers
        .iter()
        .map(|b| {
            let asked = search.broker.as_ref().is_none_or(|w| w == b);
            Held::new(b, asked, runs.clone())
        })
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
    let mut resolved: BTreeSet<(String, String)> = BTreeSet::new();
    let mut moves_told = plain;
    loop {
        let merged = fold(&read, false, whole, search, now);
        let place = |r: &HistoryRun| (r.broker.clone(), r.detail.summary.job.clone());
        let open = |r: &&HistoryRun| {
            is_moved(&r.detail.summary) && !resolved.contains(&owned(order_of(&r.detail)))
        };
        let end = usize::try_from(want).unwrap_or(usize::MAX);
        let any_open = merged.runs.iter().any(|r| open(&r));
        if !plain && merged.runs.iter().take(end).any(|r| open(&r)) {
            let most = HISTORY_LIMIT_MAX as usize;
            let asked: Vec<&HistoryRun> = merged.runs.iter().filter(open).take(most).collect();
            let orders: Vec<(String, JobId)> = asked.iter().map(|r| place(r)).collect();
            let keys: Vec<_> = asked.iter().map(|r| owned(order_of(&r.detail))).collect();
            resolved.extend(keys);
            look_up(reads, &mut read, &orders, false).await;
            continue;
        }
        let before = window.offset.checked_sub(1);
        let before = before.map(|i| usize::try_from(i).unwrap_or(usize::MAX));
        let after = before.and_then(|i| merged.runs.get(i)).cloned();
        let mut runs = page(merged.runs);
        let given_back = runs
            .iter()
            .filter(|r| is_moved(&r.detail.summary))
            .filter_map(|r| r.detail.summary.finished_at)
            .min();
        if let Some(at) = given_back.filter(|_| plain) {
            let deeper = Depth {
                until: Until::Back(at),
                ..depth
            };
            let short = |h: &Held| h.history.more && !h.history.reaches(at);
            if read_held(reads, &mut read, deeper, false, short).await {
                continue;
            }
        }
        if !moves_told {
            moves_told = true;
            let told = |r: &&HistoryRun| !resolved.contains(&owned(order_of(&r.detail)));
            let orders: Vec<(String, JobId)> = runs.iter().filter(told).map(place).collect();
            if look_up(reads, &mut read, &orders, true).await {
                continue;
            }
        }
        let counted = || read.iter().filter(|h| h.asked && !h.old);
        let asked = || counted().map(|h| &h.history);
        let held: u64 = asked().filter_map(|b| b.total).sum();
        let paged = !asked().any(|b| b.unpaged);
        let total = paged.then(|| held.saturating_sub(merged.folded));
        let unread = || asked().filter(|b| b.unread());
        let moved: u64 = asked()
            .map(|b| b.moved.unwrap_or_else(|| b.moved_read()))
            .sum();
        let approximate = if plain {
            unread().next().is_some()
                && (moved > merged.folded || unread().any(|b| b.moved.is_none()))
        } else {
            any_open || moved > asked().map(BrokerHistory::moved_read).sum::<u64>()
        };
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

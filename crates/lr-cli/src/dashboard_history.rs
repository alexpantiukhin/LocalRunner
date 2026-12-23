//! The history of the dashboard over all brokers together: one search and one paging of the
//! merged runs. The brokers are read through their ordinary history lists, so an older broker
//! keeps working.

use crate::commands::history_cmd::is_rejected;
use crate::dashboard_model::{read_history, HISTORY_LIMIT};
use crate::ipc_client::IpcClient;
use lr_abstractions::{HistorySearch, HistoryWindow};
use lr_core::{JobState, Timestamp};
use lr_proto::{
    effective_limit, DashboardList, DashboardSnapshot, HistoryFilter, JobDetail, StatusFilter,
    WireSource, HISTORY_LIMIT_MAX,
};
use std::cmp::Reverse;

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

/// One page of the merged history.
pub struct HistorySlice {
    /// The runs of the page, newest first, each with the name of its broker.
    pub runs: Vec<(String, JobDetail)>,
    /// How many runs the search matches in all; `None` when a broker does not report its total,
    /// which leaves the history without paging.
    pub total: Option<u64>,
    /// The newest runs of each broker asked, whatever the search and the page: what the runner
    /// cards list.
    pub recent: Vec<(String, JobDetail)>,
}

/// The part of the history of `brokers` that `window` names, merged newest first. Without a
/// search each broker is read up to the end of the page; with one, all it serves is read. A
/// window with no size and no offset keeps the first page of each broker whole.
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
    let mut merged: Vec<(String, JobDetail)> = Vec::new();
    let mut recent = Vec::new();
    let mut total = Some(0u64);
    for broker in brokers
        .iter()
        .filter(|b| search.broker.as_ref().is_none_or(|w| w == *b))
    {
        let mut pos = 0;
        let mut collected = 0u64;
        loop {
            let asked = HistoryFilter {
                project: filter.project.clone(),
                source: filter.source,
                label: filter.label.clone(),
                limit: Some(size),
                offset: (pos > 0).then_some(pos),
                ..HistoryFilter::default()
            };
            let (cards, held) = read_history(client, broker, asked).await;
            let short = (cards.len() as u64) < size;
            let cards: Vec<JobDetail> = cards
                .into_iter()
                .filter(|d| d.summary.state.is_final())
                .collect();
            if pos == 0 {
                recent.extend(cards.iter().map(|d| (broker.clone(), d.clone())));
            }
            if held.is_some() || window.offset == 0 {
                let matched = cards
                    .into_iter()
                    .filter(|d| history_matches(search, broker, d, now));
                let before = merged.len();
                merged.extend(matched.map(|d| (broker.clone(), d)));
                collected += (merged.len() - before) as u64;
            }
            pos += size;
            let done = match held {
                None => true,
                Some(t) => whole || pos >= t || (plain && (short || collected >= want)),
            };
            if done {
                total = match (total, held) {
                    (Some(sum), Some(t)) => Some(sum + if plain { t } else { collected }),
                    _ => None,
                };
                break;
            }
        }
    }
    merged.sort_by_key(|(_, d)| Reverse((d.summary.finished_at, d.summary.job.0.clone())));
    if !whole {
        merged = merged
            .into_iter()
            .skip(usize::try_from(window.offset).unwrap_or(usize::MAX))
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect();
    }
    HistorySlice {
        runs: merged,
        total,
        recent,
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

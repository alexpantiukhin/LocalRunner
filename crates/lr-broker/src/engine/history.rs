use super::read::{offset_of, page};
use super::Engine;
use crate::api::{
    detail_of, mask_detail, mask_summary, record_summary, rejection_text, source_kind, summary_of,
    wire_source, Access, Viewer,
};
use lr_abstractions::{Ending, JobFilter, JobKey, JobPage, JobRecord, JobRow};
use lr_core::{JobState, Zone};
use lr_proto::{HistoryFilter, HistorySelect, JobDetail, ReadReply, RunKind, SearchedRun};

fn start_of(f: &HistoryFilter) -> Option<String> {
    f.offset.map(|o| o.to_string()).or_else(|| f.cursor.clone())
}

fn unavailable() -> ReadReply {
    ReadReply::Failed {
        message: "history is unavailable".into(),
    }
}

struct Selection {
    runs: Vec<(JobRecord, Access)>,
    next: Option<String>,
    total: u64,
    moved: u64,
    selected: bool,
}

fn ending_of(result: &str) -> Option<Ending> {
    Some(match result {
        "passed" => Ending::In(JobState::Passed),
        "failed" => Ending::In(JobState::Failed),
        "timeout" => Ending::In(JobState::Timeout),
        "cancelled" => Ending::In(JobState::Cancelled),
        "lost" => Ending::In(JobState::Lost),
        "rejected" => Ending::Rejected,
        "moved" => Ending::Moved,
        _ => return None,
    })
}

/// Adds the exact values of `search` to `filter`; `None` when a word of it is not known, so that
/// it matches no run.
fn exact(mut filter: JobFilter, search: &HistorySelect) -> Option<JobFilter> {
    filter.final_only = true;
    filter.since = filter.since.max(search.since);
    if let Some(zone) = &search.zone {
        filter.zone = Some(zone.parse::<Zone>().ok()?.as_str().to_string());
    }
    if let Some(result) = &search.result {
        filter.ending = Some(ending_of(result)?);
    }
    if let Some(source) = &search.source {
        let kind = match source.as_str() {
            "session" => lr_abstractions::SourceKind::Session,
            "github" => lr_abstractions::SourceKind::Github,
            _ => return None,
        };
        if filter.source.is_some_and(|s| s != kind) {
            return None;
        }
        filter.source = Some(kind);
    }
    Some(filter)
}

fn has_substrings(search: &HistorySelect) -> bool {
    let HistorySelect {
        text,
        project,
        label,
        runner,
        ..
    } = search;
    [text, project, label, runner].iter().any(|f| f.is_some())
}

impl Engine {
    /// The runs the store selects for `f` of those `viewer` may see; `None` when no run can match.
    fn stored_filter(&self, viewer: &Viewer, f: &HistoryFilter) -> Option<JobFilter> {
        let client = match f.mine {
            true => Some(viewer.key.clone()),
            false => f.client.clone(),
        };
        let filter = JobFilter {
            client,
            project: f.project.clone(),
            source: f.source.map(source_kind),
            label: f.label.clone(),
            profile: f.profile.clone(),
            state: f.state,
            platform: f.platform.clone(),
            runner: f.runner.clone(),
            jobs: f.jobs.clone(),
            since: f.since,
            ran_since: f.ran_since,
            ran_until: f.ran_until,
            active_only: f.active_only,
            slots: f.kind.map(|k| k == RunKind::Slot),
            moved: f.moved,
            by_finish: true,
            ..JobFilter::default()
        };
        let filter = match &f.search {
            Some(search) => exact(filter, search)?,
            None => filter,
        };
        Some(self.readable(viewer, filter))
    }

    fn found(&self, viewer: &Viewer, search: &HistorySelect, row: &JobRow) -> bool {
        let access = self.access_to(viewer, &row.key.client);
        let Some(s) = mask_summary(summary_of(row), access) else {
            return false;
        };
        let shown = access.sees_fields();
        let refusal = shown.then(|| rejection_text(row)).flatten();
        search.matches(&SearchedRun {
            summary: &s,
            source: shown.then(|| wire_source(row.source)),
            cwd: s.cwd.as_deref(),
            note: s.note.as_deref(),
            wait_reason: refusal.as_deref(),
        })
    }

    async fn page_of(
        &self,
        viewer: &Viewer,
        f: &HistoryFilter,
    ) -> Result<(Vec<JobKey>, Option<String>, u64, u64), ReadReply> {
        let Some(filter) = self.stored_filter(viewer, f) else {
            return Ok((Vec::new(), None, 0, 0));
        };
        let (start, limit) = (start_of(f), f.effective_limit());
        if let Some(search) = f.search.as_ref().filter(|s| has_substrings(s)) {
            let rows = self.store.job_rows(&filter).await;
            let mut rows = rows.map_err(|_| unavailable())?;
            rows.retain(|row| self.found(viewer, search, row));
            let moved = rows.iter().filter(|row| row.is_moved()).count() as u64;
            let total = rows.len() as u64;
            let keys = rows.into_iter().map(|row| row.key).collect();
            let (keys, next) = page(keys, &start, limit);
            return Ok((keys, next, total, moved));
        }
        let offset = offset_of(&start);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let filter = JobFilter {
            offset,
            limit: Some(limit),
            ..filter
        };
        let found = self.store.job_page(&filter).await;
        let JobPage { rows, total, moved } = found.map_err(|_| unavailable())?;
        let end = offset.saturating_add(limit);
        let next = ((end as u64) < total).then(|| end.to_string());
        let keys = rows.into_iter().map(|row| row.key).collect();
        Ok((keys, next, total, moved))
    }

    async fn select_runs(
        &self,
        viewer: &Viewer,
        f: &HistoryFilter,
    ) -> Result<Selection, ReadReply> {
        let (keys, next, total, moved) = self.page_of(viewer, f).await?;
        let mut runs = Vec::new();
        for key in keys {
            let record = self.store.job(&key).await.map_err(|_| unavailable())?;
            let access = self.access_to(viewer, &key.client);
            runs.extend(record.map(|rec| (rec, access)));
        }
        Ok(Selection {
            runs,
            next,
            total,
            moved,
            selected: f.search.is_some() || f.jobs.is_some(),
        })
    }

    pub(super) async fn history(&self, viewer: &Viewer, f: HistoryFilter) -> ReadReply {
        match self.select_runs(viewer, &f).await {
            Ok(found) => {
                let runs = found.runs.iter();
                ReadReply::History {
                    jobs: runs
                        .filter_map(|(rec, a)| mask_summary(record_summary(rec), *a))
                        .collect(),
                    next: found.next,
                    total: Some(found.total),
                    moved: Some(found.moved),
                    selected: found.selected,
                }
            }
            Err(reply) => reply,
        }
    }

    pub(super) async fn history_details(&self, viewer: &Viewer, f: HistoryFilter) -> ReadReply {
        match self.select_runs(viewer, &f).await {
            Ok(found) => {
                let runs = found.runs.iter();
                let jobs: Vec<JobDetail> = runs
                    .filter_map(|(rec, a)| {
                        let wait = self.waits.get(&rec.job.key).cloned();
                        mask_detail(detail_of(rec, wait), *a)
                    })
                    .collect();
                ReadReply::Details {
                    jobs,
                    next: found.next,
                    total: Some(found.total),
                    moved: Some(found.moved),
                    selected: found.selected,
                }
            }
            Err(reply) => reply,
        }
    }
}

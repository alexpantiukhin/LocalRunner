use super::read::{page, passes};
use super::Engine;
use crate::api::{
    detail_of, mask_detail, mask_summary, record_summary, rejection_text, summary_of, wire_source,
    Access, Viewer,
};
use lr_abstractions::{JobFilter, JobKey, JobRecord, JobRow};
use lr_proto::{
    HistoryFilter, JobDetail, JobSummary, ReadReply, ReasonCode, RunKind, SearchedRun, WireSource,
};

fn start_of(f: &HistoryFilter) -> Option<String> {
    f.offset.map(|o| o.to_string()).or_else(|| f.cursor.clone())
}

fn gave_back(s: &JobSummary) -> bool {
    s.state.is_final() && s.reason == Some(ReasonCode::Moved)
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

impl Engine {
    fn sees_run(&self, viewer: &Viewer, f: &HistoryFilter, row: &JobRow) -> Option<(Access, bool)> {
        if f.kind.is_some_and(|k| RunKind::of(&row.key.job) != k) {
            return None;
        }
        let access = self.access_to(viewer, &row.key.client);
        let s = mask_summary(summary_of(row), access)?;
        let shown = access.sees_fields();
        let source = shown.then(|| wire_source(row.source));
        let moved = gave_back(&s);
        let searched = || {
            f.search.as_ref().is_none_or(|search| {
                let refusal = shown.then(|| rejection_text(row)).flatten();
                search.matches(&SearchedRun {
                    summary: &s,
                    source,
                    cwd: s.cwd.as_deref(),
                    note: s.note.as_deref(),
                    wait_reason: refusal.as_deref(),
                })
            })
        };
        let wanted = f.moved.is_none_or(|w| w == moved)
            && (f.profile.is_none() || s.profile == f.profile)
            && passes(&f.project, &f.source, &f.label, &s, source)
            && searched();
        wanted.then_some((access, moved))
    }

    async fn select_runs(
        &self,
        viewer: &Viewer,
        f: &HistoryFilter,
    ) -> Result<Selection, ReadReply> {
        let client = match f.mine {
            true => Some(viewer.key.clone()),
            false => f.client.clone(),
        };
        let filter = JobFilter {
            client,
            project: f.project.clone(),
            source: f.source.map(|s| match s {
                WireSource::Session => lr_abstractions::SourceKind::Session,
                WireSource::Github => lr_abstractions::SourceKind::Github,
            }),
            label: f.label.clone(),
            profile: f.profile.clone(),
            state: f.state,
            platform: f.platform.clone(),
            runner: f.runner.clone(),
            jobs: f.jobs.clone(),
            since: f.since.max(f.search.as_ref().and_then(|s| s.since)),
            ran_since: f.ran_since,
            ran_until: f.ran_until,
            active_only: f.active_only,
            limit: None,
            by_finish: true,
            ..JobFilter::default()
        };
        let rows = self.store.job_rows(&filter).await;
        let rows = rows.map_err(|_| unavailable())?;
        let mut moved = 0;
        let found: Vec<(JobKey, Access)> = rows
            .into_iter()
            .filter_map(|row| {
                let (access, gave_back) = self.sees_run(viewer, f, &row)?;
                moved += u64::from(gave_back);
                Some((row.key, access))
            })
            .collect();
        let total = found.len() as u64;
        let (found, next) = page(found, &start_of(f), f.effective_limit());
        let mut runs = Vec::new();
        for (key, access) in found {
            let record = self.store.job(&key).await.map_err(|_| unavailable())?;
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

use super::read::SCAN_LIMIT;
use super::Engine;
use crate::api::Viewer;
use crate::load::{compute_load, count_rejected, read_is_cut, window_start};
use lr_abstractions::JobFilter;
use lr_core::{ClientView, JobState, Requirements};
use lr_proto::{LoadFilter, PoolCapacity, ReadReply};
use std::collections::BTreeMap;

impl Engine {
    pub(super) async fn load(
        &self,
        viewer: &Viewer,
        asker: &ClientView,
        f: LoadFilter,
    ) -> ReadReply {
        let now = self.now();
        let since = window_start(&f, now);
        let client = if viewer.owner {
            f.client.clone()
        } else {
            Some(viewer.key.clone())
        };
        let query = JobFilter {
            client: client.clone(),
            runner: f.runner.clone(),
            ran_since: Some(since),
            limit: Some(SCAN_LIMIT),
            ..JobFilter::default()
        };
        let refused = JobFilter {
            client,
            state: Some(JobState::Cancelled),
            since: Some(since),
            limit: Some(SCAN_LIMIT),
            ..JobFilter::default()
        };
        let mut rejected = None;
        let mut refusals_cut = false;
        if f.runner.is_none() {
            match self.store.jobs(&refused).await {
                Ok(rows) => {
                    refusals_cut = read_is_cut(rows.len(), SCAN_LIMIT);
                    rejected = Some(count_rejected(&rows, since));
                }
                Err(e) => {
                    return ReadReply::Failed {
                        message: e.to_string(),
                    }
                }
            }
        }
        match self.store.jobs(&query).await {
            Ok(jobs) => {
                let capacity: BTreeMap<String, (u64, u32)> = self
                    .runners
                    .iter()
                    .map(|(name, slot)| (name.clone(), (slot.caps.mem_mb, slot.caps.cpu)))
                    .collect();
                let truncated = read_is_cut(jobs.len(), SCAN_LIMIT) || refusals_cut;
                let mut fitting = |req: &Requirements| -> Vec<String> {
                    self.fit_list(asker, req)
                        .into_iter()
                        .filter(|fit| fit.fits)
                        .map(|fit| fit.runner)
                        .collect()
                };
                let mut view = compute_load(&jobs, &f, now, &capacity, truncated, &mut fitting);
                view.rejected = rejected;
                view.pool = f.runner.is_none().then(|| {
                    let pool = self.policy.policy().pool();
                    PoolCapacity {
                        mem_mb: pool.mem_mb,
                        cpu: pool.cpu,
                    }
                });
                ReadReply::Load(Box::new(view))
            }
            Err(e) => ReadReply::Failed {
                message: e.to_string(),
            },
        }
    }
}

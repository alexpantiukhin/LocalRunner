use super::read::SCAN_LIMIT;
use super::{Client, Engine};
use crate::api::Viewer;
use crate::load::{compute_load, count_rejected, read_is_cut, window_start};
use lr_abstractions::{JobFilter, Level, StoreError};
use lr_core::{ClientView, JobState, Requirements, Timestamp};
use lr_proto::{BrokerLoad, LoadFilter, LoadView, Others, PoolCapacity, ReadReply};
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
        let refused = JobFilter {
            client: client.clone(),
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
        match self.load_view(&f, client, now, asker).await {
            Ok(mut view) => {
                view.own_only = Some(!viewer.owner);
                if !viewer.owner && self.others_readable(false) {
                    match self.others_load(&f, &viewer.key, now).await {
                        Ok((others, cut)) => {
                            view.others = Some(others);
                            view.truncated |= cut;
                        }
                        Err(e) => {
                            return ReadReply::Failed {
                                message: e.to_string(),
                            }
                        }
                    }
                }
                view.truncated |= refusals_cut;
                view.rejected = rejected;
                ReadReply::Load(Box::new(view))
            }
            Err(e) => ReadReply::Failed {
                message: e.to_string(),
            },
        }
    }

    async fn others_load(
        &self,
        filter: &LoadFilter,
        own: &str,
        now: Timestamp,
    ) -> Result<(Others, bool), StoreError> {
        let query = JobFilter {
            runner: filter.runner.clone(),
            ran_since: Some(window_start(filter, now)),
            limit: Some(SCAN_LIMIT),
            ..JobFilter::default()
        };
        let mut jobs = self.store.jobs(&query).await?;
        let cut = read_is_cut(jobs.len(), SCAN_LIMIT);
        jobs.retain(|rec| rec.job.key.client != own);
        let all = compute_load(&jobs, filter, now, &BTreeMap::new(), cut, &mut |_| {
            Vec::new()
        })
        .all;
        Ok((
            Others {
                runs: all.runs,
                busy_ms: all.busy_ms,
            },
            cut,
        ))
    }

    async fn load_view(
        &self,
        filter: &LoadFilter,
        client: Option<String>,
        now: Timestamp,
        asker: &ClientView,
    ) -> Result<LoadView, StoreError> {
        let query = JobFilter {
            client,
            runner: filter.runner.clone(),
            ran_since: Some(window_start(filter, now)),
            limit: Some(SCAN_LIMIT),
            ..JobFilter::default()
        };
        let jobs = self.store.jobs(&query).await?;
        let capacity: BTreeMap<String, (u64, u32)> = self
            .runners
            .iter()
            .map(|(name, slot)| (name.clone(), (slot.caps.mem_mb, slot.caps.cpu)))
            .collect();
        let truncated = read_is_cut(jobs.len(), SCAN_LIMIT);
        let mut fitting = |req: &Requirements| -> Vec<String> {
            self.fit_list(asker, req)
                .into_iter()
                .filter(|fit| fit.fits)
                .map(|fit| fit.runner)
                .collect()
        };
        let mut view = compute_load(&jobs, filter, now, &capacity, truncated, &mut fitting);
        view.pool = filter.runner.is_none().then(|| {
            let pool = self.policy.policy().pool();
            PoolCapacity {
                mem_mb: pool.mem_mb,
                cpu: pool.cpu,
            }
        });
        Ok(view)
    }

    pub(super) async fn broker_load(&self, client: &Client, window_s: u64) -> Option<BrokerLoad> {
        let now = self.now();
        let filter = LoadFilter {
            since: Some(Timestamp(
                now.0.saturating_sub(window_s.saturating_mul(1000)),
            )),
            ..LoadFilter::default()
        };
        let asker = super::fits::client_view(client);
        let read = async {
            let view = self.load_view(&filter, None, now, &asker).await?;
            let oldest = self.store.oldest_run_start().await?;
            Ok::<_, StoreError>((view.broker_figures(), oldest))
        };
        let (figures, oldest) = match read.await {
            Ok(read) => read,
            Err(e) => {
                self.diag(
                    Level::Warn,
                    "storage failed: the load was not reported",
                    &[("error", &e.to_string())],
                );
                return None;
            }
        };
        let slots = self
            .reserves
            .values()
            .filter(|row| self.is_slot_row(&row.name))
            .count();
        Some(BrokerLoad {
            running: u32::try_from(self.active.len() + slots).unwrap_or(u32::MAX),
            own_running: self
                .active
                .iter()
                .filter(|job| job.key.client == client.key)
                .map(|job| job.key.job.clone())
                .collect(),
            busy_ms: figures.busy_ms,
            runs: figures.runs,
            fill_bp: figures.mem_fill_bp.max(figures.cpu_fill_bp).unwrap_or(0),
            covered_s: oldest.map_or(0, |start| (now.millis_since(start) / 1000).min(window_s)),
        })
    }
}

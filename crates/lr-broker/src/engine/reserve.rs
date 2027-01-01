//! Reservations of the pool for load that runs outside the broker, such as a job of the GitHub
//! Actions runner installed on the same machine: each one holds memory, cores and tags like a
//! running job, so the budget of the pool and the exclusive tags hold for it too.

use super::slot::slot_id;
use super::Engine;
use lr_abstractions::{Level, ReserveRow};
use lr_core::{ClientView, Declared, Endpoint, JobId, Order, QueueEntry, Requirements, RunningJob};
use lr_proto::ReserveView;

/// The name a reservation shows as the holder of its tags and in the queue explanations.
pub(crate) fn holder_id(name: &str) -> JobId {
    JobId(format!("reserve:{name}"))
}

pub(crate) fn requirements_of(row: &ReserveRow, timeout_s: u64) -> Requirements {
    Requirements {
        platform: None,
        timeout_s,
        mem_mb: row.mem_mb,
        cpu: row.cpu,
        disk_mb: 0,
        programs: Vec::new(),
        tags: row.tags.iter().cloned().collect(),
        exclusive: row.exclusive.iter().cloned().collect(),
        services: Vec::new(),
        secrets: Default::default(),
        env: Default::default(),
        cache: Vec::new(),
        zones: None,
        commands: Default::default(),
        variant_gate: Default::default(),
        variant_programs: Vec::new(),
        exclusive_dir: None,
        hub_values: Vec::new(),
        scaling: None,
    }
}

pub(crate) fn view_of(row: &ReserveRow) -> ReserveView {
    ReserveView {
        name: row.name.clone(),
        mem_mb: row.mem_mb,
        cpu: row.cpu,
        tags: row.tags.clone(),
        exclusive: row.exclusive.clone(),
        taken_at: row.taken_at,
        expires_at: row.expires_at,
    }
}

impl Engine {
    /// The reservations as running jobs on no runner: the planner counts their memory and cores
    /// against the pool and refuses the tags they hold until they end, which is the moment the
    /// reservation lapses. A held slot runs on its virtual runner, so that runner is busy, and
    /// holds the whole pool as the policy sets it now, also after a reload resized the pool.
    pub(crate) fn reserve_jobs(&self) -> Vec<RunningJob> {
        let now = self.now();
        self.reserves
            .values()
            .map(|row| {
                let left = row.expires_at.millis_since(now) / 1000;
                let slot = self.is_slot_row(&row.name);
                let mut requirements = requirements_of(row, left.max(1));
                if slot {
                    let pool = self.policy.policy().pool();
                    requirements.mem_mb = pool.mem_mb;
                    requirements.cpu = pool.cpu;
                }
                let entry = QueueEntry {
                    order: Order {
                        job: if slot {
                            slot_id(&row.name)
                        } else {
                            holder_id(&row.name)
                        },
                        requirements,
                        enqueued_at: row.taken_at,
                        declared: Declared::default(),
                        wanted_priority: None,
                        avoid: Default::default(),
                        runner_stages: Vec::new(),
                    },
                    client: ClientView {
                        key: "reserve".into(),
                        label: "reserve".into(),
                        machine_id: String::new(),
                        endpoint: Endpoint::Ipc {
                            os_user: String::new(),
                        },
                    },
                    accepted_at: row.taken_at,
                };
                RunningJob {
                    entry,
                    runner: if slot {
                        row.name.clone()
                    } else {
                        String::new()
                    },
                    zone: None,
                    started_at: now,
                }
            })
            .collect()
    }

    pub(crate) fn reserve_views(&self) -> Vec<ReserveView> {
        self.reserves.values().map(view_of).collect()
    }

    pub(crate) async fn load_reserves(&mut self) {
        match self.store.reserves().await {
            Ok(rows) => {
                let now = self.now();
                for row in rows {
                    if row.expires_at > now {
                        self.reserves.insert(row.name.clone(), row);
                    } else {
                        let _ = self.store.drop_reserve(&row.name).await;
                    }
                }
            }
            Err(e) => self.diag(
                Level::Error,
                "storage failed: could not load the reservations at start",
                &[("error", &e.to_string())],
            ),
        }
    }

    /// Stores the reservation `row` and holds the pool for it, replacing one of the same name.
    pub(crate) async fn reserve_put(&mut self, row: ReserveRow) -> Result<(), String> {
        self.store
            .put_reserve(row.clone())
            .await
            .map_err(|e| format!("storage failed: {e}"))?;
        self.diag(
            Level::Info,
            "pool reserved for load outside the broker",
            &[
                ("holder", &row.name),
                ("mem_mb", &row.mem_mb.to_string()),
                ("cpu", &row.cpu.to_string()),
            ],
        );
        self.reserves.insert(row.name.clone(), row);
        Ok(())
    }

    /// Drops the reservations whose time is out: a holder that never released one (a crashed
    /// runner) must not keep the pool for good.
    pub(crate) async fn expire_reserves(&mut self) {
        let now = self.now();
        let lapsed: Vec<String> = self
            .reserves
            .values()
            .filter(|r| r.expires_at <= now)
            .map(|r| r.name.clone())
            .collect();
        if lapsed.is_empty() {
            return;
        }
        for name in &lapsed {
            let slot = self.is_slot_row(name);
            if slot {
                self.record_slot_end(name, true).await;
            }
            self.reserves.remove(name);
            if let Err(e) = self.store.drop_reserve(name).await {
                self.diag(
                    Level::Error,
                    "storage failed: lapsed reservation stays in broker.db",
                    &[("holder", name), ("error", &e.to_string())],
                );
            }
            if slot {
                self.unmanaged_changed(name);
            }
            self.diag(
                Level::Warn,
                "a reservation lapsed without being released",
                &[("holder", name)],
            );
        }
        self.plan().await;
    }
}

use super::conn::ConnId;
use super::local::LOCAL_RUNNER_PREFIX;
use super::recovery::unknown_address;
use super::{Engine, Job, Role};
use lr_abstractions::{Level, RunnerRow, RunnerState, StoreError};
use lr_core::{Capabilities, Endpoint, MachineRef, RunnerView, Timestamp, Zone};
use lr_proto::{
    DrainReason, ProtocolError, ProtocolErrorCode, QueueEvent, ReasonCode, RunnerEnvironment,
    RunnerLiveness, ServiceReport, WireCapabilities, WireLoad, WireServiceStatus,
    HEARTBEAT_INTERVAL_S, MISSED_HEARTBEATS_OFFLINE, STALE_AFTER_MISSED,
};
use std::collections::BTreeSet;

pub(crate) struct RunnerSlot {
    pub(crate) owner: String,
    pub(crate) persisted: bool,
    pub(crate) wire: WireCapabilities,
    pub(crate) caps: Capabilities,
    pub(crate) endpoint: Endpoint,
    pub(crate) conn: Option<ConnId>,
    pub(crate) last_seen: Timestamp,
    pub(crate) last_heard: Timestamp,
    pub(crate) connected_once: bool,
    pub(crate) heartbeat_proven: bool,
    pub(crate) draining: bool,
    pub(crate) drain_reason: Option<DrainReason>,
    pub(crate) hold_until: Option<Timestamp>,
    pub(crate) services: Vec<ServiceReport>,
    pub(crate) stopping: BTreeSet<String>,
    pub(crate) restored: bool,
    pub(crate) load: Option<WireLoad>,
    /// Why its last `hello` was refused, though its key is valid.
    pub(crate) refused: Option<String>,
    /// Whether it connected from another machine; `None` when that was not judged: it has not
    /// connected to this process yet, or the broker has no gate.
    pub(crate) elsewhere: Option<bool>,
}

impl RunnerSlot {
    pub(crate) fn offline(row: &RunnerRow, wire: WireCapabilities) -> RunnerSlot {
        let mut caps = wire.clone().into_capabilities(Zone::Remote);
        caps.secrets = None;
        RunnerSlot {
            owner: row.machine_name.clone(),
            persisted: true,
            caps,
            wire,
            endpoint: unknown_address(),
            conn: None,
            last_seen: row.last_seen.unwrap_or(Timestamp(0)),
            last_heard: row.last_seen.unwrap_or(Timestamp(0)),
            connected_once: false,
            heartbeat_proven: false,
            draining: false,
            drain_reason: None,
            hold_until: None,
            services: Vec::new(),
            stopping: BTreeSet::new(),
            restored: true,
            load: None,
            refused: None,
            elsewhere: None,
        }
    }

    pub(crate) fn takes_work(&self) -> bool {
        self.conn.is_some() && !self.draining
    }

    pub(crate) fn liveness(&self, now: Timestamp) -> RunnerLiveness {
        if self.conn.is_none() {
            return RunnerLiveness::Offline;
        }
        let silent_ms = now.millis_since(self.last_heard);
        let interval_ms = HEARTBEAT_INTERVAL_S * 1000;
        let stale_ms = interval_ms * u64::from(STALE_AFTER_MISSED) + interval_ms / 2;
        let offline_ms = interval_ms * u64::from(MISSED_HEARTBEATS_OFFLINE);
        if silent_ms < stale_ms {
            RunnerLiveness::Online
        } else if silent_ms < offline_ms {
            RunnerLiveness::Stale
        } else {
            RunnerLiveness::Offline
        }
    }

    pub(crate) fn serves(&self, now: Timestamp) -> bool {
        self.takes_work() && self.liveness(now) == RunnerLiveness::Online
    }

    pub(crate) fn drains_for_upgrade(&self) -> bool {
        self.draining
            && matches!(
                self.drain_reason,
                Some(DrainReason::Upgrade | DrainReason::Lock)
            )
    }

    pub(crate) fn holds_orders(&self, now: Timestamp) -> bool {
        self.drains_for_upgrade()
            && (self.conn.is_some() || self.hold_until.is_some_and(|until| now < until))
    }
}

fn environment_text(environment: RunnerEnvironment) -> &'static str {
    match environment {
        RunnerEnvironment::Host => "host",
        RunnerEnvironment::Container => "container",
        RunnerEnvironment::Unknown => "unknown",
    }
}

pub(crate) fn environment_of(text: &str) -> RunnerEnvironment {
    match text {
        "host" => RunnerEnvironment::Host,
        "container" => RunnerEnvironment::Container,
        _ => RunnerEnvironment::Unknown,
    }
}

pub(crate) fn row_of(name: &str, owner: &str, wire: &WireCapabilities, at: Timestamp) -> RunnerRow {
    RunnerRow {
        name: name.to_string(),
        machine_name: owner.to_string(),
        programs: wire.programs.clone(),
        program_versions: wire.program_versions.clone(),
        platforms: wire.platforms.clone(),
        tags: wire.tags.clone(),
        max_timeout_s: wire.max_job_timeout_s,
        cache_max_mb: wire.cache_max_mb.unwrap_or(0),
        cache_used_mb: wire.cache_used_mb.unwrap_or(0),
        free_disk_mb: wire.disk_mb,
        services: wire
            .services
            .iter()
            .map(|(n, s)| (n.clone(), *s == WireServiceStatus::Available))
            .collect(),
        accept_min_mem_mb: wire.accept_min_mem_mb,
        accept_min_free_disk_mb: wire.accept_min_free_disk_mb,
        enforcement: wire.enforcement.clone(),
        version: wire.version.clone(),
        environment: wire.environment.map(|e| environment_text(e).to_string()),
        os: wire.os.clone(),
        last_seen: Some(at),
        state: RunnerState::Online,
    }
}

fn name_taken(name: &str) -> ProtocolError {
    ProtocolError {
        code: ProtocolErrorCode::NameTaken,
        message: format!("runner name {name} belongs to another machine"),
        supported: None,
    }
}

impl Engine {
    pub(crate) async fn register_runner(
        &mut self,
        conn: ConnId,
        name: &str,
        mut wire: WireCapabilities,
        owner: String,
        persisted: bool,
        machine: Option<String>,
    ) -> Result<(), ProtocolError> {
        let bare = name.strip_prefix(LOCAL_RUNNER_PREFIX).unwrap_or(name);
        if self.unmanaged.contains_key(bare) {
            return Err(ProtocolError {
                code: ProtocolErrorCode::NameTaken,
                message: format!(
                    "runner name {bare} belongs to an unmanaged runner of the broker; remove it first: localrunner unmanaged remove {bare}"
                ),
                supported: None,
            });
        }
        if self.runners.get(name).is_some_and(|s| s.owner != owner) {
            return Err(name_taken(name));
        }
        let first_contact = self.runners.get(name).is_some_and(|s| s.restored);
        if let Some(old) = self.runners.get(name).and_then(|s| s.conn) {
            if old != conn {
                if let Some(c) = self.conns.get_mut(&old) {
                    c.role = Role::Pending;
                }
                self.close(old);
                self.runner_gone(name, "replaced by a new registration")
                    .await;
            }
        }
        self.diag(
            Level::Info,
            "runner joined the pool",
            &[
                ("runner", name),
                ("first_contact", if first_contact { "yes" } else { "no" }),
            ],
        );
        let now = self.now();
        let last_heard = match self.runners.get(name) {
            Some(prev) if prev.connected_once && !prev.heartbeat_proven => prev.last_heard,
            _ => now,
        };
        wire.machine = machine.map(MachineRef);
        if persisted {
            if let Err(StoreError::Duplicate(_)) = self
                .store
                .upsert_runner(row_of(name, &owner, &wire, now))
                .await
            {
                return Err(name_taken(name));
            }
        }
        let endpoint = self
            .conns
            .get(&conn)
            .map(|c| c.peer.endpoint.clone())
            .unwrap_or(Endpoint::Ipc {
                os_user: String::new(),
            });
        let elsewhere = match (&endpoint, &self.gate) {
            (Endpoint::Addr(from), Some(gate)) if persisted => Some(!gate.here(*from)),
            _ if persisted => None,
            _ => Some(false),
        };
        self.runners.insert(
            name.to_string(),
            RunnerSlot {
                owner,
                persisted,
                caps: wire.clone().into_capabilities(Zone::Remote),
                wire,
                endpoint,
                conn: Some(conn),
                last_seen: now,
                last_heard,
                connected_once: true,
                heartbeat_proven: false,
                draining: false,
                drain_reason: None,
                hold_until: None,
                services: Vec::new(),
                stopping: BTreeSet::new(),
                restored: false,
                load: None,
                refused: None,
                elsewhere,
            },
        );
        if let Some(c) = self.conns.get_mut(&conn) {
            c.role = Role::Runner(name.to_string());
        }
        if first_contact {
            for job in self.active.iter_mut() {
                if job.runner.as_deref() == Some(name) && job.lost_floor.is_some() {
                    job.lost_floor = Some(now);
                }
            }
        }
        self.publish(
            None,
            QueueEvent::RunnerOnline {
                name: name.to_string(),
            },
        );
        self.recheck_secrets().await;
        Ok(())
    }

    pub(crate) async fn runner_resumed(
        &mut self,
        runner: &str,
        points: &[lr_proto::ResumePoint],
        incomplete: bool,
    ) {
        let held = |j: &Job| {
            j.runner.as_deref() == Some(runner) && j.started_at.is_none() && j.gone_since.is_some()
        };
        let (unknown, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|j| held(j) && !points.iter().any(|p| p.job == j.key.job));
        self.active = keep;
        for j in self.active.iter_mut().filter(|j| held(j)) {
            j.gone_since = None;
        }
        let mut changed = !unknown.is_empty();
        for job in unknown {
            self.requeue_or_retry(job).await;
        }
        let forgotten = |j: &Job| {
            !incomplete
                && j.runner.as_deref() == Some(runner)
                && j.started_at.is_some()
                && !points.iter().any(|p| p.job == j.key.job)
        };
        let (gone, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(forgotten);
        self.active = keep;
        changed |= !gone.is_empty();
        let now = self.now();
        for job in gone {
            self.lose(job, now, ReasonCode::RunnerLost).await;
        }
        if changed {
            self.plan().await;
        }
    }

    pub(crate) fn confirm_assign(&mut self, runner: &str, job: &lr_core::JobId) {
        if let Some(j) = self
            .active
            .iter_mut()
            .find(|j| j.runner.as_deref() == Some(runner) && &j.key.job == job)
        {
            j.confirmed = true;
        }
    }

    pub(crate) async fn resend_cancels(&mut self, name: &str) {
        let pending: Vec<usize> = (0..self.active.len())
            .filter(|&i| {
                let j = &self.active[i];
                j.runner.as_deref() == Some(name) && j.cancel.as_ref().is_some_and(|c| !c.sent)
            })
            .collect();
        for i in pending {
            self.send_cancel(i).await;
        }
    }

    pub(crate) fn runner_views(&self) -> Vec<RunnerView> {
        let now = self.now();
        self.runners
            .iter()
            .map(|(name, s)| RunnerView {
                name: name.clone(),
                caps: s.caps.clone(),
                endpoint: s.endpoint.clone(),
                online: s.serves(now) || s.holds_orders(now),
                draining: s.draining && s.conn.is_some(),
                load: s.load.map(Into::into),
                slots_only: false,
            })
            .chain(self.slot_views())
            .collect()
    }

    pub(crate) fn runner_conn(&self, name: &str) -> Option<ConnId> {
        self.runners.get(name).and_then(|s| s.conn)
    }

    pub(crate) fn distrust_free_disk(&mut self, name: &str) {
        if let Some(load) = self.runners.get_mut(name).and_then(|s| s.load.as_mut()) {
            load.free_disk_mb = Some(0);
        }
    }

    pub(crate) async fn runner_heartbeat(&mut self, name: &str, load: Option<WireLoad>) {
        let now = self.now();
        let Some(slot) = self.runners.get_mut(name) else {
            return;
        };
        let liveness = slot.liveness(now);
        let was_online = liveness == RunnerLiveness::Online;
        if !was_online && slot.conn.is_some() {
            let state = format!("{liveness:?}");
            self.diag(
                Level::Info,
                "runner is back in the pool",
                &[("runner", name), ("was", &state)],
            );
        }
        let Some(slot) = self.runners.get_mut(name) else {
            return;
        };
        slot.last_seen = now;
        slot.last_heard = now;
        slot.heartbeat_proven = true;
        let load_changed = load.is_some() && slot.load != load;
        if load.is_some() {
            slot.load = load;
        }
        let state = if slot.draining {
            RunnerState::Draining
        } else {
            RunnerState::Online
        };
        if slot.persisted {
            if let Err(e) = self.store.set_runner_state(name, state, now).await {
                self.diag(
                    Level::Error,
                    "storage failed: could not record the runner heartbeat",
                    &[("runner", name), ("error", &e.to_string())],
                );
            }
        }
        let on_load = self
            .wait_codes
            .values()
            .any(|c| matches!(*c, "foreign_load" | "low_disk"));
        if !was_online || (load_changed && on_load) {
            self.plan().await;
        }
    }

    pub(crate) async fn runner_gone(&mut self, name: &str, reason: &str) {
        let now = self.now();
        let hold_s = self.upgrade_hold_s();
        let Some(slot) = self.runners.get_mut(name) else {
            return;
        };
        if slot.conn.take().is_none() {
            return;
        }
        self.diag(
            Level::Info,
            "runner left the pool",
            &[("runner", name), ("reason", reason)],
        );
        let Some(slot) = self.runners.get_mut(name) else {
            return;
        };
        slot.load = None;
        if slot.drains_for_upgrade() {
            slot.hold_until = Some(now.plus_secs(hold_s));
        }
        if slot.persisted {
            if let Err(e) = self
                .store
                .set_runner_state(name, RunnerState::Offline, now)
                .await
            {
                self.diag(
                    Level::Error,
                    "storage failed: could not record the runner going offline",
                    &[("runner", name), ("error", &e.to_string())],
                );
            }
        }
        self.publish(
            None,
            QueueEvent::RunnerOffline {
                name: name.to_string(),
            },
        );
        let (back, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.active).into_iter().partition(|j| {
                j.runner.as_deref() == Some(name) && j.started_at.is_none() && !j.confirmed
            });
        self.active = keep;
        for job in self.active.iter_mut() {
            if job.runner.as_deref() == Some(name) {
                if let Some(c) = job.cancel.as_mut() {
                    c.sent = false;
                }
                if job.started_at.is_none() && job.gone_since.is_none() {
                    job.gone_since = Some(now);
                }
            }
        }
        for job in back {
            self.requeue_or_retry(job).await;
        }
        self.return_stranded().await;
        self.plan().await;
    }
}

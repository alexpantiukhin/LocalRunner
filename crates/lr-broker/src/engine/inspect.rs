use super::conn::ConnId;
use super::runners::RunnerSlot;
use super::{Client, Engine};
use crate::api::Viewer;
use lr_core::{
    suitable, Free, JobId, Leftover, Plan, QueueEntry, Requirements, RunnerView, Scheduler,
    Timestamp, Zone,
};
use lr_proto::{
    BrokerToHub, CapabilitiesQuery, CapabilitiesReply, HeldTag, OrderSpec, PoolInfo, RunnerCaps,
    RunnerInfo, RunnerKind, RunnerLiveness, WindowLoad, WireCapabilities, MAX_LOAD_WINDOWS,
};
use std::collections::BTreeSet;

/// The capabilities of a runner as the hub matches them: a runner restored from the database
/// that has not reconnected reads as one that has not reported its secrets, as the broker
/// reads it.
fn hub_caps(viewer: &Viewer, slot: &RunnerSlot) -> WireCapabilities {
    let mut caps = caps_for(viewer, slot);
    if slot.caps.secrets.is_none() {
        caps.version = None;
        caps.secrets.clear();
    }
    caps
}

fn caps_for(viewer: &Viewer, slot: &RunnerSlot) -> WireCapabilities {
    let mut caps = slot.wire.clone();
    let own = caps.machine.as_ref().is_some_and(|m| m.0 == viewer.key);
    if !viewer.owner && !own {
        caps.machine = None;
    }
    caps
}

/// Why a runner takes no orders for lack of disk: its free disk is below its `[accept]
/// min_free_disk_mb`.
pub(crate) fn low_disk_note(free_mb: Option<u64>, floor_mb: Option<u64>) -> Option<String> {
    match (free_mb, floor_mb) {
        (Some(free), Some(floor)) if free < floor => Some(format!(
            "not taking orders: {free} MB free of {floor} MB needed"
        )),
        _ => None,
    }
}

fn least_order() -> Requirements {
    Requirements {
        platform: None,
        timeout_s: 1,
        mem_mb: 1,
        cpu: 1,
        disk_mb: 0,
        programs: Vec::new(),
        tags: BTreeSet::new(),
        exclusive: BTreeSet::new(),
        services: Vec::new(),
        secrets: BTreeSet::new(),
        cache: Vec::new(),
        zones: None,
        commands: BTreeSet::new(),
        variant_gate: Default::default(),
        env: Default::default(),
    }
}

impl Engine {
    pub(crate) fn pool_free(&self) -> (u64, u32) {
        let running = self.running_jobs();
        let pool = self.policy.policy().pool();
        let mem = pool.mem_mb.saturating_sub(
            running
                .iter()
                .map(|j| j.entry.order.requirements.mem_mb)
                .sum(),
        );
        let cpu = pool
            .cpu
            .saturating_sub(running.iter().map(|j| j.entry.order.requirements.cpu).sum());
        (mem, cpu)
    }

    fn pool_has_room(&self) -> bool {
        let mut sched = Scheduler::new(self.policy.policy().pool().clone());
        for job in self.running_jobs() {
            sched.insert_running(&job.entry.order.job, &job.entry.order.requirements);
        }
        sched
            .can_grant(&JobId(String::new()), &least_order())
            .is_ok()
    }

    fn held_tags(&self, viewer: &Viewer, runner: Option<&str>) -> Vec<HeldTag> {
        let pool = self.policy.policy().pool();
        let mut held = Vec::new();
        for job in self
            .active
            .iter()
            .filter(|j| runner.is_none_or(|r| j.runner.as_deref() == Some(r)))
        {
            let req = &job.entry.order.requirements;
            let shown = if self.access_to(viewer, &job.key.client).sees_fields() {
                job.key.job.clone()
            } else {
                JobId(String::new())
            };
            for tag in req.tags.iter().chain(req.exclusive.iter()) {
                held.push(HeldTag {
                    tag: tag.clone(),
                    job: shown.clone(),
                    exclusive: req.exclusive.contains(tag) || pool.exclusive_tags.contains(tag),
                });
            }
        }
        if runner.is_none() {
            for row in self.reserves.values() {
                for tag in row.tags.iter().chain(row.exclusive.iter()) {
                    held.push(HeldTag {
                        tag: tag.clone(),
                        job: super::reserve::holder_id(&row.name),
                        exclusive: row.exclusive.contains(tag) || pool.exclusive_tags.contains(tag),
                    });
                }
            }
        }
        held
    }

    pub(crate) fn runner_infos(&self, viewer: &Viewer, client: &Client) -> Vec<RunnerInfo> {
        let now = self.now();
        let (free_mem, free_cpu) = self.pool_free();
        let pool_name = self.policy.file().pool.display_name().to_string();
        let room = self.pool_has_room();
        self.runners
            .iter()
            .map(|(name, slot)| {
                let liveness = slot.liveness(now);
                let busy = self
                    .active
                    .iter()
                    .any(|j| j.runner.as_deref() == Some(name.as_str()));
                let low_disk = low_disk_note(
                    slot.load.and_then(|l| l.free_disk_mb),
                    slot.wire.accept_min_free_disk_mb,
                );
                RunnerInfo {
                    name: name.clone(),
                    online: liveness != RunnerLiveness::Offline,
                    caps: {
                        let mut caps = caps_for(viewer, slot);
                        if let Some(free) = slot.load.and_then(|l| l.free_disk_mb) {
                            caps.disk_mb = free;
                        }
                        caps
                    },
                    last_seen: Some(slot.last_seen),
                    free_mem_mb: free_mem,
                    free_cpu,
                    held_tags: self.held_tags(viewer, Some(name)),
                    services: slot.services.clone(),
                    unmet: low_disk.iter().cloned().collect(),
                    liveness: Some(liveness),
                    silent_for_s: Some(now.millis_since(slot.last_heard) / 1000),
                    kind: Some(if slot.persisted {
                        RunnerKind::Joined
                    } else {
                        RunnerKind::Local
                    }),
                    pool: Some(pool_name.clone()),
                    can_start_now: Some(
                        slot.takes_work()
                            && liveness == RunnerLiveness::Online
                            && !busy
                            && room
                            && low_disk.is_none(),
                    ),
                    busy: Some(busy),
                    zone: Some(self.site.zone_between(
                        &client.endpoint,
                        &client.label,
                        &slot.endpoint,
                        name,
                    )),
                    unmanaged: None,
                }
            })
            .chain(self.unmanaged_infos(client))
            .collect()
    }

    pub(crate) fn pool_infos(&self, viewer: &Viewer) -> Vec<PoolInfo> {
        let pool = self.policy.policy().pool();
        let (mem_free_mb, cpu_free) = self.pool_free();
        vec![PoolInfo {
            name: self.policy.file().pool.display_name().to_string(),
            mem_total_mb: pool.mem_mb,
            mem_free_mb,
            cpu_total: pool.cpu,
            cpu_free,
            held_tags: self.held_tags(viewer, None),
            runners: self
                .runners
                .keys()
                .chain(self.unmanaged.keys())
                .cloned()
                .collect(),
            reserves: self.reserve_views(),
        }]
    }

    /// Whether the planning pass would assign `spec` of `client` to a runner at once, when it
    /// joined the queue now, and what the order would leave: on that runner, or, when it would
    /// wait, on the runner the policy prefers for it once the pool is idle.
    fn try_order(
        &self,
        client: &Client,
        mut spec: OrderSpec,
        now: Timestamp,
    ) -> (bool, Option<Leftover>) {
        spec.requirements.commands = self.command_names(&client.key, &client.label, &spec);
        let id = JobId("#probe".into());
        let entry = self.queue_entry(client, &spec, id.clone());
        let plan = self.plan_holding_with(now, self.service_mem_mb(), Some(entry.clone()));
        if let Some(a) = plan.assignments.iter().find(|a| a.job == id) {
            return (
                true,
                self.leftover(&a.runner, &entry, self.free_after(&plan)),
            );
        }
        let pool = self.policy.policy().pool();
        let left = self
            .preferred_runner(&entry)
            .and_then(|name| self.leftover(&name, &entry, (pool.mem_mb, pool.cpu)));
        (false, left)
    }

    fn free_after(&self, plan: &Plan) -> (u64, u32) {
        let (mem, cpu) = self.pool_free();
        let taken = |a: &lr_core::Assignment| self.queue.iter().find(|j| j.internal == a.job);
        plan.assignments.iter().filter_map(taken).fold(
            (mem.saturating_sub(self.service_mem_mb()), cpu),
            |(mem, cpu), job| {
                let req = &job.entry.order.requirements;
                (mem.saturating_sub(req.mem_mb), cpu.saturating_sub(req.cpu))
            },
        )
    }

    fn preferred_runner(&self, entry: &QueueEntry) -> Option<String> {
        let views = self.runner_views();
        let fitting: Vec<(&RunnerView, Zone)> = views
            .iter()
            .filter(|view| view.online)
            .filter_map(|view| Some((view, suitable(entry, view, &self.site).ok()?)))
            .collect();
        let policy = self.policy.policy();
        let idle = Free {
            mem_mb: policy.pool().mem_mb,
            cpu: policy.pool().cpu,
        };
        let ranked = policy.rank_runners(entry, fitting, idle);
        ranked.first().map(|r| r.candidate.0.name.clone())
    }

    fn leftover(&self, runner: &str, entry: &QueueEntry, free: (u64, u32)) -> Option<Leftover> {
        let caps = &self.runners.get(runner)?.caps;
        let pool = self.policy.policy().pool();
        let capacity = (caps.mem_mb.min(pool.mem_mb), caps.cpu.min(pool.cpu));
        let services = self.pending_service_mb(runner, &entry.order.requirements);
        let req = &entry.order.requirements;
        let mem_mb = req.mem_mb.saturating_add(services);
        Some(Leftover::after(capacity, free, mem_mb, req.cpu))
    }

    pub(crate) async fn capabilities(&self, conn: ConnId, client: &Client, q: CapabilitiesQuery) {
        let viewer = Self::viewer(client);
        let now = self.now();
        let refusal = q
            .probe
            .as_ref()
            .and_then(|spec| self.intake_refusal(client, spec));
        let (start_now, leftover) = match q.probe {
            None => (None, None),
            Some(_) if refusal.is_some() => (Some(false), None),
            Some(spec) => {
                let (now, left) = self.try_order(client, *spec, now);
                (Some(now), left)
            }
        };
        let runners = self
            .runners
            .iter()
            .map(|(name, slot)| RunnerCaps {
                name: name.clone(),
                online: slot.liveness(now) == RunnerLiveness::Online,
                zone: self
                    .site
                    .zone_between(&client.endpoint, &client.label, &slot.endpoint, name),
                caps: hub_caps(&viewer, slot),
            })
            .collect();
        let load = match q.load_window_s {
            Some(window_s) => self.broker_load(client, window_s).await,
            None => None,
        };
        let mut more_loads = Vec::new();
        let further = MAX_LOAD_WINDOWS - 1;
        for window_s in q.more_windows_s.into_iter().take(further) {
            if let Some(load) = self.broker_load(client, window_s).await {
                more_loads.push(WindowLoad { window_s, load });
            }
        }
        self.answer(
            conn,
            &BrokerToHub::CapabilitiesReply(CapabilitiesReply {
                req: q.req,
                zone: self.zone_of_peer(&client.endpoint),
                runners,
                start_now,
                refusal,
                load,
                more_loads,
                leftover,
            }),
        );
    }
}

use super::conn::ConnId;
use super::runners::RunnerSlot;
use super::{Client, Engine};
use crate::api::Viewer;
use lr_core::{
    suitable, Free, JobId, Leftover, Plan, QueueEntry, Requirements, RunnerView, Scheduler,
    Timestamp, Wait, Zone,
};
use lr_proto::{
    BrokerToHub, CapabilitiesQuery, CapabilitiesReply, HeldTag, OrderSpec, PoolInfo, RunnerCaps,
    RunnerInfo, RunnerKind, RunnerLiveness, WindowLoad, WireCapabilities, MAX_LOAD_WINDOWS,
};
use std::collections::BTreeSet;

/// For how long after its start a broker waits for a restored runner that has a job before it
/// shows it as offline.
const RECONNECT_GRACE_S: u64 = 60;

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
        variant_programs: Vec::new(),
        exclusive_dir: None,
        env: Default::default(),
        hub_values: Vec::new(),
        scaling: None,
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
                    speed_milli: None,
                    speed_manual: false,
                    other_machine: slot.persisted
                        && slot
                            .elsewhere
                            .unwrap_or_else(|| self.gate.as_ref().is_some_and(|g| g.allows(name))),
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
                    unmet: low_disk
                        .iter()
                        .chain(slot.refused.iter().filter(|_| slot.conn.is_none()))
                        .cloned()
                        .collect(),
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
                    reconnecting: busy
                        && slot.conn.is_none()
                        && slot.restored
                        && !slot.connected_once
                        && now < self.booted_at.plus_secs(RECONNECT_GRACE_S),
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
    ) -> (bool, Option<Leftover>, Option<String>) {
        spec.requirements.commands = self.command_names(&client.key, &client.label, &spec);
        let id = JobId("#probe".into());
        let entry = self.queue_entry(client, &spec, id.clone());
        let plan = self.plan_holding_with(now, self.service_mem_mb(), Some(entry.clone()));
        if let Some(a) = plan.assignments.iter().find(|a| a.job == id) {
            return (
                true,
                self.leftover(&a.runner, &entry, self.free_after(&plan, now)),
                None,
            );
        }
        let left = self
            .preferred_runner(&entry)
            .and_then(|name| self.leftover(&name, &entry, self.idle_pool()));
        let wait = plan.waiting.iter().find(|(job, _)| *job == id);
        let viewer = Self::viewer(client);
        (
            false,
            left,
            wait.map(|(_, wait)| self.probe_wait(&viewer, wait)),
        )
    }

    /// The wait of a probed order as `viewer` may read it, led by the slots that hold the pool
    /// when the pool is what it waits for.
    fn probe_wait(&self, viewer: &Viewer, wait: &Wait) -> String {
        let text = self.wait_text_with(wait, |id| self.named_for(viewer, id));
        if !matches!(wait, Wait::Memory { .. } | Wait::Cpu { .. }) {
            return text;
        }
        let slots: Vec<&str> = self
            .reserves
            .keys()
            .map(String::as_str)
            .filter(|name| self.is_slot_row(name))
            .collect();
        let hidden = slots.iter().any(|name| !self.sees_slot(viewer, name));
        match slots.as_slice() {
            [] => text,
            [_] if hidden => format!("a slot: {text}"),
            _ if hidden => format!("slots: {text}"),
            [one] => format!("slot of {one}: {text}"),
            many => format!("slots of {}: {text}", many.join(", ")),
        }
    }

    fn sees_slot(&self, viewer: &Viewer, name: &str) -> bool {
        viewer.owner
            || self
                .slot_holders
                .get(name)
                .is_some_and(|h| self.access_to(viewer, &h.client.key).sees_fields())
    }

    fn named_for(&self, viewer: &Viewer, id: &JobId) -> JobId {
        let job = self
            .active
            .iter()
            .chain(self.queue.iter())
            .find(|j| &j.internal == id);
        let seen = match job {
            Some(job) => self.access_to(viewer, &job.key.client).sees_fields(),
            None => {
                viewer.owner
                    || self.reserves.keys().any(|name| {
                        super::reserve::holder_id(name) == *id && self.sees_slot(viewer, name)
                    })
            }
        };
        match seen {
            true => self.public_id(id),
            false => JobId("of another client".into()),
        }
    }

    fn free_after(&self, plan: &Plan, now: Timestamp) -> Free {
        let mut pool = self.policy.policy().pool().clone();
        pool.mem_mb = pool.mem_mb.saturating_sub(self.service_mem_mb());
        let mut sched = Scheduler::new(pool);
        let queue = self.planned_queue(now);
        let assigned = queue
            .iter()
            .filter(|e| plan.assignments.iter().any(|a| a.job == e.order.job));
        for order in assigned.map(|e| &e.order) {
            let on = plan.assignments.iter().find(|a| a.job == order.job);
            match on.filter(|a| self.runners.contains_key(&a.runner)) {
                Some(a) => {
                    sched.insert_running(&order.job, &order.requirements.for_runner(&a.runner))
                }
                None => sched.insert_running(&order.job, &order.requirements),
            }
        }
        for job in self.planned_running() {
            sched.insert_running(&job.entry.order.job, &job.entry.order.requirements);
        }
        sched.free()
    }

    fn idle_pool(&self) -> Free {
        let pool = self.policy.policy().pool();
        Free {
            mem_mb: pool.mem_mb,
            cpu: pool.cpu,
        }
    }

    fn preferred_runner(&self, entry: &QueueEntry) -> Option<String> {
        let views = self.runner_views();
        let fitting: Vec<(&RunnerView, Zone)> = views
            .iter()
            .filter(|view| view.online)
            .filter_map(|view| Some((view, suitable(entry, view, &self.site).ok()?)))
            .collect();
        let req = &entry.order.requirements;
        let mem_on = |view: &RunnerView| self.mem_with_services_mb(&view.name, req);
        let policy = self.policy.policy();
        let ranked = policy.rank_runners(entry, fitting, self.idle_pool(), &mem_on);
        ranked.first().map(|r| r.candidate.0.name.clone())
    }

    fn leftover(&self, runner: &str, entry: &QueueEntry, free: Free) -> Option<Leftover> {
        let caps = &self.runners.get(runner)?.caps;
        let pool = self.policy.policy().pool();
        let req = entry.order.requirements.for_runner(runner);
        let mem_mb = self.mem_with_services_mb(runner, &req);
        Some(Leftover::on(caps, pool, free, mem_mb, req.cpu))
    }

    pub(crate) async fn capabilities(&self, conn: ConnId, client: &Client, q: CapabilitiesQuery) {
        let viewer = Self::viewer(client);
        let now = self.now();
        let refusal = q
            .probe
            .as_ref()
            .and_then(|spec| self.intake_refusal(client, spec));
        let (start_now, leftover, wait) = match q.probe {
            None => (None, None, None),
            Some(_) if refusal.is_some() => (Some(false), None, None),
            Some(spec) => {
                let (now, left, wait) = self.try_order(client, *spec, now);
                (Some(now), left, wait)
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
                wait,
            }),
        );
    }
}

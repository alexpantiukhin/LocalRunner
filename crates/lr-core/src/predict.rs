use crate::admission::{same_host, ForeignLoadMode};
use crate::model::{JobId, Timestamp, Zone};
use crate::policy::Policy;
use crate::queue::{Assignment, QueueEntry, Reservation, RunnerView, RunningJob, ServeLog};
use crate::routing::suitable;
use crate::scheduler::{Scheduler, Wait};
use crate::zone::Site;

/// What the broker knows when it plans: the queue, the runners, what runs, group usage.
#[derive(Debug, Clone, Copy)]
pub struct QueueState<'a> {
    /// Queued orders.
    pub queue: &'a [QueueEntry],
    /// Registered runners, online or not.
    pub runners: &'a [RunnerView],
    /// Jobs running now.
    pub running: &'a [RunningJob],
    /// Usage per group.
    pub served: &'a ServeLog,
}

/// Result of one planning pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Orders to start now, in dispatch order.
    pub assignments: Vec<Assignment>,
    /// Orders that stay queued, with the reason, in dispatch order.
    pub waiting: Vec<(JobId, Wait)>,
    /// The reserved earliest start of the head order, if it is blocked and predictable.
    pub reservation: Option<Reservation>,
}

#[derive(Debug, Clone, Copy)]
struct Slot<'a> {
    entry: &'a QueueEntry,
    runner: &'a str,
    zone: Option<Zone>,
    end: Timestamp,
}

impl Slot<'_> {
    fn holds_directory_of(&self, entry: &QueueEntry) -> bool {
        self.zone.is_some_and(Zone::in_client_directory) && self.entry.same_directory(entry)
    }
}

/// `entry` with the values `runner` gets for it.
fn on_runner(entry: &QueueEntry, runner: &RunnerView) -> QueueEntry {
    let mut own = entry.clone();
    own.order.requirements = entry
        .order
        .requirements
        .for_runner(&runner.name, &runner.caps)
        .into_owned();
    own
}

struct Planner<'a> {
    policy: &'a dyn Policy,
    site: &'a Site,
    runners: &'a [RunnerView],
    now: Timestamp,
}

impl<'a> Planner<'a> {
    fn start_now(
        &self,
        entry: &QueueEntry,
        slots: &[Slot<'_>],
    ) -> Result<Vec<(&'a RunnerView, Zone)>, Wait> {
        let mut any_online = false;
        let mut any_draining = false;
        let mut offline = Vec::new();
        let mut unreported = Vec::new();
        let mut free = Vec::new();
        let holder = slots.iter().find(|s| s.holds_directory_of(entry));
        let mut directory_held = None;
        for runner in self.runners {
            let zone = match suitable(entry, runner, self.site) {
                Ok(zone) => zone,
                Err(m) => {
                    if m.awaits_secrets() {
                        unreported.push(runner.name.clone());
                    }
                    continue;
                }
            };
            if !runner.online {
                any_draining |= runner.draining;
                offline.push(runner.name.clone());
                continue;
            }
            any_online = true;
            if let Some(held) = holder.filter(|_| zone.in_client_directory()) {
                directory_held = Some(held.entry.order.job.clone());
                continue;
            }
            if !slots.iter().any(|s| s.runner == runner.name) {
                free.push((runner, zone));
            }
        }
        if !any_online {
            if any_draining {
                return Err(Wait::RunnerDraining);
            }
            if offline.is_empty() && unreported.is_empty() {
                return Err(Wait::NoRunner);
            }
            offline.sort();
            offline.dedup();
            unreported.sort();
            unreported.dedup();
            return Err(Wait::RunnerOffline {
                runners: offline,
                unreported,
            });
        }
        if free.is_empty() {
            return Err(match directory_held {
                Some(holder) => Wait::Directory { holder },
                None => Wait::RunnerBusy,
            });
        }
        let mut sched = Scheduler::new(self.policy.pool().clone());
        for s in slots {
            sched.insert_running(&s.entry.order.job, &s.entry.order.requirements);
        }
        let running: Vec<&QueueEntry> = slots.iter().map(|s| s.entry).collect();
        let allowed = |own: &QueueEntry| {
            sched.can_grant(&own.order.job, &own.order.requirements)?;
            self.policy.gate(own, &running)
        };
        if entry.order.requirements.scaling.is_none() {
            allowed(entry)?;
        } else {
            let mut refused = None;
            free.retain(|(runner, _)| {
                allowed(&on_runner(entry, runner))
                    .map_err(|wait| refused.get_or_insert(wait).clone())
                    .is_ok()
            });
            if let Some(wait) = refused.filter(|_| free.is_empty()) {
                return Err(wait);
            }
        }
        let mem_on = |runner: &RunnerView| self.policy.order_mem_mb(entry, runner);
        Ok(self
            .policy
            .rank_runners(entry, free, sched.free(), &mem_on)
            .into_iter()
            .map(|r| r.candidate)
            .collect())
    }

    fn admit_load(
        &self,
        entry: &QueueEntry,
        candidates: Vec<(&'a RunnerView, Zone)>,
        slots: &[Slot<'_>],
        running: usize,
    ) -> Result<Vec<(&'a RunnerView, Zone)>, Wait> {
        let candidates = self.admit_disk(entry, candidates)?;
        let admission = self.policy.admission();
        if admission.foreign_load == ForeignLoadMode::Off {
            return Ok(candidates);
        }
        let mut refused = None;
        let mut kept = Vec::with_capacity(candidates.len());
        for (runner, zone) in candidates {
            let req = entry
                .order
                .requirements
                .for_runner(&runner.name, &runner.caps);
            let Some(load) = runner.load else {
                kept.push((runner, zone));
                continue;
            };
            let mut own_cpu = 0u32;
            let mut fresh_mem = 0u64;
            for (i, slot) in slots.iter().enumerate() {
                let here = self.runners.iter().any(|r| {
                    r.name == slot.runner
                        && same_host(&r.endpoint, &runner.endpoint, &self.site.broker_addrs)
                });
                if !here {
                    continue;
                }
                let req = &slot.entry.order.requirements;
                own_cpu = own_cpu.saturating_add(req.cpu);
                if i >= running {
                    fresh_mem = fresh_mem.saturating_add(req.mem_mb);
                }
            }
            match admission.check(&load, &req, own_cpu, fresh_mem) {
                Ok(()) => kept.push((runner, zone)),
                Err(w) => {
                    refused.get_or_insert(w);
                }
            }
        }
        match refused {
            Some(w) if kept.is_empty() => Err(w),
            _ => Ok(kept),
        }
    }

    fn admit_disk(
        &self,
        entry: &QueueEntry,
        candidates: Vec<(&'a RunnerView, Zone)>,
    ) -> Result<Vec<(&'a RunnerView, Zone)>, Wait> {
        let req = &entry.order.requirements;
        let mut short: Option<(u64, u64)> = None;
        let mut kept = Vec::with_capacity(candidates.len());
        for (runner, zone) in candidates {
            let floor = runner.caps.accept.min_free_disk_mb;
            let free = runner.load.and_then(|l| l.free_disk_mb);
            let (Some(floor), Some(free)) = (floor, free) else {
                kept.push((runner, zone));
                continue;
            };
            let needed = floor.max(req.disk_mb);
            if free >= needed {
                kept.push((runner, zone));
            } else if short.is_none_or(|(best, _)| free > best) {
                short = Some((free, needed));
            }
        }
        match short {
            Some((free_mb, needed_mb)) if kept.is_empty() => {
                Err(Wait::LowDisk { free_mb, needed_mb })
            }
            _ => Ok(kept),
        }
    }

    fn earliest(&self, entry: &QueueEntry, slots: &[Slot<'_>]) -> Option<Timestamp> {
        if self.start_now(entry, slots).is_ok() {
            return Some(self.now);
        }
        let mut ends: Vec<Timestamp> = slots.iter().map(|s| s.end.max(self.now)).collect();
        ends.sort();
        ends.dedup();
        ends.into_iter().find(|&t| {
            let left: Vec<Slot<'_>> = slots
                .iter()
                .copied()
                .filter(|s| s.end.max(self.now) > t)
                .collect();
            self.start_now(entry, &left).is_ok()
        })
    }
}

/// Earliest moment `entry` could start given `running`, predicted from each running job's
/// start plus `timeout_s` (spec 6); `None` when it cannot start even after all of them end,
/// for example because its runners are offline.
pub fn earliest_start(
    policy: &dyn Policy,
    site: &Site,
    entry: &QueueEntry,
    runners: &[RunnerView],
    running: &[RunningJob],
    now: Timestamp,
) -> Option<Timestamp> {
    let planner = Planner {
        policy,
        site,
        runners,
        now,
    };
    let slots: Vec<Slot<'_>> = running.iter().map(slot_of).collect();
    planner.earliest(entry, &slots)
}

fn slot_of(job: &RunningJob) -> Slot<'_> {
    Slot {
        entry: &job.entry,
        runner: &job.runner,
        zone: job.zone,
        end: job.deadline(),
    }
}

/// One planning pass (spec 6): which queued orders start now and on which runner.
///
/// Orders are taken in the policy's dispatch order. Each starts on the most preferred free
/// suitable runner when the pool, the reserves and the quotas allow. The first blocked order
/// whose start is predictable becomes the head: its earliest start is reserved, and a later
/// order may start before it only if, with that order running until its own `timeout_s`, the
/// head could still start at the reserved time (hole filling). An order that waits only for its
/// directory reserves nothing: it holds back no order of another directory. Running jobs are
/// never stopped.
/// Pure: call it again on every event.
pub fn pick_next(policy: &dyn Policy, site: &Site, state: &QueueState<'_>, now: Timestamp) -> Plan {
    let planner = Planner {
        policy,
        site,
        runners: state.runners,
        now,
    };
    let mut slots: Vec<Slot<'_>> = state.running.iter().map(slot_of).collect();
    let running = slots.len();
    let scaled: Vec<Vec<QueueEntry>> = state
        .queue
        .iter()
        .map(|entry| match entry.order.requirements.scaling {
            Some(_) => state.runners.iter().map(|r| on_runner(entry, r)).collect(),
            None => Vec::new(),
        })
        .collect();
    let mut plan = Plan::default();
    let mut head: Option<(&QueueEntry, Timestamp)> = None;
    for i in policy.order(state.queue, state.served, now) {
        let entry = &state.queue[i];
        let job = &entry.order.job;
        let on = |name: &str| {
            let at = state.runners.iter().position(|r| r.name == name);
            at.and_then(|at| scaled[i].get(at))
                .unwrap_or(&state.queue[i])
        };
        let ends = |own: &QueueEntry| now.plus_secs(own.order.requirements.timeout_s);
        let startable = planner
            .start_now(entry, &slots)
            .and_then(|c| planner.admit_load(entry, c, &slots, running));
        let chosen = match startable {
            Ok(candidates) => match head {
                None => Ok(candidates[0]),
                Some((h, at)) => candidates
                    .into_iter()
                    .find(|(runner, zone)| {
                        let mut with = slots.clone();
                        let own = on(&runner.name);
                        with.push(Slot {
                            entry: own,
                            runner: &runner.name,
                            zone: Some(*zone),
                            end: ends(own),
                        });
                        planner.earliest(h, &with).is_some_and(|t| t <= at)
                    })
                    .ok_or(Wait::HeadReserved {
                        head: h.order.job.clone(),
                        at,
                    }),
            },
            Err(wait) => {
                let reserves = !matches!(wait, Wait::ForeignLoad { .. } | Wait::Directory { .. });
                if head.is_none() && reserves {
                    if let Some(at) = planner.earliest(entry, &slots) {
                        head = Some((entry, at));
                        plan.reservation = Some(Reservation {
                            job: job.clone(),
                            at,
                        });
                    }
                }
                Err(wait)
            }
        };
        match chosen {
            Ok((runner, zone)) => {
                let own = on(&runner.name);
                slots.push(Slot {
                    entry: own,
                    runner: &runner.name,
                    zone: Some(zone),
                    end: ends(own),
                });
                plan.assignments.push(Assignment {
                    job: job.clone(),
                    runner: runner.name.clone(),
                    zone,
                });
            }
            Err(wait) => plan.waiting.push((job.clone(), wait)),
        }
    }
    plan
}

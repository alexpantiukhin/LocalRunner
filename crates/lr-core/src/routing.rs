use crate::matching::{satisfies, Mismatch, MismatchReason};
use crate::model::Zone;
use crate::queue::{ClientView, QueueEntry, RunnerView, SLOT_PREFIX};
use crate::requirements::Requirements;
use crate::scheduler::{Free, PoolLimits, Reject};
use crate::stage::{Leftover, RunnerStage};
use crate::zone::Site;
use std::cmp::Reverse;

/// Checks that `runner` suits `entry` (spec 3.7, 4) and returns the pairwise zone of the
/// runner relative to the client.
///
/// The zone is computed from the two connections, not taken from the runner report. A slot
/// entry (job id [`SLOT_PREFIX`] and a name) suits only the slots-only runner of that name; any
/// other entry suits no slots-only runner. A runner the order avoids does not suit it.
pub fn suitable(entry: &QueueEntry, runner: &RunnerView, site: &Site) -> Result<Zone, Mismatch> {
    let slot = entry.order.job.0.strip_prefix(SLOT_PREFIX);
    let checked = check(&entry.client, &entry.order.requirements, slot, runner, site);
    if !entry.order.avoid.contains(&runner.name) {
        return checked;
    }
    let mut reasons = checked.err().map_or_else(Vec::new, |m| m.reasons);
    reasons.push(MismatchReason::OutOfDiskBefore);
    Err(Mismatch { reasons })
}

/// Checks that `runner` suits the requirements `req` of an ordinary order of `client`, as
/// [`suitable`] does for a queued order, and returns the pairwise zone of the runner relative
/// to `client`.
pub fn suitable_for(
    client: &ClientView,
    req: &Requirements,
    runner: &RunnerView,
    site: &Site,
) -> Result<Zone, Mismatch> {
    check(client, req, None, runner, site)
}

fn kind_mismatch(slot: Option<&str>, runner: &RunnerView) -> Option<MismatchReason> {
    match slot {
        Some(name) if !(runner.slots_only && runner.name == name) => {
            Some(MismatchReason::SlotOfAnotherRunner {
                runner: name.to_string(),
            })
        }
        None if runner.slots_only => Some(MismatchReason::SlotsOnly),
        _ => None,
    }
}

fn check(
    client: &ClientView,
    req: &Requirements,
    slot: Option<&str>,
    runner: &RunnerView,
    site: &Site,
) -> Result<Zone, Mismatch> {
    let zone = site.zone_between(
        &client.endpoint,
        &client.label,
        &runner.endpoint,
        &runner.name,
    );
    let mut caps = runner.caps.clone();
    caps.zone = zone;
    let mut reasons: Vec<MismatchReason> = kind_mismatch(slot, runner).into_iter().collect();
    if let Err(m) = satisfies(&caps, req, &runner.name) {
        reasons.extend(m.reasons);
    }
    if reasons.is_empty() {
        Ok(zone)
    } else {
        Err(Mismatch { reasons })
    }
}

/// Sorts suitable runners by preference (spec 3.7): by the position of their zone in
/// `zone_order` (zones not listed go last), then by the largest capacity, then by name.
pub fn sort_by_preference(candidates: &mut [(&RunnerView, Zone)], zone_order: &[Zone]) {
    let rank = |z: Zone| {
        zone_order
            .iter()
            .position(|x| *x == z)
            .unwrap_or(zone_order.len())
    };
    candidates.sort_by(|(a, za), (b, zb)| {
        rank(*za)
            .cmp(&rank(*zb))
            .then_with(|| Reverse(a.caps.mem_mb).cmp(&Reverse(b.caps.mem_mb)))
            .then_with(|| Reverse(a.caps.cpu).cmp(&Reverse(b.caps.cpu)))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Sorts suitable runners by `stages`, what one finds equal by the next; runners equal on every
/// stage are compared by the same stages over their whole capacity, and then keep their order.
/// The leftover of a runner is [`Leftover::on`] of `pool` and `free` after an order of `cpu`
/// cores and the memory `mem_on` gives for that runner.
pub fn sort_by_stages(
    candidates: &mut [(&RunnerView, Zone)],
    stages: &[RunnerStage],
    pool: &PoolLimits,
    free: Free,
    mem_on: &dyn Fn(&RunnerView) -> u64,
    cpu: u32,
) {
    candidates.sort_by_cached_key(|(runner, zone)| {
        let whole = (runner.caps.mem_mb, runner.caps.cpu);
        let mem_mb = mem_on(runner);
        let now = Leftover::on(&runner.caps, pool, free, mem_mb, cpu);
        let idle = Leftover::after(whole, whole, mem_mb, cpu);
        [now, idle].map(|left| {
            stages
                .iter()
                .map(|stage| match stage {
                    RunnerStage::Zone { order } => (false, order.rank(*zone) as u64),
                    RunnerStage::Resources(r) => r.key(r.of(&left)),
                })
                .collect::<Vec<_>>()
        })
    });
}

/// Intake check against the registered runners (spec 3.4, 3.7, 4).
///
/// An order limited to the `local` zone is refused when no runner of the client's installation
/// is online, and with numbers when they are online but none suits. Any other order is refused
/// with numbers when no registered runner suits it, online or not; when every suitable runner
/// is offline it is accepted and waits.
pub fn check_runners(
    entry: &QueueEntry,
    runners: &[RunnerView],
    site: &Site,
) -> Result<(), Reject> {
    let candidates: Vec<&RunnerView> = if entry.order.requirements.local_only() {
        let own: Vec<&RunnerView> = runners
            .iter()
            .filter(|r| r.online)
            .filter(|r| {
                site.zone_between(
                    &entry.client.endpoint,
                    &entry.client.label,
                    &r.endpoint,
                    &r.name,
                ) == Zone::Local
            })
            .collect();
        if own.is_empty() {
            return Err(Reject::NoRunnerOnMachine);
        }
        own
    } else {
        runners.iter().collect()
    };
    let mut mismatches = Vec::new();
    for runner in candidates {
        match suitable(entry, runner, site) {
            Ok(_) => return Ok(()),
            Err(m) if m.awaits_secrets() => return Ok(()),
            Err(m) => mismatches.push((runner.name.clone(), m)),
        }
    }
    Err(Reject::NoMatchingRunner {
        runners: mismatches,
    })
}

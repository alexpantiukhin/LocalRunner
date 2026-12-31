use crate::limits::RECENT_MAX;
use crate::not_moved::Why;
use lr_core::JobId;
use std::collections::{BTreeMap, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) rule: Option<String>,
    pub(crate) stages: String,
    pub(crate) ranked: Vec<(String, String)>,
}

impl Placement {
    pub(crate) fn text(&self) -> String {
        let preference = self
            .rule
            .as_ref()
            .map_or_else(|| "default preference".into(), |r| format!("rule `{r}`"));
        let mut out = format!("routing: {preference}\n  stages: {}", self.stages);
        for (i, (name, reason)) in self.ranked.iter().enumerate() {
            out.push_str(&format!("\n  {}. {name}: {reason}", i + 1));
        }
        out
    }
}

#[derive(Debug)]
struct Claim {
    gen: u64,
    broker: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Ledger {
    claims: BTreeMap<JobId, Claim>,
    placements: BTreeMap<JobId, (String, Placement)>,
    placed: VecDeque<JobId>,
    not_moved: BTreeMap<JobId, (String, Why)>,
}

impl Ledger {
    pub(crate) fn begin(&mut self, job: JobId, gen: u64) {
        self.unplace(&job);
        self.not_moved.remove(&job);
        self.claims.insert(job, Claim { gen, broker: None });
    }

    pub(crate) fn claim(&mut self, job: &JobId, gen: u64, broker: String, placement: Placement) {
        let Some(c) = self.claims.get_mut(job).filter(|c| c.gen == gen) else {
            return;
        };
        c.broker = Some(broker.clone());
        self.unplace(job);
        if self.placed.len() >= RECENT_MAX {
            if let Some(old) = self.placed.pop_front() {
                self.placements.remove(&old);
            }
        }
        self.placed.push_back(job.clone());
        self.placements.insert(job.clone(), (broker, placement));
    }

    fn unplace(&mut self, job: &JobId) {
        if self.placements.remove(job).is_some() {
            self.placed.retain(|j| j != job);
        }
    }

    pub(crate) fn routing(&self, job: &JobId, broker: &str) -> Option<String> {
        let claim = self.claims.get(job);
        if claim.is_some_and(|c| c.broker.as_deref() != Some(broker)) {
            return None;
        }
        let (chosen, placement) = self.placement(job)?;
        (chosen == broker).then(|| placement.text())
    }

    pub(crate) fn placement(&self, job: &JobId) -> Option<(&str, &Placement)> {
        self.placements
            .get(job)
            .map(|(broker, p)| (broker.as_str(), p))
    }

    pub(crate) fn release(&mut self, job: &JobId, gen: u64) {
        if let Some(c) = self.claims.get_mut(job).filter(|c| c.gen == gen) {
            c.broker = None;
        }
    }

    pub(crate) fn hold(&mut self, job: JobId, gen: u64, broker: String) {
        if self.placement(&job).is_some_and(|(b, _)| b != broker) {
            self.unplace(&job);
        }
        let broker = Some(broker);
        self.claims.insert(job, Claim { gen, broker });
    }

    /// Records why the broker that holds the order keeps it, or that nothing is known.
    pub(crate) fn not_moved(&mut self, job: &JobId, why: Option<(String, Why)>) {
        match why {
            Some(why) => self.not_moved.insert(job.clone(), why),
            None => self.not_moved.remove(job),
        };
    }

    pub(crate) fn why_not_moved(&self, job: &JobId, broker: &str) -> Option<&Why> {
        let (held, why) = self.not_moved.get(job)?;
        (held == broker).then_some(why)
    }

    pub(crate) fn forget(&mut self, job: &JobId) {
        self.claims.remove(job);
        self.not_moved.remove(job);
    }

    pub(crate) fn give_back(&mut self, job: &JobId) {
        self.forget(job);
        self.unplace(job);
    }

    pub(crate) fn unreported(&self, broker: &str, own_running: &[JobId]) -> u32 {
        let count = self
            .claims
            .iter()
            .filter(|(job, c)| c.broker.as_deref() == Some(broker) && !own_running.contains(job))
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement() -> Placement {
        Placement {
            rule: None,
            stages: "zone local > lan > remote".into(),
            ranked: vec![("lan-a".into(), "configured order".into())],
        }
    }

    fn place(ledger: &mut Ledger, job: &JobId) {
        ledger.begin(job.clone(), 1);
        ledger.claim(job, 1, "lan-a".into(), placement());
    }

    #[test]
    fn the_oldest_placement_is_dropped_above_the_limit() {
        let mut ledger = Ledger::default();
        let jobs: Vec<JobId> = (0..=RECENT_MAX).map(|i| JobId(format!("j{i}"))).collect();
        for job in &jobs {
            place(&mut ledger, job);
            ledger.forget(job);
        }
        assert!(ledger.placement(&jobs[0]).is_none());
        assert!(ledger.placement(&jobs[1]).is_some());
        assert!(ledger.placement(&jobs[RECENT_MAX]).is_some());
    }

    #[test]
    fn a_placement_does_not_outlive_the_choice_it_describes() {
        let job = JobId("j1".into());
        let mut ledger = Ledger::default();
        place(&mut ledger, &job);
        ledger.hold(job.clone(), 1, "lan-a".into());
        assert!(ledger.placement(&job).is_some());
        ledger.hold(job.clone(), 1, "lan-b".into());
        assert!(ledger.placement(&job).is_none());
        place(&mut ledger, &job);
        ledger.begin(job.clone(), 2);
        assert!(ledger.placement(&job).is_none());
    }
}

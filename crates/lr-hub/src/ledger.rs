use lr_core::JobId;
use std::collections::BTreeMap;

#[derive(Debug)]
struct Claim {
    gen: u64,
    broker: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Ledger {
    claims: BTreeMap<JobId, Claim>,
}

impl Ledger {
    pub(crate) fn begin(&mut self, job: JobId, gen: u64) {
        self.claims.insert(job, Claim { gen, broker: None });
    }

    pub(crate) fn claim(&mut self, job: &JobId, gen: u64, broker: String) {
        if let Some(c) = self.claims.get_mut(job).filter(|c| c.gen == gen) {
            c.broker = Some(broker);
        }
    }

    pub(crate) fn release(&mut self, job: &JobId, gen: u64) {
        if let Some(c) = self.claims.get_mut(job).filter(|c| c.gen == gen) {
            c.broker = None;
        }
    }

    pub(crate) fn hold(&mut self, job: JobId, gen: u64, broker: String) {
        let broker = Some(broker);
        self.claims.insert(job, Claim { gen, broker });
    }

    pub(crate) fn forget(&mut self, job: &JobId) {
        self.claims.remove(job);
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

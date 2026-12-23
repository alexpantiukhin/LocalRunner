//! Which orders this hub has placed with which broker, so that a broker's load can be counted
//! before the broker reports the orders itself.

use lr_core::JobId;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub(crate) struct Ledger {
    placed: BTreeMap<JobId, String>,
}

impl Ledger {
    pub(crate) fn claim(&mut self, job: JobId, broker: String) {
        self.placed.insert(job, broker);
    }

    pub(crate) fn release(&mut self, job: &JobId) {
        self.placed.remove(job);
    }

    pub(crate) fn unreported(&self, broker: &str, own_running: &[JobId]) -> u32 {
        let count = self
            .placed
            .iter()
            .filter(|(job, at)| at.as_str() == broker && !own_running.contains(job))
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

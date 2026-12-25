use crate::agent::Shared;
use lr_abstractions::LoadSample;
use lr_proto::WireLoad;

pub(crate) fn wire_load(sample: LoadSample, free_disk_mb: Option<u64>) -> WireLoad {
    WireLoad {
        free_mem_mb: sample.free_mem_mb,
        cpu_busy_percent: sample.cpu_busy_percent.min(100),
        cpu_cores: sample.cpu_cores,
        free_disk_mb,
    }
}

impl Shared {
    /// The load of this machine for the next heartbeat. The figure covers the whole machine,
    /// jobs of localrunner included: the broker takes its own reservations out, so nothing is
    /// counted twice. When the load cannot be read while a disk floor is advertised, the last
    /// reading, or one that holds nothing back, carries the free disk; `None` without a floor.
    pub(crate) fn machine_load(&self) -> Option<WireLoad> {
        let root = self.deps.settings.get().job_root.clone();
        let free = self.deps.disk.free_mb(&root);
        let free = free.into_iter().chain(self.caches().short_free_mb()).min();
        let sample = match self.deps.load.as_ref().and_then(|l| l.sample()) {
            Some(sample) => {
                self.state().last_sample = Some(sample);
                sample
            }
            None => {
                self.disk_floor().zip(free)?;
                self.state().last_sample.unwrap_or(LoadSample {
                    free_mem_mb: u64::MAX,
                    cpu_busy_percent: 0,
                    cpu_cores: 0,
                })
            }
        };
        Some(wire_load(sample, free))
    }
}

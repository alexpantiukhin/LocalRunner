//! How long a job was at its CPU quota.

use serde::{Deserialize, Serialize};

/// The time a job was at its CPU quota: counted by the kernel on Linux, estimated from the CPU
/// time used on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CpuHeld {
    /// Time at the quota, in milliseconds.
    pub held_ms: u64,
    /// Time the steps of the job ran, in milliseconds.
    pub run_ms: u64,
    /// The quota, in logical cores.
    pub cores: f32,
}

impl Eq for CpuHeld {}

impl CpuHeld {
    /// Whether the time is worth reporting: at least one second and 5% of the run.
    pub fn noticeable(&self) -> bool {
        self.held_ms >= 1_000 && self.held_ms.saturating_mul(20) >= self.run_ms
    }

    /// The quota and the times, as `(6 cores) for 4.6 s of 12 s`.
    pub fn span(&self) -> String {
        let unit = if self.cores == 1.0 { "core" } else { "cores" };
        format!(
            "({} {unit}) for {} of {}",
            self.cores,
            seconds(self.held_ms),
            seconds(self.run_ms)
        )
    }

    /// The words for a finished job, true of a count and of an estimate:
    /// `at the CPU quota (6 cores) for 4.6 s of 12 s`.
    pub fn note(&self) -> String {
        format!("at the CPU quota {}", self.span())
    }
}

fn seconds(ms: u64) -> String {
    match (ms / 1_000, ms % 1_000 / 100) {
        (whole @ 0..=9, tenths @ 1..) => format!("{whole}.{tenths} s"),
        (whole, _) => format!("{whole} s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(held_ms: u64, run_ms: u64, cores: f32) -> CpuHeld {
        CpuHeld {
            held_ms,
            run_ms,
            cores,
        }
    }

    #[test]
    fn a_time_is_noticeable_from_one_second_and_five_percent_of_the_run() {
        assert!(held(1_000, 20_000, 6.0).noticeable());
        assert!(held(4_600, 12_000, 6.0).noticeable());
        assert!(!held(999, 1_000, 6.0).noticeable());
        assert!(!held(1_000, 20_001, 6.0).noticeable());
        assert!(!held(0, 0, 6.0).noticeable());
    }

    #[test]
    fn the_words_name_the_quota_and_the_times() {
        assert_eq!(
            held(4_690, 12_900, 6.0).span(),
            "(6 cores) for 4.6 s of 12 s"
        );
        assert_eq!(held(2_000, 9_050, 1.0).span(), "(1 core) for 2 s of 9 s");
        assert_eq!(
            held(75_000, 600_000, 1.5).note(),
            "at the CPU quota (1.5 cores) for 75 s of 600 s"
        );
    }
}

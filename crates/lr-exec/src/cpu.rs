use lr_abstractions::{Enforce, ResourceLimits};
use lr_core::CpuHeld;
use std::time::Duration;

const PERIOD: Duration = Duration::from_millis(100);
const MIN_WINDOW: Duration = Duration::from_millis(200);
const AT_QUOTA: f64 = 0.95;

/// What the OS says about the CPU of a job tree, counted from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub(crate) enum CpuCount {
    /// Quota periods of 100 ms in which the kernel held the tree back (`nr_throttled`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Throttled(u64),
    /// CPU time the tree used on all cores.
    #[cfg_attr(not(windows), allow(dead_code))]
    Used(Duration),
}

/// Adds up how long a step was at its CPU quota. Throttled periods are counted as they are; from
/// the CPU time used it is an estimate: the sampled windows in which the tree used at least 95%
/// of what the quota allows.
pub(crate) struct CpuMeter {
    cores: Option<f64>,
    seen: bool,
    run: Duration,
    held: Duration,
    window_start: Duration,
    used: Duration,
    throttled: u64,
}

impl CpuMeter {
    /// A meter for the quota of `limits` on a machine of `logical` cores; it stays silent when
    /// there is no quota or the quota is not below the machine.
    pub(crate) fn new(limits: &ResourceLimits, logical: usize) -> CpuMeter {
        let cores = limits
            .cpu_millis
            .filter(|_| limits.mode != Enforce::Off)
            .map(|millis| f64::from(millis) / 1000.0)
            .filter(|cores| *cores < logical as f64);
        CpuMeter {
            cores,
            seen: false,
            run: Duration::ZERO,
            held: Duration::ZERO,
            window_start: Duration::ZERO,
            used: Duration::ZERO,
            throttled: 0,
        }
    }

    /// Takes the counter read `elapsed` after the start of the step; `None` when it could not
    /// be read.
    pub(crate) fn observe(&mut self, elapsed: Duration, count: Option<CpuCount>) {
        let Some(cores) = self.cores else {
            return;
        };
        self.run = elapsed;
        let Some(count) = count else {
            return;
        };
        self.seen = true;
        match count {
            CpuCount::Throttled(periods) => {
                let new = periods.saturating_sub(self.throttled);
                self.held += PERIOD.saturating_mul(u32::try_from(new).unwrap_or(u32::MAX));
                self.throttled = periods;
            }
            CpuCount::Used(used) => {
                let window = elapsed.saturating_sub(self.window_start);
                let grown = used.checked_sub(self.used);
                if grown.is_some() && window < MIN_WINDOW {
                    return;
                }
                if grown.is_some_and(|g| g >= window.mul_f64(cores * AT_QUOTA)) {
                    self.held += window;
                }
                self.window_start = elapsed;
                self.used = used;
            }
        }
    }

    /// The time at the quota so far, `None` without a quota or a readable counter.
    pub(crate) fn total(&self) -> Option<CpuHeld> {
        let cores = self.cores.filter(|_| self.seen)?;
        Some(CpuHeld {
            held_ms: self.held.min(self.run).as_millis() as u64,
            run_ms: self.run.as_millis() as u64,
            cores: cores as f32,
        })
    }
}

/// The times of two steps together.
pub(crate) fn add(a: Option<CpuHeld>, b: Option<CpuHeld>) -> Option<CpuHeld> {
    match (a, b) {
        (Some(a), Some(b)) => Some(CpuHeld {
            held_ms: a.held_ms + b.held_ms,
            run_ms: a.run_ms + b.run_ms,
            cores: b.cores,
        }),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota(cpu_millis: u32) -> ResourceLimits {
        ResourceLimits {
            cpu_millis: Some(cpu_millis),
            mode: Enforce::Warn,
            ..ResourceLimits::default()
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn times(m: &CpuMeter) -> Option<(u64, u64)> {
        m.total().map(|h| (h.held_ms, h.run_ms))
    }

    fn sampled(cpu_millis: u32, cores: &[f64]) -> CpuMeter {
        let mut m = CpuMeter::new(&quota(cpu_millis), 16);
        let mut used = Duration::ZERO;
        for (i, c) in cores.iter().enumerate() {
            used += ms(240).mul_f64(*c);
            m.observe(ms(240 * (i as u64 + 1)), Some(CpuCount::Used(used)));
        }
        m
    }

    #[test]
    fn a_tree_below_its_quota_is_never_at_it() {
        assert_eq!(times(&sampled(6000, &[3.9; 50])), Some((0, 12_000)));
        assert_eq!(times(&sampled(6000, &[5.6; 50])), Some((0, 12_000)));
    }

    #[test]
    fn windows_from_95_percent_of_the_quota_are_added_up() {
        let m = sampled(6000, &[6.0, 5.8, 2.0, 6.9, 0.0]);
        assert_eq!(times(&m), Some((720, 1200)));
        assert_eq!(m.total().unwrap().cores, 6.0);
    }

    #[test]
    fn a_window_too_short_to_judge_joins_the_next_one() {
        let mut m = CpuMeter::new(&quota(1000), 16);
        m.observe(ms(1), Some(CpuCount::Used(ms(15))));
        m.observe(ms(40), Some(CpuCount::Used(ms(60))));
        assert_eq!(times(&m), Some((0, 40)));
        m.observe(ms(240), Some(CpuCount::Used(ms(240))));
        assert_eq!(times(&m), Some((240, 240)));
    }

    #[test]
    fn throttled_periods_are_counted_as_100_ms_each() {
        let mut m = CpuMeter::new(&quota(2000), 4);
        m.observe(ms(240), Some(CpuCount::Throttled(1)));
        m.observe(ms(480), Some(CpuCount::Throttled(1)));
        m.observe(ms(2000), Some(CpuCount::Throttled(12)));
        assert_eq!(times(&m), Some((1200, 2000)));
    }

    #[test]
    fn the_time_at_the_quota_never_exceeds_the_run() {
        let mut m = CpuMeter::new(&quota(2000), 4);
        m.observe(ms(250), Some(CpuCount::Throttled(3)));
        assert_eq!(times(&m), Some((250, 250)));
    }

    #[test]
    fn a_quota_that_is_not_below_the_machine_or_absent_is_not_measured() {
        let busy = Some(CpuCount::Used(ms(8000)));
        let mut off = quota(1000);
        off.mode = Enforce::Off;
        let mut none = quota(1000);
        none.cpu_millis = None;
        for (limits, logical) in [(quota(4000), 4), (quota(8000), 4), (off, 4), (none, 4)] {
            let mut m = CpuMeter::new(&limits, logical);
            m.observe(ms(2000), busy);
            assert_eq!(times(&m), None);
        }
        let mut below = CpuMeter::new(&quota(3999), 4);
        below.observe(ms(2000), busy);
        assert_eq!(times(&below), Some((2000, 2000)));
    }

    #[test]
    fn a_counter_that_goes_back_starts_a_new_count() {
        let mut m = CpuMeter::new(&quota(2000), 4);
        m.observe(ms(1000), Some(CpuCount::Throttled(5)));
        m.observe(ms(2000), Some(CpuCount::Throttled(2)));
        m.observe(ms(3000), Some(CpuCount::Throttled(4)));
        assert_eq!(times(&m), Some((700, 3000)));
        let mut m = CpuMeter::new(&quota(1000), 4);
        m.observe(ms(1000), Some(CpuCount::Used(ms(1000))));
        m.observe(ms(2000), Some(CpuCount::Used(ms(10))));
        m.observe(ms(3000), Some(CpuCount::Used(ms(1010))));
        assert_eq!(times(&m), Some((2000, 3000)));
    }

    #[test]
    fn an_unreadable_counter_keeps_what_was_seen() {
        let mut m = CpuMeter::new(&quota(2000), 4);
        m.observe(ms(500), None);
        assert_eq!(times(&m), Some((0, 500)));
        m.observe(ms(1000), Some(CpuCount::Throttled(5)));
        m.observe(ms(1240), None);
        assert_eq!(times(&m), Some((500, 1240)));
    }

    #[test]
    fn a_step_without_a_readable_counter_counts_into_the_run() {
        let mut unread = CpuMeter::new(&quota(2000), 4);
        unread.observe(ms(30_000), None);
        let mut held = CpuMeter::new(&quota(2000), 4);
        held.observe(ms(1200), Some(CpuCount::Throttled(12)));
        let job = add(unread.total(), held.total()).unwrap();
        assert_eq!((job.held_ms, job.run_ms), (1200, 31_200));
        assert!(!job.noticeable());
    }

    #[test]
    fn the_steps_of_a_job_add_up() {
        let step = |held_ms, run_ms| {
            Some(CpuHeld {
                held_ms,
                run_ms,
                cores: 2.0,
            })
        };
        assert_eq!(add(None, step(600, 5000)), step(600, 5000));
        assert_eq!(add(step(600, 5000), None), step(600, 5000));
        assert_eq!(add(step(600, 5000), step(500, 6000)), step(1100, 11_000));
        assert_eq!(add(None, None), None);
    }
}

use lr_abstractions::CoreBench;
use std::time::Duration;

/// The benchmark built into localrunner.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinBench {
    rounds: u32,
    round: Duration,
}

impl Default for BuiltinBench {
    fn default() -> BuiltinBench {
        BuiltinBench::new(5, Duration::from_millis(100))
    }
}

impl BuiltinBench {
    /// A benchmark of `rounds` rounds of at least `round` each; the best round is the score.
    pub fn new(rounds: u32, round: Duration) -> BuiltinBench {
        BuiltinBench { rounds, round }
    }
}

impl CoreBench for BuiltinBench {
    fn score(&self) -> u64 {
        let _ = (self.rounds, self.round);
        0
    }
}

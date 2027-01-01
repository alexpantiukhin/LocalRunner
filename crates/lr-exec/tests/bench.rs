use lr_abstractions::CoreBench;
use lr_exec::BuiltinBench;
use std::time::Duration;

#[test]
fn the_benchmark_gives_a_score_above_zero() {
    assert!(BuiltinBench::new(2, Duration::ZERO).score() > 0);
}

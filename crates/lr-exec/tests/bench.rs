use lr_abstractions::CoreBench;
use lr_exec::BuiltinBench;
use std::time::Duration;

#[tokio::test]
async fn the_benchmark_gives_a_score_above_zero() {
    assert!(BuiltinBench::new(2, Duration::ZERO).score().await > 1);
}

use crate::CoreBench;
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A benchmark that answers a fixed score and counts how often it was asked.
#[derive(Debug, Clone)]
pub struct FixedBench {
    score: u64,
    calls: Arc<AtomicUsize>,
}

impl FixedBench {
    /// A benchmark that scores `score`.
    pub fn new(score: u64) -> FixedBench {
        FixedBench {
            score,
            calls: Arc::default(),
        }
    }

    /// How often [`CoreBench::score`] was called on this one or a clone of it.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CoreBench for FixedBench {
    async fn score(&self) -> u64 {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.score
    }
}

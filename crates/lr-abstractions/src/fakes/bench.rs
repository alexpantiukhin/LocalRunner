use crate::CoreBench;
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// A benchmark that answers a fixed score and counts how often it was asked.
#[derive(Debug, Clone)]
pub struct FixedBench {
    score: u64,
    calls: Arc<AtomicUsize>,
    gates: Arc<Mutex<VecDeque<oneshot::Receiver<u64>>>>,
}

impl FixedBench {
    /// A benchmark that scores `score`.
    pub fn new(score: u64) -> FixedBench {
        FixedBench {
            score,
            calls: Arc::default(),
            gates: Arc::default(),
        }
    }

    /// Holds the next call of [`CoreBench::score`] that no earlier hold took until the
    /// returned sender gives its score.
    pub fn hold(&self) -> oneshot::Sender<u64> {
        let (give, gate) = oneshot::channel();
        self.gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(gate);
        give
    }

    /// How often [`CoreBench::score`] was called on this one or a clone of it.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CoreBench for FixedBench {
    async fn score(&self) -> u64 {
        let gate = self
            .gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        self.calls.fetch_add(1, Ordering::SeqCst);
        match gate {
            Some(gate) => gate.await.unwrap_or(self.score),
            None => self.score,
        }
    }
}

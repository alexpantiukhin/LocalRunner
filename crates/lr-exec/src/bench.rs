use async_trait::async_trait;
use lr_abstractions::CoreBench;
use std::hint::black_box;
use std::time::{Duration, Instant};

const TEXT: usize = 32 * 1024;
const SLOTS: usize = 1 << 13;
const NODES: u32 = 1 << 19;
const STEPS: usize = 4096;

/// The benchmark built into localrunner: one thread, no disk and no other program. Its work is
/// that of a compiler: hashing words into a table, searching a text for repeats and walking
/// pointers through memory.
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

    fn measure(self) -> u64 {
        let mut work = Work::new();
        let mut best = 1;
        for _ in 0..self.rounds {
            let started = Instant::now();
            let mut units: u64 = 0;
            loop {
                black_box(work.unit());
                units += 1;
                if started.elapsed() >= self.round {
                    break;
                }
            }
            let took = started.elapsed().as_nanos().max(1);
            let rate = u128::from(units) * 1_000_000_000_000 / took;
            best = best.max(u64::try_from(rate).unwrap_or(u64::MAX));
        }
        best
    }
}

#[async_trait]
impl CoreBench for BuiltinBench {
    async fn score(&self) -> u64 {
        let bench = *self;
        tokio::task::spawn_blocking(move || bench.measure())
            .await
            .unwrap_or(1)
    }
}

struct Work {
    text: Vec<u8>,
    symbols: Vec<u64>,
    heads: Vec<u32>,
    next: Vec<u32>,
    at: u32,
}

fn random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

impl Work {
    fn new() -> Work {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let words: Vec<Vec<u8>> = (0..512)
            .map(|_| {
                let length = 2 + random(&mut seed) % 9;
                (0..length)
                    .map(|_| b'a' + (random(&mut seed) % 26) as u8)
                    .collect()
            })
            .collect();
        let mut text = Vec::with_capacity(TEXT + 16);
        while text.len() < TEXT {
            text.extend_from_slice(&words[random(&mut seed) as usize % words.len()]);
            text.push(b' ');
        }
        let mut next: Vec<u32> = (0..NODES).collect();
        for i in (1..next.len()).rev() {
            next.swap(i, random(&mut seed) as usize % i);
        }
        Work {
            text,
            symbols: vec![0; SLOTS],
            heads: vec![0; SLOTS],
            next,
            at: 0,
        }
    }

    fn unit(&mut self) -> u64 {
        self.intern()
            .wrapping_add(self.repeats())
            .wrapping_add(self.walk())
    }

    fn intern(&mut self) -> u64 {
        self.symbols.fill(0);
        let mut probes = 0;
        for word in self.text.split(|b| *b == b' ') {
            let hash = word.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
            }) | 1;
            let mut slot = hash as usize % SLOTS;
            while self.symbols[slot] != 0 && self.symbols[slot] != hash {
                slot = (slot + 1) % SLOTS;
                probes += 1;
            }
            self.symbols[slot] = hash;
        }
        probes
    }

    fn repeats(&mut self) -> u64 {
        self.heads.fill(0);
        let text = &self.text;
        let mut matched = 0;
        let mut at = 0;
        while at + 4 <= text.len() {
            let four = u32::from_le_bytes([text[at], text[at + 1], text[at + 2], text[at + 3]]);
            let slot = (four.wrapping_mul(0x9e37_79b1) >> 19) as usize % SLOTS;
            let before = self.heads[slot] as usize;
            self.heads[slot] = at as u32;
            let length = text[before..]
                .iter()
                .zip(&text[at..])
                .take_while(|(a, b)| a == b)
                .count();
            if before < at && length >= 4 {
                matched += length as u64;
                at += length;
            } else {
                at += 1;
            }
        }
        matched
    }

    fn walk(&mut self) -> u64 {
        let mut sum = 0;
        for _ in 0..STEPS {
            self.at = self.next[self.at as usize];
            sum += u64::from(self.at);
        }
        sum
    }
}

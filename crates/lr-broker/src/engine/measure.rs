//! A measurement of one core of every runner, asked by a hub: the broker passes it on and
//! answers once every runner that can measure has, or the wait has passed.

use super::conn::ConnId;
use super::Engine;
use lr_core::Timestamp;
use lr_proto::{BrokerToHub, BrokerToRunner, MeasuredRunner, ReadAnswer, ReadReply};
use std::collections::BTreeSet;

/// How long a runner has to answer; shorter than the wait of the hub for the reply.
const MEASURE_WAIT_S: u64 = 20;

pub(crate) struct Measure {
    conn: ConnId,
    req: u64,
    waiting: BTreeSet<String>,
    runners: Vec<MeasuredRunner>,
    busy: bool,
    until: Timestamp,
}

impl Engine {
    pub(crate) fn measure(&mut self, conn: ConnId, req: u64) {
        let runners = self
            .runners
            .keys()
            .map(|name| MeasuredRunner {
                name: name.clone(),
                score: None,
                bench: None,
            })
            .collect();
        let asked: Vec<(String, ConnId)> = self
            .runners
            .iter()
            .filter(|(_, slot)| slot.wire.bench.is_some())
            .filter_map(|(name, slot)| Some((name.clone(), slot.conn?)))
            .collect();
        for (_, to) in &asked {
            self.send(*to, &BrokerToRunner::Measure);
        }
        self.measures.push(Measure {
            conn,
            req,
            waiting: asked.into_iter().map(|(name, _)| name).collect(),
            runners,
            busy: !self.active.is_empty() || !self.slot_holders.is_empty(),
            until: self.now().plus_secs(MEASURE_WAIT_S),
        });
    }

    pub(crate) fn measured(&mut self, name: &str, score: u64, bench: u16) {
        for measure in &mut self.measures {
            if !measure.waiting.remove(name) {
                continue;
            }
            if let Some(runner) = measure.runners.iter_mut().find(|r| r.name == name) {
                runner.score = Some(score);
                runner.bench = Some(bench);
            }
        }
    }

    /// Answers the measurements that wait for nobody connected or whose wait has passed.
    pub(crate) fn answer_measures(&mut self) {
        if self.measures.is_empty() {
            return;
        }
        let now = self.now();
        let mut pending = std::mem::take(&mut self.measures);
        pending.retain_mut(|m| {
            m.waiting
                .retain(|name| self.runners.get(name).is_some_and(|s| s.conn.is_some()));
            if !m.waiting.is_empty() && now < m.until {
                return true;
            }
            let reply = ReadReply::Speeds {
                runners: std::mem::take(&mut m.runners),
                busy: m.busy,
            };
            let answer = BrokerToHub::ReadReply(ReadAnswer { req: m.req, reply });
            self.answer(m.conn, &answer);
            false
        });
        self.measures = pending;
    }
}

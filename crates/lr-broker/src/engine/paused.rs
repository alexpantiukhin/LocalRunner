//! The registered unmanaged runners that must not take new work: while a slot is held, a job one of
//! them takes would only wait for the pool. The broker tells the set to local clients that ask for
//! it; how a runner is kept from taking work is theirs to know.

use super::conn::ConnId;
use super::slot::kind_of;
use super::Engine;
use lr_proto::{BrokerToHub, Freezing, PausedRunner, PausedRunners};

impl Engine {
    fn paused_runners(&self) -> Vec<PausedRunner> {
        if !self.reserves.keys().any(|name| self.is_slot_row(name)) {
            return Vec::new();
        }
        self.unmanaged
            .values()
            .filter(|row| !self.is_slot_row(&row.name) && !self.slot_waits.contains_key(&row.name))
            .filter_map(|row| {
                Some(PausedRunner {
                    name: row.name.clone(),
                    kind: kind_of(&row.kind),
                    dir: row.dir.clone()?,
                })
            })
            .collect()
    }

    /// Tells `conn` the set now and on every change until it closes.
    pub(crate) fn watch_paused(&mut self, conn: ConnId) {
        let runners = self.paused_runners();
        self.pause_watchers.insert(conn, runners.clone());
        self.send(conn, &BrokerToHub::Paused(PausedRunners { runners, freezable: Vec::new() }));
    }

    /// Takes what the client of `conn` says it can freeze.
    pub(crate) fn freezing(&mut self, _conn: ConnId, _report: Freezing) {}

    /// Tells the watchers whose set is no longer the one they were told.
    pub(crate) fn tell_paused(&mut self) {
        if self.pause_watchers.is_empty() {
            return;
        }
        let runners = self.paused_runners();
        let behind: Vec<ConnId> = self
            .pause_watchers
            .iter()
            .filter(|(_, told)| **told != runners)
            .map(|(conn, _)| *conn)
            .collect();
        for conn in behind {
            self.pause_watchers.insert(conn, runners.clone());
            let runners = runners.clone();
            self.send(conn, &BrokerToHub::Paused(PausedRunners { runners, freezable: Vec::new() }));
        }
    }
}

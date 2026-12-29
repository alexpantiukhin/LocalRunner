//! The registered unmanaged runners that must not take new work: while a slot is held, a job one of
//! them takes would only wait for the pool. The broker tells the set to local clients that ask for
//! it; how a runner is kept from taking work is theirs to know, and they say what they can freeze
//! and what is frozen.

use super::conn::ConnId;
use super::slot::kind_of;
use super::Engine;
use lr_abstractions::{Level, UnmanagedRow};
use lr_proto::{
    BrokerToHub, Freezable, FreezeMode, FreezeState, Freezing, PausedRunner, PausedRunners,
};
use std::collections::BTreeMap;

/// A local client that keeps runners from taking work.
#[derive(Default)]
pub(crate) struct PauseWatcher {
    told: PausedRunners,
    freezes: Option<Vec<Freezable>>,
}

pub(super) fn mode_text(mode: FreezeMode) -> &'static str {
    match mode {
        FreezeMode::Off => "off",
        FreezeMode::Container => "container",
        FreezeMode::On | FreezeMode::Unknown => "on",
    }
}

fn may_freeze(row: &UnmanagedRow) -> bool {
    row.freeze == mode_text(FreezeMode::On)
}

fn listed(row: &UnmanagedRow) -> Option<PausedRunner> {
    Some(PausedRunner {
        name: row.name.clone(),
        kind: kind_of(&row.kind),
        dir: row.dir.clone()?,
    })
}

impl Engine {
    fn paused_runners(&self) -> PausedRunners {
        let freezable = || self.unmanaged.values().filter(|row| may_freeze(row));
        let held = self.reserves.keys().any(|name| self.is_slot_row(name));
        PausedRunners {
            runners: freezable()
                .filter(|row| {
                    held && !self.is_slot_row(&row.name) && !self.slot_waits.contains_key(&row.name)
                })
                .filter_map(listed)
                .collect(),
            freezable: freezable().filter_map(listed).collect(),
        }
    }

    /// Tells `conn` the set now and on every change until it closes.
    pub(crate) fn watch_paused(&mut self, conn: ConnId) {
        let told = self.paused_runners();
        self.send(conn, &BrokerToHub::Paused(told.clone()));
        self.pause_watchers.entry(conn).or_default().told = told;
    }

    /// Tells the watchers whose set is no longer the one they were told.
    pub(crate) fn tell_paused(&mut self) {
        if self.pause_watchers.is_empty() {
            return;
        }
        let set = self.paused_runners();
        let behind: Vec<ConnId> = self
            .pause_watchers
            .iter()
            .filter(|(_, watcher)| watcher.told != set)
            .map(|(conn, _)| *conn)
            .collect();
        for conn in behind {
            self.pause_watchers.entry(conn).or_default().told = set.clone();
            self.send(conn, &BrokerToHub::Paused(set.clone()));
        }
    }

    /// Takes what the client of `conn` says it can freeze.
    pub(crate) fn freezing(&mut self, conn: ConnId, report: Freezing) {
        let before = self.freeze_states();
        for runner in &report.runners {
            self.left_frozen.remove(&runner.name);
        }
        if let Some(watcher) = self.pause_watchers.get_mut(&conn) {
            watcher.freezes = Some(report.runners);
        }
        self.tell_freeze_changes(&before);
    }

    /// Forgets the watcher of `conn`; what it had frozen may stay so without it.
    pub(crate) fn watcher_gone(&mut self, conn: ConnId) {
        let before = self.freeze_states();
        let Some(watcher) = self.pause_watchers.remove(&conn) else {
            return;
        };
        let left: Vec<String> = watcher
            .freezes
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.frozen && self.unmanaged.contains_key(&r.name))
            .map(|r| r.name)
            .collect();
        if !left.is_empty() {
            self.diag(
                Level::Warn,
                "a client that froze runners went away before it let them run again",
                &[("runners", &left.join(", "))],
            );
        }
        self.left_frozen.extend(left);
        self.tell_freeze_changes(&before);
    }

    fn freeze_states(&self) -> BTreeMap<String, FreezeState> {
        self.unmanaged
            .values()
            .map(|row| (row.name.clone(), self.freeze_state(row)))
            .collect()
    }

    fn tell_freeze_changes(&self, before: &BTreeMap<String, FreezeState>) {
        for (name, state) in self.freeze_states() {
            if before.get(&name) != Some(&state) {
                self.unmanaged_changed(&name);
            }
        }
    }

    /// How the runner of `row` is kept from taking new work now.
    pub(crate) fn freeze_state(&self, row: &UnmanagedRow) -> FreezeState {
        if row.freeze == mode_text(FreezeMode::Container) {
            return FreezeState::Container;
        }
        if !may_freeze(row) {
            return FreezeState::Off;
        }
        if row.dir.is_none() {
            return FreezeState::NoDirectory;
        }
        let mut helpers = self
            .pause_watchers
            .values()
            .filter_map(|watcher| watcher.freezes.as_ref())
            .peekable();
        let helped = helpers.peek().is_some();
        let said: Vec<bool> = helpers
            .flatten()
            .filter(|r| r.name == row.name)
            .map(|r| r.frozen)
            .collect();
        if said.contains(&true) {
            FreezeState::Frozen
        } else if !said.is_empty() {
            FreezeState::Ready
        } else if self.left_frozen.contains(&row.name) {
            FreezeState::LeftFrozen
        } else if helped {
            FreezeState::NotFound
        } else {
            FreezeState::NoHelper
        }
    }
}

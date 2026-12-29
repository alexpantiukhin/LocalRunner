use crate::decide::unless_stopped;
use crate::engine::{Due, Engine, Event, MAX_ASKED_BACK, MOVE_CHECK_S, MOVE_PAUSE_S};
use crate::select::MoveLook;
use crate::track::Stage;
use crate::turns::Turn;
use lr_abstractions::{Frame, Level};
use lr_core::{JobId, Timestamp};
use lr_proto::{HubToBroker, Withdraw};
use std::collections::VecDeque;

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Asking,
    Returning {
        job: JobId,
        until: Timestamp,
    },
}

/// The waiting orders to look at, one at a time: while one is on its way to another broker, the
/// next is not asked back for the same free runner.
#[derive(Default)]
pub(crate) struct Moves {
    queue: VecDeque<JobId>,
    step: Step,
}

impl Engine {
    fn movable(&self, job: &JobId, now: Timestamp) -> bool {
        self.tracks.get(job).is_some_and(|t| {
            t.stage == Stage::Accepted
                && !t.cancelled
                && t.spec.is_some()
                && !t.local_only()
                && t.moved_until.is_none_or(|at| at <= now)
                && t.move_declined.as_deref() != t.order.broker.as_deref()
                && t.order
                    .broker
                    .as_ref()
                    .and_then(|b| self.links.get(b))
                    .is_some_and(|l| l.out.is_some())
        })
    }

    /// Looks for waiting orders that another broker would start now: asks the allowed brokers
    /// about each and gives the order back from the one that holds it (spec 3.1). An order asked
    /// back and not placed again within [`MOVE_CHECK_S`] no longer holds up the others.
    pub(crate) fn check_moves(&mut self, now: Timestamp) {
        let found: Vec<JobId> = self
            .tracks
            .keys()
            .filter(|j| !self.moves.queue.contains(j) && self.movable(j, now))
            .cloned()
            .collect();
        self.moves.queue.extend(found);
        let free = match &self.moves.step {
            Step::Idle => true,
            Step::Asking => false,
            Step::Returning { until, .. } => *until <= now,
        };
        if free {
            self.next_move();
        }
    }

    fn next_move(&mut self) {
        self.moves.step = Step::Idle;
        let now = self.now();
        while let Some(job) = self.moves.queue.pop_front() {
            if self.movable(&job, now) {
                self.moves.step = Step::Asking;
                return self.await_turn(Due::Move { job }, 0);
            }
        }
    }

    /// The order asked back got its new broker, or stays where it is: the next one may move.
    pub(crate) fn move_ended(&mut self, job: &JobId) {
        if matches!(&self.moves.step, Step::Returning { job: moving, .. } if moving == job) {
            self.next_move();
        }
    }

    pub(crate) fn ask_move(&mut self, job: JobId, turn: Turn) {
        let now = self.now();
        if !self.movable(&job, now) {
            return self.next_move();
        }
        let Some(track) = self.tracks.get_mut(&job) else {
            return self.next_move();
        };
        let (Some(spec), Some(from)) = (track.spec.clone(), track.order.broker.clone()) else {
            return self.next_move();
        };
        track.moved_until = Some(now.plus_secs(MOVE_CHECK_S));
        track.expire_exclusions(now);
        let gen = track.gen;
        let excluded = track.excluded.clone();
        let choice = self.choice(job.clone(), None, spec, &excluded);
        let refused: Vec<String> = excluded
            .keys()
            .filter(|b| **b != from)
            .map(|b| format!("{b}: refused the order before"))
            .collect();
        let tx = self.tx.clone();
        let stopped = self.asks_now(&job);
        tokio::spawn(async move {
            let found = match unless_stopped(stopped, choice.move_target(&from)).await {
                Some(MoveLook::Stays(why)) if !refused.is_empty() => {
                    let lines: Vec<String> = why.into_iter().chain(refused).collect();
                    MoveLook::Stays(Some(lines.join("; ")))
                }
                Some(found) => found,
                None => MoveLook::Unknown,
            };
            let _ = tx
                .send(Event::MoveTarget {
                    job,
                    gen,
                    from,
                    found,
                    turn,
                })
                .await;
        });
    }

    pub(crate) fn on_move_target(&mut self, job: &JobId, gen: u64, from: &str, found: MoveLook) {
        let until = self.now().plus_secs(MOVE_CHECK_S);
        let current = self
            .tracks
            .get(job)
            .is_some_and(|t| t.gen == gen && t.order.broker.as_deref() == Some(from));
        let asked = match found {
            MoveLook::To(target) => {
                if current {
                    self.s.ledger().not_moved(job, None);
                }
                self.ask_back(job, gen, from, &target)
            }
            MoveLook::Stays(why) => {
                if current {
                    self.s
                        .ledger()
                        .not_moved(job, why.map(|why| (from.to_string(), why)));
                }
                false
            }
            MoveLook::Unknown => {
                if current {
                    self.s.ledger().not_moved(job, None);
                }
                false
            }
        };
        if asked {
            let job = job.clone();
            self.moves.step = Step::Returning { job, until };
        } else {
            self.next_move();
        }
    }

    fn ask_back(&mut self, job: &JobId, gen: u64, from: &str, target: &str) -> bool {
        let now = self.now();
        let Some(track) = self.tracks.get_mut(job) else {
            return false;
        };
        if track.gen != gen
            || track.stage != Stage::Accepted
            || track.cancelled
            || track.order.broker.as_deref() != Some(from)
        {
            return false;
        }
        let Some(out) = self.links.get(from).and_then(|l| l.out.clone()) else {
            return false;
        };
        let msg = HubToBroker::Withdraw(Withdraw { job: job.clone() });
        if !Frame::json(&msg).is_ok_and(|f| out.try_send(f).is_ok()) {
            return false;
        }
        track.moved_until = Some(now.plus_secs(MOVE_PAUSE_S));
        track.asked_back += 1;
        if track.asked_back >= MAX_ASKED_BACK {
            track.move_declined = Some(from.to_string());
            let why = format!(
                "{from} did not give it back after {MAX_ASKED_BACK} requests, so it is not asked again"
            );
            self.s
                .ledger()
                .not_moved(job, Some((from.to_string(), why)));
        }
        self.s.diag(
            Level::Info,
            "a waiting order is asked back to start at another broker",
            &[("job", &job.0), ("from", from), ("target", target)],
        );
        true
    }
}

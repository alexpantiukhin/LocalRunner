//! Follows the broker's set of runners that must not take new work and keeps their listeners frozen
//! for as long as the connection to the broker lasts.

use super::freezer::{Event, Freezer, Round};
use crate::broker_local::BrokerLink;
use lr_abstractions::Clock;
use lr_proto::{
    BrokerToHub, Freezable, Freezing, HubToBroker, PausedRunner, UnmanagedKind,
    HEARTBEAT_INTERVAL_S, MISSED_HEARTBEATS_OFFLINE,
};
use std::future::Future;
use std::time::Duration;

/// How often the processes are looked at again while a runner is paused or while the listener of
/// one that may be frozen is not found: a listener that started, restarted or updated itself is a
/// new process.
pub const RESCAN: Duration = Duration::from_secs(5);
/// The same while no runner is paused and every listener is found.
pub const IDLE_RESCAN: Duration = Duration::from_secs(60);
/// How long the broker may take to answer the request for its set.
pub const ANSWER_WAIT: Duration = Duration::from_secs(10);

const SILENCE_S: u64 = HEARTBEAT_INTERVAL_S * MISSED_HEARTBEATS_OFFLINE as u64;

/// Why [`watch`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// `stop` was reached.
    Stopped,
    /// The connection was lost or the broker fell silent; the reason.
    Lost(String),
    /// The broker refused; its message.
    Refused(String),
    /// The broker does not know the request: it is older than this binary.
    Unsupported,
}

/// Asks the broker behind `link` for its set and applies every change of it to `freezer` until
/// `stop`, telling `report` what was done. Listeners are frozen one by one, and a newer set of the
/// broker comes before the rest of an older one. However it ends, every listener is let go before it
/// returns; one that could not be is still in [`Freezer::held`]. The broker is told which listeners
/// can be frozen and which are, on every change.
pub async fn watch(
    clock: &dyn Clock,
    link: &mut BrokerLink,
    freezer: &mut Freezer,
    report: &mut (dyn FnMut(Event) + Send),
    stop: impl Future<Output = ()>,
) -> Ended {
    let mut told = Told::default();
    let ended = follow(clock, link, freezer, report, stop, &mut told).await;
    freezer.resume_all().into_iter().for_each(report);
    if ended == Ended::Stopped {
        let _ = told.tell(link, freezer).await;
    }
    ended
}

/// What the broker was told about the listeners that can be frozen.
#[derive(Default)]
struct Told {
    freezable: Vec<PausedRunner>,
    last: Option<Vec<Freezable>>,
}

impl Told {
    fn uncovered(&self) -> bool {
        let looked_for = self
            .freezable
            .iter()
            .filter(|r| r.kind == UnmanagedKind::Actions)
            .count();
        self.last
            .as_ref()
            .is_some_and(|told| told.len() < looked_for)
    }

    async fn tell(&mut self, link: &mut BrokerLink, freezer: &Freezer) -> Result<(), String> {
        let runners = freezer.coverage(&self.freezable);
        if self.last.as_ref() == Some(&runners) {
            return Ok(());
        }
        self.last = Some(runners.clone());
        link.send(&HubToBroker::Freezing(Freezing { runners }))
            .await
    }
}

async fn follow(
    clock: &dyn Clock,
    link: &mut BrokerLink,
    freezer: &mut Freezer,
    report: &mut (dyn FnMut(Event) + Send),
    stop: impl Future<Output = ()>,
    told: &mut Told,
) -> Ended {
    if let Err(e) = link.send(&HubToBroker::WatchPaused).await {
        return Ended::Lost(e);
    }
    let mut stop = std::pin::pin!(stop);
    let mut paused: Option<Vec<PausedRunner>> = None;
    let answer_by = clock.now().plus_secs(ANSWER_WAIT.as_secs());
    let mut silent = clock.now().plus_secs(SILENCE_S);
    let mut beat = clock.now().plus_secs(HEARTBEAT_INTERVAL_S);
    let mut rescan = clock.now().plus_secs(RESCAN.as_secs());
    let mut round: Option<Round> = None;
    loop {
        let looking = paused.as_ref().is_some_and(|p| !p.is_empty()) || !freezer.held().is_empty();
        tokio::select! {
            biased;
            _ = &mut stop => return Ended::Stopped,
            message = link.recv() => {
                match message {
                    Ok(BrokerToHub::Paused(set)) => {
                        told.freezable = set.freezable;
                        paused = Some(set.runners);
                        round = Some(Round::default());
                    }
                    Ok(BrokerToHub::Error(e)) => return Ended::Refused(e.message),
                    Ok(_) => {}
                    Err(e) => return Ended::Lost(e),
                }
                silent = clock.now().plus_secs(SILENCE_S);
            }
            _ = clock.sleep_until(rescan), if (looking || !told.freezable.is_empty()) && round.is_none() => {
                round = Some(Round::default());
            }
            _ = clock.sleep_until(beat) => {
                beat = beat.plus_secs(HEARTBEAT_INTERVAL_S);
                if let Err(e) = link.send(&HubToBroker::Heartbeat).await {
                    return Ended::Lost(e);
                }
            }
            _ = clock.sleep_until(answer_by), if paused.is_none() => return Ended::Unsupported,
            _ = clock.sleep_until(silent) => {
                return Ended::Lost(format!("the broker was silent for {SILENCE_S} s"))
            }
            _ = tokio::task::yield_now(), if round.is_some() => {
                let set = paused.as_deref().unwrap_or_default();
                match round.as_mut().and_then(|round| freezer.step(set, round)) {
                    Some(events) => events.into_iter().for_each(&mut *report),
                    None => {
                        round = None;
                        if let Err(e) = told.tell(link, freezer).await {
                            return Ended::Lost(e);
                        }
                        let idle = set.is_empty() && freezer.held().is_empty();
                        let pause = if idle && !told.uncovered() { IDLE_RESCAN } else { RESCAN };
                        rescan = clock.now().plus_secs(pause.as_secs());
                    }
                }
            }
        }
    }
}

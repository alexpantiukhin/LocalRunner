//! Broker choice (spec 3.1): the order's zone boundary first, then the zone groups of the
//! order's preference (`[brokers]` with the matching `[[brokers.rule]]`), the brokers of a group
//! queried in parallel, the choice among suitable ones by its strategy.

use crate::engine::Shared;
use crate::ledger::{Ledger, Placement};
use crate::policy::{BrokerStrategy, BrokersPolicy, ZoneQuery};
use crate::rank::BrokerCandidate;
use crate::LOCAL_BROKER;
use lr_abstractions::Frame;
use lr_core::{satisfies, JobId, QueueEntry, Requirements, Zone};
use lr_proto::{
    BrokerLoad, BrokerToHub, CapabilitiesQuery, DryRunRunner, HubToBroker, OrderSpec, ReasonCode,
    RejectReason, RunnerCaps,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Whether the order may run only in the zones `local` and `shared`, which only the broker of
/// this machine serves: every other broker lies in `lan` or `remote` from the hub.
pub fn local_only(req: &Requirements) -> bool {
    req.zones
        .as_ref()
        .is_some_and(|z| z.iter().all(|z| *z <= Zone::Shared))
}

/// Zones an order may go to, nearest first: up to the farthest of its zones. The boundary is a hard invariant: no policy widens it.
pub fn allowed_zones(req: &Requirements) -> Vec<Zone> {
    let farthest = req
        .zones
        .as_ref()
        .and_then(|z| z.iter().max().copied())
        .unwrap_or(Zone::Remote);
    [Zone::Local, Zone::Shared, Zone::Lan, Zone::Remote]
        .into_iter()
        .filter(|z| *z <= farthest)
        .collect()
}

/// The zone a broker counts in: [`LOCAL_BROKER`] is local; any other broker is in the zone it
/// last reported, and remote while it never did, so an unknown zone never crosses a boundary.
pub fn broker_zone(name: &str, reported: Option<Zone>) -> Zone {
    if name == LOCAL_BROKER {
        return Zone::Local;
    }
    reported.unwrap_or(Zone::Remote)
}

/// Brokers ranked by `[brokers] order`: the named ones in that order, then the rest by name.
pub fn ranked(mut names: Vec<String>, order: &[String]) -> Vec<String> {
    names.sort_by_key(|n| {
        let pos = order.iter().position(|o| o == n).unwrap_or(usize::MAX);
        (pos, n.clone())
    });
    names
}

/// Online runners of a reply that satisfy the order, or the figures of why none does.
pub fn suitable(runners: &[RunnerCaps], req: &Requirements) -> Result<usize, String> {
    let mut count = 0;
    let mut why = Vec::new();
    for r in runners {
        if !r.online {
            why.push(format!("{}: not connected", r.name));
            continue;
        }
        match satisfies(&r.clone().into_capabilities(), req) {
            Ok(()) => count += 1,
            Err(m) => why.push(format!("{}: {m}", r.name)),
        }
    }
    if count > 0 {
        return Ok(count);
    }
    if why.is_empty() {
        why.push("no runners".into());
    }
    Err(why.join("; "))
}

/// Whether a known runner may take the order later: one that is offline and would suit it once
/// it is back, or one whose only gap is that it has not reported its secrets yet (the broker
/// takes such an order and it waits for the report).
pub fn fits_when_back(runners: &[RunnerCaps], req: &Requirements) -> bool {
    runners
        .iter()
        .any(|r| match satisfies(&r.clone().into_capabilities(), req) {
            Ok(()) => !r.online,
            Err(m) => m.awaits_secrets(),
        })
}

/// What became of one broker in a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// No reply within `query_timeout_s`, or not connected.
    Unavailable,
    /// The broker's runners, whether it would start the probed order now, and its load when the
    /// query asked for it.
    Runners(Vec<RunnerCaps>, Option<bool>, Option<BrokerLoad>),
    /// The broker would refuse the probed order at intake: the code and text it would send.
    Refused(ReasonCode, String),
}

/// Outcome of a broker choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Send the order to this broker.
    Chosen(String),
    /// No allowed broker answered: the order waits in the outbox with this reason.
    Wait(String),
    /// The order is refused with this code and text.
    Reject(ReasonCode, String),
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub(crate) name: String,
    pub(crate) zone: Zone,
    pub(crate) out: Option<mpsc::Sender<Frame>>,
}

#[derive(Clone, Copy)]
enum Fit {
    Now,
    Later,
    WhenBack,
}

pub(crate) struct Choice {
    pub(crate) job: Option<(JobId, u64)>,
    pub(crate) policy: BrokersPolicy,
    pub(crate) req: Requirements,
    pub(crate) entry: QueueEntry,
    pub(crate) probe: Option<Box<OrderSpec>>,
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) shared: Arc<Shared>,
}

enum Pass {
    Chosen(String),
    NoneSuitable(String),
    NoneAnswered,
    SomeUnavailable(Vec<String>),
    Refused(ReasonCode, String),
}

impl Choice {
    fn groups(&self) -> Vec<Vec<Candidate>> {
        let allowed = allowed_zones(&self.req);
        let within: Vec<&Candidate> = self
            .candidates
            .iter()
            .filter(|c| allowed.contains(&c.zone))
            .collect();
        let brokers: Vec<(String, Zone)> =
            within.iter().map(|c| (c.name.clone(), c.zone)).collect();
        self.shared
            .ranker
            .zone_groups(&self.policy, &self.entry, &brokers)
            .into_iter()
            .map(|g| {
                g.into_iter()
                    .filter_map(|n| within.iter().find(|c| c.name == n).map(|c| (*c).clone()))
                    .collect::<Vec<_>>()
            })
            .filter(|g| !g.is_empty())
            .collect()
    }

    fn tried_at(&self, broker: &str) -> Vec<String> {
        self.probe
            .as_ref()
            .and_then(|spec| spec.disk_retry.as_ref())
            .map_or_else(Vec::new, |r| r.tried_at(broker))
    }

    fn probe_for(&self, broker: &str) -> Option<Box<OrderSpec>> {
        let mut probe = self.probe.clone()?;
        if let Some(retry) = &mut probe.disk_retry {
            retry.avoid = retry.tried_at(broker);
        }
        Some(probe)
    }

    async fn query(&self, brokers: &[Candidate]) -> BTreeMap<String, Answer> {
        let s = &self.shared;
        let balanced = self.policy.preference(&self.entry).strategy == BrokerStrategy::Balanced;
        let load_window_s = balanced.then_some(self.policy.balance_window_s);
        let mut waits = Vec::new();
        let mut out = BTreeMap::new();
        for b in brokers {
            let Some(tx) = &b.out else {
                out.insert(b.name.clone(), Answer::Unavailable);
                continue;
            };
            let req = s.next_req();
            let rx = s.pending.register(req, &b.name);
            let sent = Frame::json(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
                req,
                probe: self.probe_for(&b.name),
                load_window_s,
            }))
            .ok()
            .is_some_and(|f| tx.try_send(f).is_ok());
            if sent {
                waits.push((b.name.clone(), req, rx));
            } else {
                s.pending.forget(req, &b.name);
                out.insert(b.name.clone(), Answer::Unavailable);
            }
        }
        let deadline = s.clock.now().plus_secs(self.policy.query_timeout_s);
        for (name, req, rx) in waits {
            let answer = tokio::select! {
                biased;
                r = rx => match r {
                    Ok(BrokerToHub::CapabilitiesReply(reply)) => match reply.refusal {
                        Some(r) => Answer::Refused(r.code, r.detail),
                        None => {
                            let tried = self.tried_at(&name);
                            let mut runners = reply.runners;
                            runners.retain(|r| !tried.contains(&r.name));
                            Answer::Runners(runners, reply.start_now, reply.load)
                        }
                    },
                    _ => Answer::Unavailable,
                },
                _ = s.clock.sleep_until(deadline) => Answer::Unavailable,
            };
            s.pending.forget(req, &name);
            out.insert(name, answer);
        }
        out
    }

    fn pick(
        &self,
        group: &[Candidate],
        answers: &BTreeMap<String, Answer>,
        fit: Fit,
    ) -> Option<String> {
        let first = self.first(&self.shared.ledger(), group, answers, fit)?;
        Some(first.0)
    }

    fn place(
        &self,
        group: &[Candidate],
        answers: &BTreeMap<String, Answer>,
        fit: Fit,
    ) -> Option<String> {
        let mut ledger = self.shared.ledger();
        let (name, ranked) = self.first(&ledger, group, answers, fit)?;
        if let Some((job, gen)) = &self.job {
            let rule = self.policy.preference(&self.entry).rule;
            let placement = Placement { rule, ranked };
            ledger.claim(job, *gen, name.clone(), placement);
        }
        Some(name)
    }

    fn first(
        &self,
        ledger: &Ledger,
        group: &[Candidate],
        answers: &BTreeMap<String, Answer>,
        fit: Fit,
    ) -> Option<(String, Vec<(String, String)>)> {
        let fitting: Vec<BrokerCandidate> = group
            .iter()
            .filter_map(|c| {
                let Some(Answer::Runners(runners, now, load)) = answers.get(&c.name) else {
                    return None;
                };
                let count = match fit {
                    Fit::Now if *now != Some(true) => None,
                    Fit::Now | Fit::Later => suitable(runners, &self.req).ok(),
                    Fit::WhenBack => fits_when_back(runners, &self.req).then_some(0),
                }?;
                let (running, own): (u32, &[JobId]) = load
                    .as_ref()
                    .map_or((0, &[]), |l| (l.running, l.own_running.as_slice()));
                Some(BrokerCandidate {
                    name: c.name.clone(),
                    zone: c.zone,
                    runners: count,
                    in_work: running.saturating_add(ledger.unreported(&c.name, own)),
                    load: load.clone(),
                })
            })
            .collect();
        if fitting.is_empty() {
            return None;
        }
        let names: Vec<String> = fitting.iter().map(|c| c.name.clone()).collect();
        let ranked: Vec<(String, String)> = self
            .shared
            .ranker
            .rank(&self.policy, &self.entry, fitting)
            .into_iter()
            .map(|r| (r.candidate.name, r.reason))
            .filter(|(name, _)| names.contains(name))
            .collect();
        let chosen = ranked.first()?.0.clone();
        Some((chosen, ranked))
    }

    async fn pass(&self) -> Pass {
        let groups = self.groups();
        let mut answers = BTreeMap::new();
        if self.policy.zone_query == ZoneQuery::All {
            let all: Vec<Candidate> = groups.iter().flatten().cloned().collect();
            answers = self.query(&all).await;
        }
        let mut nearest = None;
        for (i, group) in groups.iter().enumerate() {
            if self.policy.zone_query == ZoneQuery::Sequential {
                answers.extend(self.query(group).await);
            }
            if let Some(name) = self.place(group, &answers, Fit::Now) {
                return Pass::Chosen(name);
            }
            if self.pick(group, &answers, Fit::Later).is_none() {
                continue;
            }
            nearest = Some(group);
            let rest = &groups[i + 1..];
            let busy = group.iter().any(|c| {
                matches!(
                    answers.get(&c.name),
                    Some(Answer::Runners(r, Some(false), _)) if suitable(r, &self.req).is_ok()
                )
            });
            if busy && self.policy.zone_query == ZoneQuery::Sequential && !rest.is_empty() {
                let farther: Vec<Candidate> = rest.iter().flatten().cloned().collect();
                answers.extend(self.query(&farther).await);
            }
            if let Some(name) = rest.iter().find_map(|g| self.place(g, &answers, Fit::Now)) {
                return Pass::Chosen(name);
            }
            break;
        }
        if let Some(name) = nearest.and_then(|g| self.place(g, &answers, Fit::Later)) {
            return Pass::Chosen(name);
        }
        let back = groups
            .iter()
            .find_map(|g| self.place(g, &answers, Fit::WhenBack));
        if let Some(name) = back {
            return Pass::Chosen(name);
        }
        let unavailable: Vec<String> = answers
            .iter()
            .filter(|(_, a)| **a == Answer::Unavailable)
            .map(|(n, _)| n.clone())
            .collect();
        if unavailable.len() == answers.len() {
            return Pass::NoneAnswered;
        }
        if !unavailable.is_empty() {
            return Pass::SomeUnavailable(unavailable);
        }
        let refused: Vec<(&String, &ReasonCode, &String)> = answers
            .iter()
            .filter_map(|(n, a)| match a {
                Answer::Refused(code, detail) => Some((n, code, detail)),
                _ => None,
            })
            .collect();
        if let Some((_, code, only)) = refused.first().filter(|_| refused.len() == answers.len()) {
            let text = match refused.len() {
                1 => (*only).clone(),
                _ => refused
                    .iter()
                    .map(|(n, _, d)| format!("broker {n}: {d}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            };
            return Pass::Refused((*code).clone(), text);
        }
        let figures: Vec<String> = answers
            .iter()
            .filter_map(|(n, a)| match a {
                Answer::Runners(r, ..) => suitable(r, &self.req).err().map(|w| format!("{n}: {w}")),
                Answer::Refused(_, detail) => {
                    Some(format!("{n}: the broker would refuse the order: {detail}"))
                }
                Answer::Unavailable => None,
            })
            .collect();
        Pass::NoneSuitable(figures.join("; "))
    }

    /// What each broker of the allowed zones says about the order and each of its runners: the
    /// dry run of `submit` lists it. A broker that does not answer, or would refuse the order,
    /// is one line about the broker.
    pub(crate) async fn survey(&self) -> Vec<DryRunRunner> {
        let groups = self.groups();
        let all: Vec<Candidate> = groups.iter().flatten().cloned().collect();
        let answers = self.query(&all).await;
        let mut out = Vec::new();
        for c in &all {
            match answers.get(&c.name) {
                Some(Answer::Runners(runners, ..)) if !runners.is_empty() => {
                    for r in runners {
                        let (fits, note) = match (
                            r.online,
                            satisfies(&r.clone().into_capabilities(), &self.req),
                        ) {
                            (false, _) => (false, "not connected".to_string()),
                            (true, Ok(())) => (true, "fits".to_string()),
                            (true, Err(m)) => (false, m.to_string()),
                        };
                        out.push(DryRunRunner {
                            broker: c.name.clone(),
                            runner: Some(r.name.clone()),
                            fits,
                            note,
                        });
                    }
                }
                Some(Answer::Runners(..)) => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: "the broker has no runners".into(),
                }),
                Some(Answer::Refused(_, detail)) => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: format!("the broker would refuse the order: {detail}"),
                }),
                _ => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: "the broker did not answer".into(),
                }),
            }
        }
        out
    }

    /// The broker, other than `from`, that would start the order now, the preferred zone group
    /// first. Only when `from` itself answers `start_now` (it knows `Withdraw`, as it knows the probe).
    pub(crate) async fn move_target(&self, from: &str) -> Option<String> {
        let groups = self.groups();
        let all: Vec<Candidate> = groups.iter().flatten().cloned().collect();
        let answers = self.query(&all).await;
        if !matches!(answers.get(from), Some(Answer::Runners(_, Some(_), _))) {
            return None;
        }
        groups.iter().find_map(|group| {
            let others: Vec<Candidate> = group.iter().filter(|c| c.name != from).cloned().collect();
            self.pick(&others, &answers, Fit::Now)
        })
    }

    /// One round of questions, the `attempt`-th of the order. `None`: some brokers did not
    /// answer and attempts are left, so the caller asks again after `query_retry_s`.
    pub(crate) async fn attempt(&self, attempt: u32) -> Option<Decision> {
        if self.groups().is_empty() {
            return Some(Decision::Reject(
                ReasonCode::Rejected(RejectReason::ZoneNotServed),
                "no brokers in the zones the order allows".into(),
            ));
        }
        let attempts = self.policy.query_attempts.max(1);
        Some(match self.pass().await {
            Pass::Chosen(name) => Decision::Chosen(name),
            Pass::NoneSuitable(figures) => Decision::Reject(
                ReasonCode::Rejected(RejectReason::NoMatchingRunner),
                format!("no matching runner: {figures}"),
            ),
            Pass::Refused(code, detail) => Decision::Reject(code, detail),
            Pass::NoneAnswered => Decision::Wait("brokers unavailable".into()),
            Pass::SomeUnavailable(names) if attempt >= attempts => Decision::Reject(
                ReasonCode::Rejected(RejectReason::BrokersUnreachable),
                format!(
                    "the brokers did not answer in {attempts} attempts: {}",
                    names.join(", ")
                ),
            ),
            Pass::SomeUnavailable(_) => return None,
        })
    }

    /// All attempts with the pauses between them, for a dry run, which places nothing and takes
    /// no turn.
    pub(crate) async fn run(self) -> Decision {
        let mut attempt = 1;
        loop {
            if let Some(decision) = self.attempt(attempt).await {
                return decision;
            }
            attempt += 1;
            let pause = Duration::from_secs(self.policy.query_retry_s);
            self.shared.clock.sleep(pause).await;
        }
    }
}

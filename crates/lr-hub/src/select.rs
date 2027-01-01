//! Broker choice (spec 3.1): the order's zone boundary first, then the zone groups of the
//! order's preference (`[brokers]` with the matching `[[brokers.rule]]`), the brokers of a group
//! queried in parallel, the choice among suitable ones by its stages.

use crate::engine::Shared;
use crate::ledger::{Ledger, Placement};
use crate::not_moved::{self, Why};
use crate::policy::{BrokersPolicy, ZoneQuery};
use crate::rank::BrokerCandidate;
use crate::stage::{describe, load_windows};
use crate::LOCAL_BROKER;
use lr_abstractions::Frame;
use lr_core::{satisfies, Capabilities, JobId, Leftover, QueueEntry, Requirements, Zone};
use lr_proto::{
    BrokerLoad, BrokerToHub, CapabilitiesQuery, DryRunRunner, HubToBroker, OrderSpec, ReasonCode,
    RejectReason, RunnerCaps,
};
use std::borrow::Cow;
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
        match satisfies(&r.clone().into_capabilities(), req, &r.name) {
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
    runners.iter().any(
        |r| match satisfies(&r.clone().into_capabilities(), req, &r.name) {
            Ok(()) => !r.online,
            Err(m) => m.awaits_secrets(),
        },
    )
}

/// What became of one broker in a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// No reply within `query_timeout_s`, or not connected.
    Unavailable,
    /// The broker was asked but not waited for, as it left an earlier query unanswered.
    NotAwaited,
    /// The broker's runners, whether it would start the probed order now, and its figures.
    Runners(Vec<RunnerCaps>, Option<bool>, Figures),
    /// The broker would refuse the probed order at intake: the code and text it would send.
    Refused(ReasonCode, String),
}

/// What a broker reports for the stages to compare.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Figures {
    /// The loads the query asked for, by window in seconds.
    pub loads: BTreeMap<u64, BrokerLoad>,
    /// What the probed order would leave free.
    pub leftover: Option<Leftover>,
    /// What the probed order would wait for.
    pub wait: Option<String>,
}

/// Outcome of a broker choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Send the order to this broker.
    Chosen {
        /// Name of the broker.
        broker: String,
        /// Whether it answered this choice with a runner that works in the client's directory.
        in_directory: bool,
    },
    /// No allowed broker answered: the order waits in the outbox with this reason.
    Wait(String),
    /// The order is refused with this code and text.
    Reject(ReasonCode, String),
}

/// Outcome of one round of questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Attempt {
    Decided(Decision),
    /// Some brokers did not answer: ask again after the pause.
    Again {
        pause_s: u64,
    },
}

/// How many query timeouts long the hub does not wait for a broker that left a query unanswered.
const SILENT_TIMEOUTS: u64 = 10;

#[derive(Clone)]
pub(crate) struct Candidate {
    pub(crate) name: String,
    pub(crate) zone: Zone,
    pub(crate) out: Option<mpsc::Sender<Frame>>,
    /// Whether the broker knows the programs of a profile variant.
    pub(crate) variant_programs: bool,
    /// Whether the broker computes the formulas of an order for each runner.
    pub(crate) speed_formulas: bool,
}

fn too_old_for_variants(broker: &str) -> Answer {
    Answer::Refused(
        ReasonCode::Rejected(RejectReason::NoMatchingRunner),
        format!(
            "broker {broker} is older than the key `programs` of a profile variant and would judge its runners by the programs of the profile; upgrade localrunner on its machine"
        ),
    )
}

/// What a look for another broker for a waiting order found.
pub(crate) enum MoveLook {
    /// This broker would start it now.
    To(String),
    /// No other broker would; why each would not, when there is another one.
    Stays(Option<Why>),
    /// The broker that holds it did not answer.
    Unknown,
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
    /// Waits for every broker, also one that left an earlier query unanswered: for a question
    /// that holds no turn.
    pub(crate) patient: bool,
    /// The speeds set by hand, read before the first question about an order with formulas.
    pub(crate) speeds: std::sync::OnceLock<crate::speeds::Speeds>,
}

enum Pass {
    Chosen {
        broker: String,
        in_directory: bool,
    },
    NoneSuitable(String),
    NoneAnswered,
    SomeUnavailable {
        names: Vec<String>,
        all_awaited: bool,
    },
    Refused(ReasonCode, String),
}

fn chosen(broker: String, answers: &BTreeMap<String, Answer>) -> Pass {
    let in_directory = matches!(
        answers.get(&broker),
        Some(Answer::Runners(runners, ..)) if runners.iter().any(|r| r.zone.in_client_directory())
    );
    Pass::Chosen {
        broker,
        in_directory,
    }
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

    /// The requirements of the order as `broker` judges its runners by them.
    fn req_for(&self, broker: &str) -> Cow<'_, Requirements> {
        if self.req.scaling.is_none() {
            return Cow::Borrowed(&self.req);
        }
        let mut req = self.req.clone();
        self.aim(&mut req, broker);
        Cow::Owned(req)
    }

    fn aim(&self, req: &mut Requirements, broker: &str) {
        let knows = self
            .candidates
            .iter()
            .any(|c| c.name == broker && c.speed_formulas);
        let none = crate::speeds::Speeds::default();
        let speeds = self.speeds.get().unwrap_or(&none);
        crate::speeds::aim(req, broker, speeds, knows);
    }

    fn probe_for(&self, broker: &str) -> Option<Box<OrderSpec>> {
        let mut probe = self.probe.clone()?;
        self.aim(&mut probe.requirements, broker);
        if let Some(retry) = &mut probe.disk_retry {
            retry.avoid = retry.tried_at(broker);
        }
        Some(probe)
    }

    async fn query(&self, brokers: &[Candidate]) -> BTreeMap<String, Answer> {
        let s = &self.shared;
        if self.req.scaling.is_some() && self.speeds.get().is_none() {
            let speeds = s.speeds().await;
            let _ = self.speeds.set(speeds);
        }
        let windows = self.windows();
        let asked_at = s.clock.now();
        let mut waits = Vec::new();
        let mut silent = Vec::new();
        let mut out = BTreeMap::new();
        for b in brokers {
            let Some(tx) = &b.out else {
                out.insert(b.name.clone(), Answer::Unavailable);
                continue;
            };
            if !self.req.variant_programs.is_empty() && !b.variant_programs {
                out.insert(b.name.clone(), too_old_for_variants(&b.name));
                continue;
            }
            let req = s.next_req();
            let (question, rx) = s.pending.ask(req, &b.name);
            let sent = Frame::json(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
                req,
                probe: self.probe_for(&b.name),
                load_window_s: windows.first().copied(),
                more_windows_s: windows.iter().skip(1).copied().collect(),
            }))
            .ok()
            .is_some_and(|f| tx.try_send(f).is_ok());
            if !sent {
                out.insert(b.name.clone(), Answer::Unavailable);
            } else if !self.patient && s.pending.is_silent(&b.name, asked_at) {
                silent.push((question, rx));
            } else {
                waits.push((question, rx));
            }
        }
        let timeout_s = self.policy.query_timeout_s;
        let deadline = asked_at.plus_secs(timeout_s);
        for (question, rx) in waits {
            let name = question.broker().to_string();
            let answer = tokio::select! {
                biased;
                r = rx => r.map_or(Answer::Unavailable, |m| self.answer(&name, m)),
                _ = s.clock.sleep_until(deadline) => {
                    let cool_down_s = timeout_s.saturating_mul(SILENT_TIMEOUTS);
                    question.unanswered(deadline.plus_secs(cool_down_s));
                    Answer::Unavailable
                }
            };
            out.insert(name, answer);
        }
        for (question, mut rx) in silent {
            let name = question.broker().to_string();
            let answer = rx
                .try_recv()
                .map_or(Answer::NotAwaited, |m| self.answer(&name, m));
            out.insert(name, answer);
        }
        out
    }

    fn answer(&self, broker: &str, message: BrokerToHub) -> Answer {
        let BrokerToHub::CapabilitiesReply(reply) = message else {
            return Answer::Unavailable;
        };
        if let Some(r) = reply.refusal {
            return Answer::Refused(r.code, r.detail);
        }
        let tried = self.tried_at(broker);
        let mut runners = reply.runners;
        runners.retain(|r| !tried.contains(&r.name));
        let first = self.windows().first().copied().zip(reply.load);
        let more = reply.more_loads.into_iter().map(|l| (l.window_s, l.load));
        let figures = Figures {
            loads: first.into_iter().chain(more).collect(),
            leftover: reply.leftover,
            wait: reply.wait,
        };
        Answer::Runners(runners, reply.start_now, figures)
    }

    fn windows(&self) -> Vec<u64> {
        load_windows(&self.policy.preference(&self.entry).stages)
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
            let preference = self.policy.preference(&self.entry);
            let placement = Placement {
                rule: preference.rule,
                stages: describe(&preference.stages),
                ranked,
            };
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
                let Some(Answer::Runners(runners, now, figures)) = answers.get(&c.name) else {
                    return None;
                };
                let count = match fit {
                    Fit::Now if *now != Some(true) => None,
                    Fit::Now | Fit::Later => suitable(runners, &self.req_for(&c.name)).ok(),
                    Fit::WhenBack => fits_when_back(runners, &self.req_for(&c.name)).then_some(0),
                }?;
                let in_work = figures.loads.values().next().map(|l| {
                    l.running
                        .saturating_add(ledger.unreported(&c.name, &l.own_running))
                });
                Some(BrokerCandidate {
                    name: c.name.clone(),
                    zone: c.zone,
                    runners: count,
                    in_work,
                    loads: figures.loads.clone(),
                    leftover: figures.leftover,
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
                return chosen(name, &answers);
            }
            if self.pick(group, &answers, Fit::Later).is_none() {
                continue;
            }
            nearest = Some(group);
            let rest = &groups[i + 1..];
            let busy = group.iter().any(|c| {
                matches!(
                    answers.get(&c.name),
                    Some(Answer::Runners(r, Some(false), _))
                        if suitable(r, &self.req_for(&c.name)).is_ok()
                )
            });
            if busy && self.policy.zone_query == ZoneQuery::Sequential && !rest.is_empty() {
                let farther: Vec<Candidate> = rest.iter().flatten().cloned().collect();
                answers.extend(self.query(&farther).await);
            }
            if let Some(name) = rest.iter().find_map(|g| self.place(g, &answers, Fit::Now)) {
                return chosen(name, &answers);
            }
            break;
        }
        if let Some(name) = nearest.and_then(|g| self.place(g, &answers, Fit::Later)) {
            return chosen(name, &answers);
        }
        let back = groups
            .iter()
            .find_map(|g| self.place(g, &answers, Fit::WhenBack));
        if let Some(name) = back {
            return chosen(name, &answers);
        }
        let unavailable: Vec<String> = answers
            .iter()
            .filter(|(_, a)| matches!(a, Answer::Unavailable | Answer::NotAwaited))
            .map(|(n, _)| n.clone())
            .collect();
        if unavailable.len() == answers.len() {
            return Pass::NoneAnswered;
        }
        if !unavailable.is_empty() {
            return Pass::SomeUnavailable {
                names: unavailable,
                all_awaited: !answers.values().any(|a| *a == Answer::NotAwaited),
            };
        }
        let refused: Vec<(&String, &ReasonCode, &String)> = answers
            .iter()
            .filter_map(|(n, a)| match a {
                Answer::Refused(code, detail) => Some((n, code, detail)),
                _ => None,
            })
            .collect();
        let above_pool = |code: &ReasonCode| {
            matches!(
                code,
                ReasonCode::Rejected(RejectReason::PoolMemory | RejectReason::PoolCpu)
            )
        };
        let pooled: Vec<_> = refused.iter().filter(|(_, c, _)| above_pool(c)).collect();
        if let Some((_, code, _)) = pooled
            .first()
            .filter(|_| refused.len() == answers.len() && refused.len() > 1)
        {
            let no_runner = ReasonCode::Rejected(RejectReason::NoMatchingRunner);
            let mut lines: Vec<String> = refused
                .iter()
                .filter(|(_, c, _)| **c != no_runner)
                .map(|(n, _, d)| format!("broker {n}: {}", d.replace('\n', " ")))
                .collect();
            match refused.len() - lines.len() {
                0 => {}
                1 => lines.push("1 other broker has no runner for it".into()),
                k => lines.push(format!("{k} other brokers have no runner for it")),
            }
            return Pass::Refused((**code).clone(), lines.join("\n"));
        }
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
                Answer::Runners(r, ..) => suitable(r, &self.req_for(n))
                    .err()
                    .map(|w| format!("{n}: {w}")),
                Answer::Refused(_, detail) => {
                    Some(format!("{n}: the broker would refuse the order: {detail}"))
                }
                Answer::Unavailable | Answer::NotAwaited => None,
            })
            .collect();
        Pass::NoneSuitable(figures.join("; "))
    }

    /// What each broker of the allowed zones says about the order and each of its runners: the
    /// dry run of `submit` lists it. A broker that does not answer, or would refuse the order,
    /// is one line about the broker.
    pub(crate) async fn survey(&self, spec: &OrderSpec) -> Vec<DryRunRunner> {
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
                            satisfies(
                                &r.clone().into_capabilities(),
                                &self.req_for(&c.name),
                                &r.name,
                            ),
                        ) {
                            (false, _) => (false, "not connected".to_string()),
                            (true, Ok(())) => (true, "fits".to_string()),
                            (true, Err(m)) => (false, m.to_string()),
                        };
                        let variant =
                            fits.then(|| block_of(spec, r.clone().into_capabilities(), &r.name));
                        out.push(DryRunRunner {
                            broker: c.name.clone(),
                            runner: Some(r.name.clone()),
                            fits,
                            note,
                            variant,
                        });
                    }
                }
                Some(Answer::Runners(..)) => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: "the broker has no runners".into(),
                    variant: None,
                }),
                Some(Answer::Refused(_, detail)) => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: format!("the broker would refuse the order: {detail}"),
                    variant: None,
                }),
                _ => out.push(DryRunRunner {
                    broker: c.name.clone(),
                    runner: None,
                    fits: false,
                    note: "no answer".into(),
                    variant: None,
                }),
            }
        }
        out
    }

    /// The broker, other than `from`, that would start the order now, the preferred zone group
    /// first. Only when `from` itself answers `start_now` (it knows `Withdraw`, as it knows the probe).
    pub(crate) async fn move_target(&self, from: &str) -> MoveLook {
        let groups = self.groups();
        let all: Vec<Candidate> = groups.iter().flatten().cloned().collect();
        let answers = self.query(&all).await;
        match answers.get(from) {
            Some(Answer::Runners(_, Some(_), _)) => {}
            Some(Answer::Runners(..)) => {
                return MoveLook::Stays(Some(Why::whole(format!(
                    "{from} does not say whether it would start the order now, so it is not asked to give it back"
                ))))
            }
            _ => return MoveLook::Unknown,
        }
        let found = groups.iter().find_map(|group| {
            let others: Vec<Candidate> = group.iter().filter(|c| c.name != from).cloned().collect();
            self.pick(&others, &answers, Fit::Now)
        });
        match found {
            Some(broker) => MoveLook::To(broker),
            None => {
                let why: Vec<Why> = all
                    .iter()
                    .filter(|c| c.name != from)
                    .map(|c| self.why_not(&c.name, answers.get(&c.name)))
                    .collect();
                MoveLook::Stays(not_moved::join(why))
            }
        }
    }

    fn why_not(&self, broker: &str, answer: Option<&Answer>) -> Why {
        match answer {
            Some(Answer::Runners(runners, now, figures)) => {
                match suitable(runners, &self.req_for(broker)) {
                    Err(_) => Why::unfit(broker, "", &self.unfit_runners(broker, runners)),
                    Ok(_) if now.is_none() => {
                        Why::said(broker, "does not say whether it would start it")
                    }
                    Ok(_) => match &figures.wait {
                        Some(wait) => Why::said(broker, &format!("would wait ({wait})")),
                        None => Why::said(broker, "would wait"),
                    },
                }
            }
            Some(Answer::Refused(code, detail)) => {
                let listed = (*code == ReasonCode::Rejected(RejectReason::NoMatchingRunner))
                    .then(|| not_moved::refused_runners(detail))
                    .flatten();
                match listed {
                    Some(runners) => Why::unfit(broker, "would refuse it: ", &runners),
                    None => Why::said(broker, &format!("would refuse it: {detail}")),
                }
            }
            _ => Why::said(broker, "did not answer"),
        }
    }

    fn unfit_runners(&self, broker: &str, runners: &[RunnerCaps]) -> Vec<(String, Vec<String>)> {
        runners
            .iter()
            .map(|r| {
                let req = self.req_for(broker);
                let reasons = match satisfies(&r.clone().into_capabilities(), &req, &r.name) {
                    _ if !r.online => vec!["not connected".to_string()],
                    Err(m) => m.reasons.iter().map(ToString::to_string).collect(),
                    Ok(()) => Vec::new(),
                };
                (r.name.clone(), reasons)
            })
            .collect()
    }

    /// One round of questions, the `attempt`-th of the order. A broker that was not waited for
    /// gets the same time to answer in the pause, so the order ends no sooner for it.
    pub(crate) async fn attempt(&self, attempt: u32) -> Attempt {
        if self.groups().is_empty() {
            return Attempt::Decided(Decision::Reject(
                ReasonCode::Rejected(RejectReason::ZoneNotServed),
                "no brokers in the zones the order allows".into(),
            ));
        }
        let attempts = self.policy.query_attempts.max(1);
        let (timeout_s, retry_s) = (self.policy.query_timeout_s, self.policy.query_retry_s);
        Attempt::Decided(match self.pass().await {
            Pass::Chosen {
                broker,
                in_directory,
            } => Decision::Chosen {
                broker,
                in_directory,
            },
            Pass::NoneSuitable(figures) => Decision::Reject(
                ReasonCode::Rejected(RejectReason::NoMatchingRunner),
                format!("no matching runner: {figures}"),
            ),
            Pass::Refused(code, detail) => Decision::Reject(code, detail),
            Pass::NoneAnswered => Decision::Wait("brokers unavailable".into()),
            Pass::SomeUnavailable { all_awaited, .. } if attempt < attempts => {
                let answer_s = if all_awaited { 0 } else { timeout_s };
                let pause_s = retry_s.saturating_add(answer_s);
                return Attempt::Again { pause_s };
            }
            Pass::SomeUnavailable {
                all_awaited: false, ..
            } if attempt == attempts => return Attempt::Again { pause_s: timeout_s },
            Pass::SomeUnavailable { names, .. } => Decision::Reject(
                ReasonCode::Rejected(RejectReason::BrokersUnreachable),
                format!(
                    "the brokers did not answer in {attempts} attempts: {}",
                    names.join(", ")
                ),
            ),
        })
    }

    /// All attempts with the pauses between them, for a dry run, which places nothing and takes
    /// no turn.
    pub(crate) async fn run(self) -> Decision {
        let mut attempt = 1;
        loop {
            match self.attempt(attempt).await {
                Attempt::Decided(decision) => return decision,
                Attempt::Again { pause_s } => {
                    self.shared.clock.sleep(Duration::from_secs(pause_s)).await;
                }
            }
            attempt += 1;
        }
    }
}

/// The steps a runner named `name` with `caps` would get, as the broker picks them.
fn block_of(spec: &OrderSpec, caps: Capabilities, name: &str) -> String {
    let taken = spec.variants.iter().find(|v| {
        v.when.matches(
            caps.zone,
            &caps.platforms,
            &caps.tags,
            &caps.programs,
            &caps.program_versions,
            name,
        )
    });
    match (taken, spec.zone_steps.get(&caps.zone)) {
        (Some(v), _) => format!("variant {}", v.name),
        (None, Some(steps)) if *steps != spec.steps => format!("zone {}", caps.zone),
        _ => "common".to_string(),
    }
}

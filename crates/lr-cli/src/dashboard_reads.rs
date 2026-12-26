//! The reads of the live dashboard (spec 9.3): every broker is asked on a connection of its own,
//! a view waits for the answers until one deadline, and an answer that comes later is kept for
//! the next view and announced.

use crate::commands::view::read;
use crate::dashboard::{HubDial, ANSWER_WITHIN};
use crate::dashboard_history::{BrokerHistory, Depth, HistoryReads};
use crate::dashboard_model::{read_lives, Live};
use crate::ipc_client::IpcClient;
use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::stream::{FuturesUnordered, StreamExt};
use lr_abstractions::{EventStream, LoadQuery};
use lr_core::JobId;
use lr_proto::{
    DashboardEvent, JobNeeds, LoadFilter, LoadView, QueueEvent, ReadReply, ReadRequest, RunnerFit,
    SilentBroker, StatusFilter,
};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::{timeout, timeout_at, Instant};

const KEEP: Duration = Duration::from_secs(10);

const LONGEST: Duration = Duration::from_secs(120);

const QUESTIONS_PER_BROKER: usize = 8;

const AWAITED: &str = "still waiting for its answer";

#[derive(Debug, Clone)]
pub(crate) struct Missing {
    pub(crate) note: Option<String>,
    pub(crate) running: bool,
}

impl Missing {
    pub(crate) fn failed(note: String) -> Missing {
        Missing {
            note: Some(note),
            running: false,
        }
    }

    pub(crate) fn of(&self, broker: &str) -> SilentBroker {
        SilentBroker {
            broker: broker.to_string(),
            note: self.note.clone().unwrap_or_else(|| AWAITED.to_string()),
            pending: self.running && self.note.is_none(),
        }
    }
}

pub(crate) struct Got<T> {
    pub(crate) value: Option<Arc<T>>,
    pub(crate) missing: Option<Missing>,
    /// The value is a recent answer to the question that is being asked again.
    pub(crate) behind: bool,
}

impl<T> From<Result<T, String>> for Got<T> {
    fn from(answer: Result<T, String>) -> Got<T> {
        match answer {
            Ok(value) => Got {
                value: Some(Arc::new(value)),
                missing: None,
                behind: false,
            },
            Err(note) => Got {
                value: None,
                missing: Some(Missing::failed(note)),
                behind: false,
            },
        }
    }
}

type Work<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

type Question = (String, String);

struct Entry<T> {
    running: Option<watch::Receiver<bool>>,
    missed: bool,
    stopped_other: bool,
    late: bool,
    outdated: bool,
    slow: bool,
    good: Option<Arc<T>>,
    answered: Option<Instant>,
    error: Option<String>,
    ended: Option<Instant>,
    work: Option<AbortHandle>,
    used: u64,
}

impl<T> Entry<T> {
    fn new() -> Entry<T> {
        Entry {
            running: None,
            missed: false,
            stopped_other: false,
            late: false,
            outdated: false,
            slow: false,
            good: None,
            answered: None,
            error: None,
            ended: None,
            work: None,
            used: 0,
        }
    }

    fn settled(&self) -> Got<T> {
        Got {
            value: self.good.clone(),
            missing: self.error.clone().map(Missing::failed),
            behind: false,
        }
    }

    /// What is known while the question is being asked again: an answer younger than [`KEEP`]
    /// still counts as current.
    fn meanwhile(&self) -> Got<T> {
        let recent = self.answered.is_some_and(|at| at.elapsed() < KEEP);
        let behind = recent && self.error.is_none();
        Got {
            value: self.good.clone(),
            missing: (!behind).then(|| Missing {
                note: self.error.clone(),
                running: true,
            }),
            behind,
        }
    }

    fn end(&mut self, result: Result<T, String>, took: Duration) -> bool {
        self.running = None;
        self.work = None;
        self.ended = Some(Instant::now());
        self.slow = took >= ANSWER_WITHIN;
        self.late = std::mem::take(&mut self.missed);
        match result {
            Ok(value) => {
                self.good = Some(Arc::new(value));
                self.answered = self.ended;
                self.error = None;
            }
            Err(note) => self.error = Some(note),
        }
        std::mem::take(&mut self.stopped_other) || self.late
    }

    fn still_fits(&self) -> bool {
        self.late && !self.outdated && self.ended.is_some_and(|at| at.elapsed() < KEEP)
    }
}

type Entries<T> = BTreeMap<Question, Entry<T>>;

struct Reads<T> {
    entries: Arc<Mutex<Entries<T>>>,
    turn: AtomicU64,
    late: broadcast::Sender<String>,
}

fn locked<T>(entries: &Mutex<Entries<T>>) -> MutexGuard<'_, Entries<T>> {
    entries.lock().unwrap_or_else(PoisonError::into_inner)
}

fn make_room<T>(entries: &mut Entries<T>, asked: &Question) -> bool {
    let of_broker = || entries.iter().filter(|((b, _), _)| *b == asked.0);
    if entries.contains_key(asked) || of_broker().count() < QUESTIONS_PER_BROKER {
        return false;
    }
    let oldest = of_broker()
        .min_by_key(|(_, e)| (e.running.is_some(), e.used))
        .map(|(q, _)| q.clone());
    let dropped = oldest.and_then(|question| entries.remove(&question));
    let running = dropped.and_then(|entry| entry.work);
    running.inspect(AbortHandle::abort).is_some()
}

impl<T: Send + Sync + 'static> Reads<T> {
    fn new(late: broadcast::Sender<String>) -> Reads<T> {
        Reads {
            entries: Arc::default(),
            turn: AtomicU64::new(0),
            late,
        }
    }

    async fn ask(
        &self,
        broker: &str,
        question: String,
        by: Instant,
        known_slow: bool,
        work: impl FnOnce() -> Work<T>,
    ) -> Got<T> {
        let question = (broker.to_string(), question);
        let (mut done, wait) = {
            let mut entries = locked(&self.entries);
            let stopped_other = make_room(&mut entries, &question);
            let entry = entries.entry(question.clone()).or_insert_with(Entry::new);
            entry.stopped_other |= stopped_other;
            entry.used = self.turn.fetch_add(1, Ordering::Relaxed);
            let running = entry.running.clone().filter(|r| r.has_changed().is_ok());
            let wait = !(known_slow || entry.slow);
            let done = match running {
                Some(running) => running,
                None if entry.still_fits() => return entry.settled(),
                None => self.start(entry, question.clone(), work()),
            };
            (done, wait)
        };
        if wait {
            let _ = timeout_at(by, done.wait_for(|done| *done)).await;
        }
        let mut entries = locked(&self.entries);
        let Some(entry) = entries.get_mut(&question) else {
            let finished = *done.borrow();
            return Got {
                value: None,
                missing: Some(Missing {
                    note: finished.then(|| "newer questions replaced this one".to_string()),
                    running: !finished,
                }),
                behind: false,
            };
        };
        if entry.running.is_none() {
            return entry.settled();
        }
        entry.missed = true;
        entry.slow = true;
        entry.meanwhile()
    }

    fn start(
        &self,
        entry: &mut Entry<T>,
        question: Question,
        work: Work<T>,
    ) -> watch::Receiver<bool> {
        let (ended, done) = watch::channel(false);
        entry.running = Some(done.clone());
        entry.missed = false;
        entry.outdated = false;
        let (entries, late, started) = (self.entries.clone(), self.late.clone(), Instant::now());
        let task = tokio::spawn(async move {
            let result = timeout(LONGEST, work)
                .await
                .unwrap_or_else(|_| Err("no answer".to_string()));
            let announce = locked(&entries)
                .get_mut(&question)
                .is_some_and(|entry| entry.end(result, started.elapsed()));
            let _ = ended.send(true);
            if announce {
                let _ = late.send(question.0);
            }
        });
        entry.work = Some(task.abort_handle());
        done
    }

    fn last(&self, broker: &str, question: String) -> Option<Arc<T>> {
        let entries = locked(&self.entries);
        entries.get(&(broker.to_string(), question))?.good.clone()
    }

    fn is_slow(&self, broker: &str) -> bool {
        locked(&self.entries)
            .iter()
            .any(|((b, _), e)| b == broker && e.slow)
    }

    fn outdate(&self, broker: Option<&str>) {
        for ((b, _), entry) in locked(&self.entries).iter_mut() {
            if broker.is_none_or(|only| only == b) {
                entry.outdated = true;
            }
        }
    }
}

/// What the broker that has a job tells of it.
pub(crate) struct Holding {
    /// The verdicts of this broker on its own runners.
    pub(crate) fits: Option<Vec<RunnerFit>>,
    /// The requirements of the job.
    pub(crate) needs: Option<JobNeeds>,
}

async fn read_holding(
    client: &IpcClient,
    broker: &str,
    job: JobId,
) -> Result<Option<Holding>, String> {
    let explain = ReadRequest::Explain {
        job: job.clone(),
        client: None,
    };
    let ReadReply::Explain { fits, .. } = read(client, broker, explain).await? else {
        return Ok(None);
    };
    let show = ReadRequest::HistoryShow { job, client: None };
    let needs = match read(client, broker, show).await {
        Ok(ReadReply::Job(detail)) => detail.needs,
        Err(why) if fits.is_none() => return Err(why),
        _ => None,
    };
    Ok(Some(Holding { fits, needs }))
}

fn load_question(query: &LoadQuery) -> String {
    format!("{} {:?} {:?}", query.period_s, query.runner, query.client)
}

/// The reads of one dashboard with what its brokers answered last.
pub(crate) struct Desk {
    hub: Arc<dyn HubDial>,
    live: Reads<Live>,
    history: Reads<BrokerHistory>,
    orders: Reads<BrokerHistory>,
    load: Reads<LoadView>,
    jobs: Reads<Option<Holding>>,
    fits: Reads<Vec<RunnerFit>>,
    late: broadcast::Sender<String>,
}

impl Desk {
    pub(crate) fn new(hub: Arc<dyn HubDial>) -> Desk {
        let late = broadcast::channel(64).0;
        Desk {
            hub,
            live: Reads::new(late.clone()),
            history: Reads::new(late.clone()),
            orders: Reads::new(late.clone()),
            load: Reads::new(late.clone()),
            jobs: Reads::new(late.clone()),
            fits: Reads::new(late.clone()),
            late,
        }
    }

    /// Whether `broker` did not answer the last read of its state in time.
    pub(crate) fn is_slow(&self, broker: &str) -> bool {
        self.live.is_slow(broker)
    }

    /// The running and queued jobs and the runners of `brokers` as far as they answer by `by`.
    pub(crate) async fn lives(&self, brokers: &[String], by: Instant) -> Vec<(String, Got<Live>)> {
        join_all(brokers.iter().map(|name| async move {
            let work = || -> Work<Live> {
                let (hub, name) = (self.hub.clone(), name.clone());
                Box::pin(async move {
                    let client = hub.open().await?;
                    let filter = StatusFilter::default();
                    let lives = read_lives(&client, &[name], &filter, true).await;
                    client.close().await;
                    let live = lives.into_iter().next();
                    live.unwrap_or_else(|| Err("no answer".to_string()))
                })
            };
            let got = self.live.ask(name, String::new(), by, false, work).await;
            (name.clone(), got)
        }))
        .await
    }

    /// The load of `broker` for `query` in the window of `filter`, if it answers by `by`.
    pub(crate) async fn load(
        &self,
        broker: &str,
        query: &LoadQuery,
        filter: LoadFilter,
        by: Instant,
    ) -> Got<LoadView> {
        let question = load_question(query);
        let work = || -> Work<LoadView> {
            let (hub, broker) = (self.hub.clone(), broker.to_string());
            Box::pin(async move {
                let client = hub.open().await?;
                let view = crate::load_model::read_load(&client, &broker, filter).await;
                client.close().await;
                view
            })
        };
        let slow = self.is_slow(broker);
        self.load.ask(broker, question, by, slow, work).await
    }

    /// The last load `broker` told for `query`, without asking it.
    pub(crate) fn last_load(&self, broker: &str, query: &LoadQuery) -> Got<LoadView> {
        Got {
            value: self.load.last(broker, load_question(query)),
            missing: Some(Missing::failed("no connection".to_string())),
            behind: false,
        }
    }

    /// What the first of `brokers` to answer that has `job` tells of it, by `by`; without one,
    /// the brokers that did not answer.
    pub(crate) async fn holding(
        &self,
        brokers: &[String],
        job: &JobId,
        by: Instant,
    ) -> Result<(String, Arc<Option<Holding>>), Vec<SilentBroker>> {
        let mut asked: FuturesUnordered<_> = brokers
            .iter()
            .map(|name| async move {
                let work = || -> Work<Option<Holding>> {
                    let (hub, name, job) = (self.hub.clone(), name.clone(), job.clone());
                    Box::pin(async move {
                        let client = hub.open().await?;
                        let holding = read_holding(&client, &name, job).await;
                        client.close().await;
                        holding
                    })
                };
                let slow = self.is_slow(name);
                let got = self.jobs.ask(name, job.0.clone(), by, slow, work).await;
                (name.clone(), got)
            })
            .collect();
        let mut silent = Vec::new();
        while let Some((name, got)) = asked.next().await {
            if let Some(holding) = got.value.filter(|h| h.is_some()) {
                return Ok((name, holding));
            }
            silent.extend(got.missing.map(|m| m.of(&name)));
        }
        Err(silent)
    }

    /// The verdicts of `brokers` on `needs` as far as they answer by `by`; a broker that does not
    /// know the question gives none.
    pub(crate) async fn fits(
        &self,
        brokers: &[String],
        needs: &JobNeeds,
        by: Instant,
    ) -> Vec<(String, Got<Vec<RunnerFit>>)> {
        let question = format!("{needs:?}");
        join_all(brokers.iter().map(|name| {
            let question = question.clone();
            async move {
                let work = || -> Work<Vec<RunnerFit>> {
                    let (hub, name, needs) = (self.hub.clone(), name.clone(), needs.clone());
                    Box::pin(async move {
                        let client = hub.open().await?;
                        let reply = read(&client, &name, ReadRequest::Fits { needs }).await;
                        client.close().await;
                        Ok(match reply? {
                            ReadReply::Fits { fits } => fits,
                            _ => Vec::new(),
                        })
                    })
                };
                let slow = self.is_slow(name);
                let got = self.fits.ask(name, question, by, slow, work).await;
                (name.clone(), got)
            }
        }))
        .await
    }

    /// The history reads of a view that is due at `by`.
    pub(crate) fn history(&self, by: Instant) -> DeskHistory<'_> {
        DeskHistory { desk: self, by }
    }

    fn outdate(&self, broker: &str) {
        let only = Some(broker).filter(|b| *b != "hub");
        self.live.outdate(only);
        self.history.outdate(only);
        self.orders.outdate(only);
        self.fits.outdate(only);
    }
}

/// The history of the brokers through the reads of a [`Desk`].
pub(crate) struct DeskHistory<'a> {
    desk: &'a Desk,
    by: Instant,
}

#[async_trait]
impl HistoryReads for DeskHistory<'_> {
    fn is_slow(&self, broker: &str) -> bool {
        self.desk.is_slow(broker)
    }

    async fn read(&self, held: Vec<BrokerHistory>, depth: Depth) -> Vec<Got<BrokerHistory>> {
        join_all(held.into_iter().map(|mut history| async move {
            let broker = history.name().to_string();
            let question = format!("{} {depth:?}", history.question());
            let reads = match history.asks_for_orders() {
                true => &self.desk.orders,
                false => &self.desk.history,
            };
            let work = || -> Work<BrokerHistory> {
                let hub = self.desk.hub.clone();
                Box::pin(async move {
                    let client: IpcClient = hub.open().await?;
                    let filter = StatusFilter::default();
                    let read = history.read_to(&client, &filter, depth).await;
                    client.close().await;
                    read.map(|()| history)
                })
            };
            let slow = self.desk.is_slow(&broker);
            reads.ask(&broker, question, self.by, slow, work).await
        }))
        .await
    }
}

/// The live events of the hub and the late answers of its brokers as one stream; an event of a
/// broker marks the answers kept for it as outdated.
pub(crate) fn with_late_answers(
    desk: Arc<Desk>,
    mut hub: Box<dyn EventStream<DashboardEvent>>,
) -> Box<dyn EventStream<DashboardEvent>> {
    let late = desk.late.subscribe();
    let (relay, events) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = relay.closed() => return,
                event = hub.next() => event,
            };
            let Some(event) = event else {
                return;
            };
            desk.outdate(&event.broker);
            if relay.send(event).await.is_err() {
                return;
            }
        }
    });
    Box::new(Merged { events, late })
}

struct Merged {
    events: mpsc::Receiver<DashboardEvent>,
    late: broadcast::Receiver<String>,
}

#[async_trait]
impl EventStream<DashboardEvent> for Merged {
    async fn next(&mut self) -> Option<DashboardEvent> {
        let broker = tokio::select! {
            event = self.events.recv() => return event,
            late = self.late.recv() => match late {
                Ok(broker) => broker,
                Err(broadcast::error::RecvError::Lagged(_)) => "hub".to_string(),
                Err(broadcast::error::RecvError::Closed) => return self.events.recv().await,
            },
        };
        Some(DashboardEvent {
            broker,
            event: QueueEvent::Unknown,
        })
    }
}

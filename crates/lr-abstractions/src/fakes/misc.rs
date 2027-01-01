use crate::datasource::{
    CancelRequest, DataError, DataSource, EventStream, HistoryWindow, LoadQuery, OrderMoves,
    ProfileEdit, Verdicts,
};
use crate::logsink::{LogSink, Record};
use crate::meter::Meter;
use crate::secrets::{SecretError, SecretSource, SecretValue};
use async_trait::async_trait;
use lr_core::JobId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

/// A secret store in memory; can be locked to make every read `Unavailable`.
#[derive(Default)]
pub struct MemorySecrets {
    values: Mutex<HashMap<String, SecretValue>>,
    locked: Mutex<Option<String>>,
}

impl MemorySecrets {
    /// An empty store.
    pub fn new() -> MemorySecrets {
        MemorySecrets::default()
    }

    /// Sets a secret.
    pub fn insert(&self, name: &str, value: &str) {
        self.values
            .lock()
            .unwrap()
            .insert(name.to_string(), SecretValue::new(value));
    }

    /// Locks the store with `reason`.
    pub fn lock(&self, reason: &str) {
        *self.locked.lock().unwrap() = Some(reason.to_string());
    }
}

#[async_trait]
impl SecretSource for MemorySecrets {
    async fn get(&self, name: &str) -> Result<SecretValue, SecretError> {
        if let Some(reason) = self.locked.lock().unwrap().clone() {
            return Err(SecretError::Unavailable {
                name: name.to_string(),
                reason,
            });
        }
        self.values
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| SecretError::NotFound(name.to_string()))
    }
}

/// A log sink in memory; when bounded it drops and counts what does not fit, like a real
/// sink with a full buffer.
pub struct MemoryLogSink {
    records: Mutex<Vec<Record>>,
    capacity: Option<usize>,
    dropped: Mutex<u64>,
    changed: watch::Sender<u64>,
}

impl Default for MemoryLogSink {
    fn default() -> MemoryLogSink {
        MemoryLogSink {
            records: Mutex::default(),
            capacity: None,
            dropped: Mutex::default(),
            changed: watch::channel(0).0,
        }
    }
}

impl MemoryLogSink {
    /// An unbounded sink.
    pub fn new() -> MemoryLogSink {
        MemoryLogSink::default()
    }

    /// A sink keeping at most `capacity` records.
    pub fn bounded(capacity: usize) -> MemoryLogSink {
        MemoryLogSink {
            capacity: Some(capacity),
            ..MemoryLogSink::default()
        }
    }

    /// Records kept so far.
    pub fn records(&self) -> Vec<Record> {
        self.records.lock().unwrap().clone()
    }

    /// A receiver that is woken after every record written, kept or dropped.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

impl LogSink for MemoryLogSink {
    fn write(&self, record: &Record) {
        let mut records = self.records.lock().unwrap();
        if self.capacity.is_some_and(|c| records.len() >= c) {
            *self.dropped.lock().unwrap() += 1;
        } else {
            records.push(record.clone());
        }
        drop(records);
        self.changed.send_modify(|n| *n += 1);
    }

    fn dropped(&self) -> u64 {
        *self.dropped.lock().unwrap()
    }
}

/// One update a [`MemoryMeter`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum MeterUpdate {
    /// A counter increment.
    Add(String, Vec<(String, String)>, u64),
    /// A gauge value.
    Set(String, Vec<(String, String)>, f64),
    /// A histogram observation.
    Observe(String, Vec<(String, String)>, f64),
    /// Series with this label value forgotten.
    Forget(String, String),
    /// Series carrying all these labels forgotten.
    ForgetSeries(Vec<(String, String)>),
}

/// A meter in memory: keeps every update in arrival order, accepts any name.
pub struct MemoryMeter {
    updates: Mutex<Vec<MeterUpdate>>,
    changed: watch::Sender<u64>,
}

impl Default for MemoryMeter {
    fn default() -> MemoryMeter {
        MemoryMeter {
            updates: Mutex::default(),
            changed: watch::channel(0).0,
        }
    }
}

impl MemoryMeter {
    /// An empty meter.
    pub fn new() -> MemoryMeter {
        MemoryMeter::default()
    }

    /// A receiver that is woken after every update received.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn record(&self, update: MeterUpdate) {
        self.updates.lock().unwrap().push(update);
        self.changed.send_modify(|n| *n += 1);
    }

    /// Updates received so far.
    pub fn updates(&self) -> Vec<MeterUpdate> {
        self.updates.lock().unwrap().clone()
    }

    fn replay<T>(
        &self,
        name: &str,
        labels: &[(&str, &str)],
        start: T,
        step: impl Fn(T, &MeterUpdate) -> T,
        reset: impl Fn() -> T,
    ) -> T {
        let want = sorted(owned(labels));
        let mut acc = start;
        for u in self.updates() {
            match &u {
                MeterUpdate::Forget(k, v) if want.iter().any(|(wk, wv)| wk == k && wv == v) => {
                    acc = reset();
                }
                MeterUpdate::ForgetSeries(pairs) if pairs.iter().all(|p| want.contains(p)) => {
                    acc = reset();
                }
                MeterUpdate::Add(n, l, _)
                | MeterUpdate::Set(n, l, _)
                | MeterUpdate::Observe(n, l, _)
                    if n == name && sorted(l.clone()) == want =>
                {
                    acc = step(acc, &u);
                }
                _ => {}
            }
        }
        acc
    }

    /// The last value set on gauge `name` with exactly `labels` (in any order); `None` when
    /// never set or forgotten since.
    pub fn gauge(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
        let step = |acc, u: &MeterUpdate| match u {
            MeterUpdate::Set(_, _, v) => Some(*v),
            _ => acc,
        };
        self.replay(name, labels, None, step, || None)
    }

    /// The total added to counter `name` with exactly `labels` since it was last forgotten.
    pub fn counter(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
        let step = |acc: u64, u: &MeterUpdate| match u {
            MeterUpdate::Add(_, _, d) => acc.saturating_add(*d),
            _ => acc,
        };
        self.replay(name, labels, 0, step, || 0)
    }

    /// Observations of histogram `name` with exactly `labels` since it was last forgotten.
    pub fn observed(&self, name: &str, labels: &[(&str, &str)]) -> Vec<f64> {
        let step = |mut acc: Vec<f64>, u: &MeterUpdate| {
            if let MeterUpdate::Observe(_, _, v) = u {
                acc.push(*v);
            }
            acc
        };
        self.replay(name, labels, Vec::new(), step, Vec::new)
    }

    /// Every distinct metric name updated so far.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .updates()
            .into_iter()
            .filter_map(|u| match u {
                MeterUpdate::Add(n, ..) | MeterUpdate::Set(n, ..) | MeterUpdate::Observe(n, ..) => {
                    Some(n)
                }
                MeterUpdate::Forget(..) | MeterUpdate::ForgetSeries(..) => None,
            })
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Every label `(key, value)` pair of every update so far.
    pub fn label_pairs(&self) -> Vec<(String, String)> {
        self.updates()
            .into_iter()
            .flat_map(|u| match u {
                MeterUpdate::Add(_, l, _)
                | MeterUpdate::Set(_, l, _)
                | MeterUpdate::Observe(_, l, _) => l,
                MeterUpdate::Forget(..) | MeterUpdate::ForgetSeries(..) => Vec::new(),
            })
            .collect()
    }
}

fn sorted(mut labels: Vec<(String, String)>) -> Vec<(String, String)> {
    labels.sort();
    labels
}

fn owned(labels: &[(&str, &str)]) -> Vec<(String, String)> {
    labels
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

impl Meter for MemoryMeter {
    fn add(&self, name: &str, labels: &[(&str, &str)], delta: u64) {
        let update = MeterUpdate::Add(name.to_string(), owned(labels), delta);
        self.record(update);
    }

    fn set(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        let update = MeterUpdate::Set(name.to_string(), owned(labels), value);
        self.record(update);
    }

    fn observe(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        let update = MeterUpdate::Observe(name.to_string(), owned(labels), value);
        self.record(update);
    }

    fn forget(&self, label: &str, value: &str) {
        let update = MeterUpdate::Forget(label.to_string(), value.to_string());
        self.record(update);
    }

    fn forget_series(&self, labels: &[(&str, &str)]) {
        let update = MeterUpdate::ForgetSeries(owned(labels));
        self.record(update);
    }
}

struct Feed<S, E, F> {
    snapshot: S,
    subscribers: Vec<mpsc::UnboundedSender<E>>,
    logs: HashMap<JobId, Vec<u8>>,
    fits: HashMap<JobId, Verdicts<F>>,
    explained: Vec<JobId>,
    cancels: Vec<(JobId, CancelRequest)>,
    pages: Vec<HistoryWindow>,
    load: Option<serde_json::Value>,
    loads: Vec<LoadQuery>,
    moves: OrderMoves,
    unavailable: Option<String>,
    profiles: Option<serde_json::Value>,
    projects_asked: Vec<Option<String>>,
    profile_fits: HashMap<(String, String), Verdicts<F>>,
    runs_asked: Vec<(String, String, u64, Option<u64>)>,
    edits: Vec<ProfileEdit>,
    forgotten: Vec<String>,
    speeds: Option<serde_json::Value>,
    speed_calls: Vec<String>,
}

/// A data source serving a settable snapshot, published events, logs, runner verdicts of type
/// `F` and recorded cancels.
pub struct FakeDataSource<S, E, F = ()> {
    feed: Arc<Mutex<Feed<S, E, F>>>,
}

impl<S: Clone + Send + 'static, E: Clone + Send + 'static, F: Clone + Send + 'static>
    FakeDataSource<S, E, F>
{
    /// A source serving `snapshot`.
    pub fn new(snapshot: S) -> FakeDataSource<S, E, F> {
        FakeDataSource {
            feed: Arc::new(Mutex::new(Feed {
                snapshot,
                subscribers: Vec::new(),
                logs: HashMap::new(),
                fits: HashMap::new(),
                explained: Vec::new(),
                cancels: Vec::new(),
                pages: Vec::new(),
                load: None,
                loads: Vec::new(),
                moves: OrderMoves::default(),
                unavailable: None,
                profiles: None,
                projects_asked: Vec::new(),
                profile_fits: HashMap::new(),
                runs_asked: Vec::new(),
                edits: Vec::new(),
                forgotten: Vec::new(),
                speeds: None,
                speed_calls: Vec::new(),
            })),
        }
    }

    /// Makes `load` answer `report`; without it `load` keeps the default of the trait.
    pub fn with_load(self, report: serde_json::Value) -> FakeDataSource<S, E, F> {
        self.feed.lock().unwrap().load = Some(report);
        self
    }

    /// Makes `profiles` answer `page` and accepts edits.
    pub fn set_profiles(&self, page: serde_json::Value) {
        self.feed.lock().unwrap().profiles = Some(page);
    }

    /// Makes `speeds` and `measure_speeds` answer `table` and accepts values.
    pub fn set_speeds(&self, table: serde_json::Value) {
        self.feed.lock().unwrap().speeds = Some(table);
    }

    /// The measurements and values asked for so far: `measure`, `set <runner> <value>` or
    /// `clear <runner>`.
    pub fn speed_calls(&self) -> Vec<String> {
        self.feed.lock().unwrap().speed_calls.clone()
    }

    /// Makes `profile_fits` answer `verdicts` for `profile` of `project`.
    pub fn set_profile_fits(&self, project: &str, profile: &str, verdicts: Verdicts<F>) {
        let key = (project.to_string(), profile.to_string());
        self.feed.lock().unwrap().profile_fits.insert(key, verdicts);
    }

    /// The projects asked for through `profiles`, in order.
    pub fn projects_asked(&self) -> Vec<Option<String>> {
        self.feed.lock().unwrap().projects_asked.clone()
    }

    /// The runs asked for through `profile_runs`, in order: project, profile, offset and limit.
    pub fn runs_asked(&self) -> Vec<(String, String, u64, Option<u64>)> {
        self.feed.lock().unwrap().runs_asked.clone()
    }

    /// The profile edits made so far.
    pub fn edits(&self) -> Vec<ProfileEdit> {
        self.feed.lock().unwrap().edits.clone()
    }

    /// The projects forgotten so far.
    pub fn forgotten(&self) -> Vec<String> {
        self.feed.lock().unwrap().forgotten.clone()
    }

    /// Sets the way that `moves` answers for every job.
    pub fn set_moves(&self, moves: OrderMoves) {
        self.feed.lock().unwrap().moves = moves;
    }

    /// The load queries asked for so far, in order.
    pub fn loads(&self) -> Vec<LoadQuery> {
        self.feed.lock().unwrap().loads.clone()
    }

    /// Replaces the snapshot.
    pub fn set_snapshot(&self, snapshot: S) {
        self.feed.lock().unwrap().snapshot = snapshot;
    }

    /// Sends `event` to every live subscriber.
    pub fn publish(&self, event: E) {
        self.feed
            .lock()
            .unwrap()
            .subscribers
            .retain(|s| s.send(event.clone()).is_ok());
    }

    /// Sets the saved log of a job.
    pub fn set_log(&self, job: JobId, log: Vec<u8>) {
        self.feed.lock().unwrap().logs.insert(job, log);
    }

    /// Sets the runner verdicts of a job; `None` stands for a broker that gives none.
    pub fn set_fits(&self, job: JobId, fits: Option<Vec<F>>) {
        self.set_verdicts(job, fits.into());
    }

    /// Sets the whole answer about the runners of a job.
    pub fn set_verdicts(&self, job: JobId, verdicts: Verdicts<F>) {
        self.feed.lock().unwrap().fits.insert(job, verdicts);
    }

    /// The jobs whose verdicts were asked for so far, in order.
    pub fn explained(&self) -> Vec<JobId> {
        self.feed.lock().unwrap().explained.clone()
    }

    /// Makes every call fail with `Unavailable(reason)`, or serve again with `None`.
    pub fn set_unavailable(&self, reason: Option<String>) {
        self.feed.lock().unwrap().unavailable = reason;
    }

    /// The history windows asked for so far through `snapshot_page`.
    pub fn pages(&self) -> Vec<HistoryWindow> {
        self.feed.lock().unwrap().pages.clone()
    }

    /// Cancels requested so far.
    pub fn cancels(&self) -> Vec<(JobId, CancelRequest)> {
        self.feed.lock().unwrap().cancels.clone()
    }

    fn check(&self) -> Result<(), DataError> {
        match &self.feed.lock().unwrap().unavailable {
            Some(r) => Err(DataError::Unavailable(r.clone())),
            None => Ok(()),
        }
    }
}

struct ChannelStream<E>(mpsc::UnboundedReceiver<E>);

#[async_trait]
impl<E: Send> EventStream<E> for ChannelStream<E> {
    async fn next(&mut self) -> Option<E> {
        self.0.recv().await
    }
}

#[async_trait]
impl<S, E, F> DataSource for FakeDataSource<S, E, F>
where
    S: Clone + Send + 'static,
    E: Clone + Send + 'static,
    F: Clone + Send + 'static,
{
    type Snapshot = S;
    type Event = E;
    type Verdict = F;

    async fn snapshot(&self) -> Result<S, DataError> {
        self.check()?;
        Ok(self.feed.lock().unwrap().snapshot.clone())
    }

    async fn snapshot_page(&self, history: HistoryWindow) -> Result<S, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        feed.pages.push(history);
        Ok(feed.snapshot.clone())
    }

    async fn subscribe(&self) -> Result<Box<dyn EventStream<E>>, DataError> {
        self.check()?;
        let (tx, rx) = mpsc::unbounded_channel();
        self.feed.lock().unwrap().subscribers.push(tx);
        Ok(Box::new(ChannelStream(rx)))
    }

    async fn profiles(&self, project: Option<String>) -> Result<serde_json::Value, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        feed.projects_asked.push(project);
        feed.profiles
            .clone()
            .ok_or_else(|| DataError::Unavailable("no profiles".into()))
    }

    async fn profile_fits(&self, project: &str, profile: &str) -> Result<Verdicts<F>, DataError> {
        self.check()?;
        let key = (project.to_string(), profile.to_string());
        let feed = self.feed.lock().unwrap();
        feed.profile_fits
            .get(&key)
            .cloned()
            .ok_or(DataError::NotFound)
    }

    async fn profile_runs(
        &self,
        project: &str,
        profile: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<S, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        feed.runs_asked
            .push((project.into(), profile.into(), offset, limit));
        Ok(feed.snapshot.clone())
    }

    async fn speeds(&self) -> Result<serde_json::Value, DataError> {
        self.check()?;
        let feed = self.feed.lock().unwrap();
        feed.speeds
            .clone()
            .ok_or_else(|| DataError::Unavailable("no speeds".into()))
    }

    async fn measure_speeds(&self) -> Result<serde_json::Value, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        feed.speed_calls.push("measure".into());
        feed.speeds
            .clone()
            .ok_or_else(|| DataError::Unavailable("no speeds".into()))
    }

    async fn set_speed(&self, runner: &str, value: Option<f64>) -> Result<(), DataError> {
        self.check()?;
        let call = match value {
            Some(value) => format!("set {runner} {value}"),
            None => format!("clear {runner}"),
        };
        self.feed.lock().unwrap().speed_calls.push(call);
        Ok(())
    }

    async fn set_profile_value(&self, edit: ProfileEdit) -> Result<(), DataError> {
        self.check()?;
        self.feed.lock().unwrap().edits.push(edit);
        Ok(())
    }

    async fn forget_project(&self, project: &str) -> Result<(), DataError> {
        self.check()?;
        self.feed.lock().unwrap().forgotten.push(project.into());
        Ok(())
    }

    async fn log(&self, job: &JobId) -> Result<Vec<u8>, DataError> {
        self.check()?;
        self.feed
            .lock()
            .unwrap()
            .logs
            .get(job)
            .cloned()
            .ok_or(DataError::NotFound)
    }

    async fn explain(&self, job: &JobId) -> Result<Verdicts<F>, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        feed.explained.push(job.clone());
        feed.fits.get(job).cloned().ok_or(DataError::NotFound)
    }

    async fn moves(&self, _job: &JobId, _client_label: &str) -> Result<OrderMoves, DataError> {
        self.check()?;
        Ok(self.feed.lock().unwrap().moves.clone())
    }

    async fn load(&self, query: LoadQuery) -> Result<serde_json::Value, DataError> {
        self.check()?;
        let mut feed = self.feed.lock().unwrap();
        let Some(report) = feed.load.clone() else {
            return Err(DataError::Unavailable(
                "statistics are not served by this source".into(),
            ));
        };
        feed.loads.push(query);
        Ok(report)
    }

    async fn cancel(&self, job: &JobId, request: CancelRequest) -> Result<(), DataError> {
        self.check()?;
        self.feed
            .lock()
            .unwrap()
            .cancels
            .push((job.clone(), request));
        Ok(())
    }
}

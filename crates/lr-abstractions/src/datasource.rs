use async_trait::async_trait;
use lr_core::JobId;
use std::fmt;

/// A stream of live events; `None` once the source is gone.
#[async_trait]
pub trait EventStream<E>: Send {
    /// The next event.
    async fn next(&mut self) -> Option<E>;
}

/// A cancel requested from the dashboard; it counts as `--force` and is recorded as
/// `dashboard:<OS user>` with the reason from the dialog (spec 9.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelRequest {
    /// Who cancels, for example `dashboard:alex`.
    pub actor: String,
    /// Reason typed in the dialog.
    pub reason: Option<String>,
}

/// The way of an order that changed brokers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrderMoves {
    /// The brokers that gave the order back, the earliest first.
    pub from: Vec<String>,
    /// Whether some broker did not answer, so that a move may be missing.
    pub partial: bool,
}

/// The verdicts on a job as far as the brokers gave them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdicts<V> {
    /// The verdict of every runner of the brokers that answered; `None` when none was given.
    pub fits: Option<Vec<V>>,
    /// The brokers whose answer is still awaited; a live event of the broker announces it.
    pub pending: Vec<String>,
    /// The brokers that gave no answer.
    pub unanswered: Vec<String>,
    /// What the verdicts leave out, when they leave something out.
    pub note: Option<String>,
}

impl<V> From<Option<Vec<V>>> for Verdicts<V> {
    fn from(fits: Option<Vec<V>>) -> Verdicts<V> {
        Verdicts {
            fits,
            pending: Vec::new(),
            unanswered: Vec::new(),
            note: None,
        }
    }
}

/// Which finished runs the history shows; an unset field does not narrow it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistorySearch {
    /// Substring, in any case, of the job, project, labels, profile, directory, runner, broker,
    /// wait reason or note of a run.
    pub text: Option<String>,
    /// Substring of the project.
    pub project: Option<String>,
    /// Exactly this project, by the name its runs carry.
    pub exact_project: Option<String>,
    /// Exactly this profile.
    pub exact_profile: Option<String>,
    /// Source kind: `session` or `github`.
    pub source: Option<String>,
    /// Substring of the `--as` label.
    pub label: Option<String>,
    /// Substring of the runner name as it is shown.
    pub runner: Option<String>,
    /// Exactly this zone: `local`, `shared`, `lan` or `remote`.
    pub zone: Option<String>,
    /// Exactly this broker.
    pub broker: Option<String>,
    /// Exactly this result: `passed`, `failed`, `timeout`, `cancelled`, `rejected`,
    /// `moved` or `lost`.
    pub result: Option<String>,
    /// Only runs queued within this many seconds before now.
    pub period_s: Option<u64>,
}

/// Which part of the history a snapshot carries: `limit` runs from run number `offset` (from 0,
/// newest first) of the runs `search` matches. The default is the first page of the source's
/// own size of all runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryWindow {
    /// Runs to skip.
    pub offset: u64,
    /// Runs to carry; the source's default size when `None`.
    pub limit: Option<u64>,
    /// Which runs the history shows.
    pub search: HistorySearch,
}

/// What the load tab asks for: the last `period_s` seconds, optionally of one broker, one runner
/// or one client.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadQuery {
    /// Length of the window that ends now, in seconds.
    pub period_s: u64,
    /// Only this broker.
    pub broker: Option<String>,
    /// Only this runner.
    pub runner: Option<String>,
    /// Only this client key.
    pub client: Option<String>,
}

/// A change of one hub value from the profiles tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEdit {
    /// The key of the project.
    pub project: String,
    /// The profile.
    pub profile: String,
    /// `timeout_s`, `mem_mb`, `cpu` or `disk_mb`.
    pub key: String,
    /// The new value as typed, a number or for `timeout_s` and `cpu` a formula of `speed`;
    /// `None` returns the repository one.
    pub value: Option<String>,
}

/// Why the data source could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataError {
    /// No such job, or it is not visible to this client.
    NotFound,
    /// The data cannot be read now (all brokers unreachable).
    Unavailable(String),
    /// The broker refused the action (not this client's order).
    Refused(String),
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataError::NotFound => f.write_str("not found"),
            DataError::Unavailable(r) => write!(f, "unavailable: {r}"),
            DataError::Refused(r) => write!(f, "refused: {r}"),
        }
    }
}

impl std::error::Error for DataError {}

/// The one interface the dashboard server and page read through (spec 9.3), implemented by
/// the hub from the broker APIs, its outbox and its log copies.
///
/// The view types are associated types so this crate does not define the API views, which
/// belong to the protocol crate: the snapshot carries everything the page shows (queue,
/// running jobs and steps, runners, history, stats, known brokers with stale marks, orders in
/// the outbox) and events carry its live updates. Cancel is the only action (spec 9.4).
#[async_trait]
pub trait DataSource: Send + Sync {
    /// Everything the page shows at this moment.
    type Snapshot: Send;
    /// One live update.
    type Event: Send;
    /// The verdict of one runner on a job: fits or does not fit, and why.
    type Verdict: Send;

    /// A fresh snapshot.
    async fn snapshot(&self) -> Result<Self::Snapshot, DataError>;

    /// A fresh snapshot whose history is the part `history` names. A source that cannot page
    /// serves its first page, which is what this default does.
    async fn snapshot_page(&self, history: HistoryWindow) -> Result<Self::Snapshot, DataError> {
        let _ = history;
        self.snapshot().await
    }

    /// Live updates from now on, for one subscriber (one SSE connection).
    async fn subscribe(&self) -> Result<Box<dyn EventStream<Self::Event>>, DataError>;

    /// The saved log of a job (from the broker, else the hub's copy).
    async fn log(&self, job: &JobId) -> Result<Vec<u8>, DataError>;

    /// The verdict of every runner on `job`, as the runners are now; without verdicts when the
    /// broker that has the job gives none (an older broker, or a reader who may not see the
    /// fields of the order) or is still awaited, [`DataError::NotFound`] when no reachable
    /// broker has the job.
    async fn explain(&self, job: &JobId) -> Result<Verdicts<Self::Verdict>, DataError>;

    /// The brokers that gave `job` of the client `client_label` back to be placed at another one,
    /// the earliest first. A source that keeps no moves gives none, which this default does.
    async fn moves(&self, job: &JobId, client_label: &str) -> Result<OrderMoves, DataError> {
        let _ = (job, client_label);
        Ok(OrderMoves::default())
    }

    /// The load of the last `query.period_s` seconds as the JSON the load tab shows. A source
    /// that does not serve statistics answers [`DataError::Unavailable`], which this default does.
    async fn load(&self, query: LoadQuery) -> Result<serde_json::Value, DataError> {
        let _ = query;
        Err(DataError::Unavailable(
            "statistics are not served by this source".into(),
        ))
    }

    /// The verdict of every runner, as the runners are now, on an order of `profile` of
    /// `project`, without the values of its arguments. A source that does not serve profiles
    /// answers [`DataError::Unavailable`], which this default does.
    async fn profile_fits(
        &self,
        project: &str,
        profile: &str,
    ) -> Result<Verdicts<Self::Verdict>, DataError> {
        let _ = (project, profile);
        Err(DataError::Unavailable(
            "profiles are not served by this source".into(),
        ))
    }

    /// A snapshot whose history is the finished runs of `profile` of `project` over all brokers,
    /// newest first: `limit` of them (the source's own size without it) from run number `offset`;
    /// it carries no live jobs. A source that does not serve profiles answers
    /// [`DataError::Unavailable`], which this default does.
    async fn profile_runs(
        &self,
        project: &str,
        profile: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<Self::Snapshot, DataError> {
        let _ = (project, profile, offset, limit);
        Err(DataError::Unavailable(
            "profiles are not served by this source".into(),
        ))
    }

    /// The profiles of `project` (of the first known project without one) as the JSON the
    /// profiles tab shows. A source that does not serve them answers [`DataError::Unavailable`],
    /// which this default does.
    async fn profiles(&self, project: Option<String>) -> Result<serde_json::Value, DataError> {
        let _ = project;
        Err(DataError::Unavailable(
            "profiles are not served by this source".into(),
        ))
    }

    /// The speeds of the runners, measured and set by hand.
    async fn speeds(&self) -> Result<serde_json::Value, DataError> {
        Err(DataError::Unavailable(
            "speeds are not served by this source".into(),
        ))
    }

    /// Queues a measurement of every runner and this machine and returns the speeds known now.
    async fn measure_speeds(&self) -> Result<serde_json::Value, DataError> {
        Err(DataError::Unavailable(
            "speeds are not served by this source".into(),
        ))
    }

    /// Sets the speed of `runner` (`broker:runner`) by hand, or with `None` removes it.
    async fn set_speed(&self, runner: &str, value: Option<f64>) -> Result<(), DataError> {
        let _ = (runner, value);
        Err(DataError::Unavailable(
            "speeds are not served by this source".into(),
        ))
    }

    /// Sets or resets one hub value of a profile.
    async fn set_profile_value(&self, edit: ProfileEdit) -> Result<(), DataError> {
        let _ = edit;
        Err(DataError::Unavailable(
            "profiles are not served by this source".into(),
        ))
    }

    /// Removes a project from the list of the profiles tab, with the values the hub sets for it.
    async fn forget_project(&self, project: &str) -> Result<(), DataError> {
        let _ = project;
        Err(DataError::Unavailable(
            "profiles are not served by this source".into(),
        ))
    }

    /// Cancels a job of this hub's key.
    async fn cancel(&self, job: &JobId, request: CancelRequest) -> Result<(), DataError>;
}

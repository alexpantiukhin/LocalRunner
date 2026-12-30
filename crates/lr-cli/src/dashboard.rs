//! `dashboard` (spec 9): the loopback page over a [`DataSource`] that reads the hub through its
//! CLI channel and builds the [`DashboardSnapshot`] model from the brokers' answers. The URL
//! carries the launch token, so it is printed to the terminal only and never logged. The
//! dashboard runs in a background process of its own; a repeated `dashboard` asks it for a link
//! with a new token on its local channel ([`crate::dashboard_channel`]).

use crate::commands::history_cmd::moves_of;
use crate::commands::jobs::hub;
use crate::commands::log_cmd::cli_redactor;
use crate::commands::view::{known_brokers, read, read_all};
use crate::dashboard_history::{history_slice, retain_history};
pub use crate::dashboard_model::{
    add_hub_orders, build_snapshot, build_snapshot_page, detail_of, finished_page, finished_runs,
    hub_orders, keep_last_known, HISTORY_LIMIT, ORDERS_WAIT,
};
use crate::dashboard_model::{
    add_newer_orders, assemble, available, now, number_queue, shown_queue_order,
};
use crate::dashboard_reads::{with_late_answers, Desk};
use crate::ipc_client::IpcClient;
use crate::load_model::build_load;
use crate::paths::Layout;
use crate::profile_card::needs_of;
use crate::profiles_page::profile_of;
use async_trait::async_trait;
use futures_util::future::join_all;
use lr_abstractions::{
    CancelRequest, DataError, DataSource, EventStream, HistorySearch, HistoryWindow, LoadQuery,
    OrderMoves, ProfileEdit, Verdicts,
};
use lr_core::{recorded_project, JobId};
use lr_dashboard::{Dashboard, DashboardOptions, LOG_TAIL_BYTES};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CancelTarget, CliReply, CliRequest, DashboardEvent, DashboardSnapshot,
    QueueEvent, ReadReply, ReadRequest, RunnerFit, SilentBroker, StatusFilter,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// How often the page is told to refresh when the hub does not relay its brokers' events (a
/// hub older than [`CliRequest::Events`]).
pub const REFRESH: Duration = Duration::from_secs(2);

/// How long the dashboard waits for the hub to open its event stream.
pub const EVENTS_WAIT: Duration = Duration::from_secs(5);

/// Opens connections to the CLI channel of a hub.
#[async_trait]
pub trait HubDial: Send + Sync {
    /// A new connection.
    async fn open(&self) -> Result<IpcClient, String>;
}

struct LayoutHub(Layout);

#[async_trait]
impl HubDial for LayoutHub {
    async fn open(&self) -> Result<IpcClient, String> {
        hub(&self.0).await
    }
}

/// How long a view of the dashboard waits for the brokers: what has not come by then is named in
/// the view and added when it comes.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(1);

/// The dashboard's data from the hub of this OS user.
pub struct HubSource {
    layout: Layout,
    hub: Arc<dyn HubDial>,
    desk: Arc<Desk>,
    last: std::sync::Mutex<Option<DashboardSnapshot>>,
}

impl HubSource {
    /// Data from the hub of `layout`.
    pub fn new(layout: Layout) -> HubSource {
        let hub = Arc::new(LayoutHub(layout.clone()));
        HubSource::with_dial(layout, hub)
    }

    /// As [`HubSource::new`], reaching the hub through `hub`.
    pub fn with_dial(layout: Layout, hub: Arc<dyn HubDial>) -> HubSource {
        HubSource {
            layout,
            desk: Arc::new(Desk::new(hub.clone())),
            hub,
            last: std::sync::Mutex::new(None),
        }
    }

    async fn brokers_by_speed(&self, client: &IpcClient) -> Result<Vec<BrokerStatus>, DataError> {
        let mut brokers = known_brokers(client).await.map_err(unavailable)?;
        brokers.sort_by_key(|b| self.desk.is_slow(&b.name));
        Ok(brokers)
    }
}

fn unavailable(e: impl ToString) -> DataError {
    DataError::Unavailable(e.to_string())
}

/// The last [`LOG_TAIL_BYTES`] of a log copy as whole lines with the registered secrets of
/// `redactor` masked: a line cut by the start of the tail is left out, so a secret it carried
/// cannot pass half-masked.
pub fn masked_tail(bytes: &[u8], redactor: &Redactor) -> Vec<u8> {
    let start = bytes.len().saturating_sub(LOG_TAIL_BYTES);
    let mut tail = &bytes[start..];
    if start > 0 && bytes[start - 1] != b'\n' {
        let skip = tail
            .iter()
            .position(|b| *b == b'\n')
            .map_or(tail.len(), |i| i + 1);
        tail = &tail[skip..];
    }
    redactor
        .redact_job_text(&String::from_utf8_lossy(tail))
        .into_bytes()
}

struct Ticks;

#[async_trait]
impl EventStream<DashboardEvent> for Ticks {
    async fn next(&mut self) -> Option<DashboardEvent> {
        tokio::time::sleep(REFRESH).await;
        Some(DashboardEvent {
            broker: "hub".into(),
            event: QueueEvent::Unknown,
        })
    }
}

struct HubEvents(IpcClient);

#[async_trait]
impl EventStream<DashboardEvent> for HubEvents {
    async fn next(&mut self) -> Option<DashboardEvent> {
        loop {
            match self.0.recv::<CliReply>().await.ok()? {
                CliReply::Event(e) => return Some(e),
                CliReply::Error(_) => return None,
                _ => {}
            }
        }
    }
}

/// The live events of the hub of `layout` (spec 9.3): its brokers' queue and runner events,
/// each masked by its broker for this hub's key. A hub that does not open the stream within
/// [`EVENTS_WAIT`] (one older than [`CliRequest::Events`] ignores it) gives refresh ticks
/// every [`REFRESH`] instead.
pub async fn hub_events(
    layout: &Layout,
) -> Result<Box<dyn EventStream<DashboardEvent>>, DataError> {
    events_of(hub(layout).await.map_err(unavailable)?).await
}

async fn events_of(client: IpcClient) -> Result<Box<dyn EventStream<DashboardEvent>>, DataError> {
    let opened = tokio::time::timeout(EVENTS_WAIT, client.call::<_, CliReply>(&CliRequest::Events));
    match opened.await {
        Ok(Ok(CliReply::Watching)) => Ok(Box::new(HubEvents(client))),
        Ok(Err(e)) => Err(unavailable(e)),
        _ => {
            client.close().await;
            Ok(Box::new(Ticks))
        }
    }
}

/// The log copy of `job` for the page: from the directory of the run a reachable broker
/// knows, else the copy the hub keeps for its own active order; masked by `redactor`.
pub async fn log_copy(
    client: &IpcClient,
    job: &JobId,
    redactor: &Redactor,
) -> Result<Vec<u8>, DataError> {
    let brokers = known_brokers(client).await.map_err(unavailable)?;
    log_copy_from(client, &brokers, job, redactor).await
}

async fn log_copy_from(
    client: &IpcClient,
    brokers: &[BrokerStatus],
    job: &JobId,
    redactor: &Redactor,
) -> Result<Vec<u8>, DataError> {
    let safe = !job.0.is_empty()
        && job.0.len() <= 64
        && job.0.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !safe {
        return Err(DataError::NotFound);
    }
    for b in brokers.iter().filter(|b| b.available) {
        let req = ReadRequest::HistoryShow {
            job: job.clone(),
            client: None,
        };
        if let Ok(ReadReply::Job(d)) = read(client, &b.name, req).await {
            let Some(cwd) = d.cwd else {
                return Err(DataError::NotFound);
            };
            let dir = std::path::Path::new(&cwd);
            if !clean_absolute(dir) {
                return Err(DataError::NotFound);
            }
            let path = dir.join("temp").join("runner").join(format!("{job}.log"));
            let bytes = std::fs::read(&path).map_err(|_| DataError::NotFound)?;
            return Ok(masked_tail(&bytes, redactor));
        }
    }
    let order = hub_orders(client)
        .await
        .into_iter()
        .find(|o| &o.summary.job == job);
    let Some(path) = order.and_then(|o| o.log) else {
        return Err(DataError::NotFound);
    };
    let path = std::path::Path::new(&path);
    let named = path.file_name() == Some(std::ffi::OsStr::new(&format!("{job}.log")));
    if !named || !clean_absolute(path) {
        return Err(DataError::NotFound);
    }
    let bytes = std::fs::read(path).map_err(|_| DataError::NotFound)?;
    Ok(masked_tail(&bytes, redactor))
}

/// The verdict of one runner on a job, with the broker that judged it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FitRow {
    /// The broker whose runner this is.
    pub broker: String,
    /// The verdict.
    #[serde(flatten)]
    pub fit: RunnerFit,
}

fn rows_of(broker: &str, fits: Vec<RunnerFit>) -> Vec<FitRow> {
    fits.into_iter()
        .map(|fit| FitRow {
            broker: broker.to_string(),
            fit,
        })
        .collect()
}

/// The verdict of every runner of every reachable broker, in every zone, on `job`: the first
/// reachable broker that has the job gives its requirements, and every reachable broker judges
/// its own runners by them. When the requirements are not given (an older broker, or this hub
/// may not see the fields of the order) or no broker answers the judgement, the verdict is the
/// one the broker that has the job gives, `None` when it gives none.
pub async fn fits_of(client: &IpcClient, job: &JobId) -> Result<Option<Vec<FitRow>>, DataError> {
    let brokers = known_brokers(client).await.map_err(unavailable)?;
    let reachable = available(&brokers);
    let mut holder = None;
    for name in &reachable {
        let req = ReadRequest::Explain {
            job: job.clone(),
            client: None,
        };
        if let Ok(ReadReply::Explain { fits, .. }) = read(client, name, req).await {
            holder = Some((name.clone(), fits));
            break;
        }
    }
    let Some((holder, own)) = holder else {
        return Err(DataError::NotFound);
    };
    let shown = ReadRequest::HistoryShow {
        job: job.clone(),
        client: None,
    };
    if let Ok(ReadReply::Job(detail)) = read(client, &holder, shown).await {
        if let Some(needs) = detail.needs {
            let asked = reachable.iter().map(|name| {
                let needs = needs.clone();
                (name.clone(), ReadRequest::Fits { needs })
            });
            let answers = read_all(client, asked.collect()).await;
            let mut rows = Vec::new();
            for (name, answer) in reachable.iter().zip(answers) {
                if let Ok(ReadReply::Fits { fits }) = answer {
                    rows.extend(rows_of(name, fits));
                }
            }
            if !rows.is_empty() {
                return Ok(Some(rows));
            }
        }
    }
    Ok(own.map(|fits| rows_of(&holder, fits)))
}

fn verdicts(fits: Option<Vec<FitRow>>, silent: Vec<SilentBroker>) -> Verdicts<FitRow> {
    let (pending, unanswered) = silent.into_iter().partition(|s: &SilentBroker| s.pending);
    let names = |list: Vec<SilentBroker>| list.into_iter().map(|s| s.broker).collect();
    Verdicts {
        fits,
        pending: names(pending),
        unanswered: names(unanswered),
        note: None,
    }
}

/// A platform and why a runner does not take the profile on it.
type OnPlatform = (Option<String>, Vec<String>);

/// The verdicts of one broker on a profile for each of its platforms as one list: a runner that
/// takes the profile on some platform fits, the others say why on each. `silent` are the
/// platforms the broker gave no verdicts for, with what is known of them.
fn on_any_platform(
    verdicts: Vec<(Option<String>, Vec<RunnerFit>)>,
    silent: &[OnPlatform],
) -> Vec<RunnerFit> {
    let mut out: Vec<(RunnerFit, Vec<OnPlatform>)> = Vec::new();
    for (platform, fits) in verdicts {
        for fit in fits {
            let reasons = (platform.clone(), fit.reasons.clone());
            match out.iter_mut().find(|(known, _)| known.runner == fit.runner) {
                Some((known, all)) => {
                    known.fits |= fit.fits;
                    all.push(reasons);
                }
                None => out.push((fit, vec![reasons])),
            }
        }
    }
    let merged = |(fit, mut all): (RunnerFit, Vec<OnPlatform>)| {
        all.extend_from_slice(silent);
        let everywhere = |r: &String| all.iter().all(|(_, reasons)| reasons.contains(r));
        let mut reasons = Vec::new();
        if !fit.fits {
            let first = all.first().into_iter().flat_map(|(_, reasons)| reasons);
            reasons.extend(first.filter(|r| everywhere(r)).cloned());
            for (platform, own) in &all {
                let on = platform.as_deref().unwrap_or("any platform");
                let only = own.iter().filter(|r| !everywhere(r));
                reasons.extend(only.map(|r| format!("on {on}: {r}")));
            }
        }
        RunnerFit { reasons, ..fit }
    };
    out.into_iter().map(merged).collect()
}

fn clean_absolute(path: &std::path::Path) -> bool {
    path.is_absolute()
        && path.components().all(|c| {
            !matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}

/// The way of an order of the client `client_label` as the brokers of the hub tell it.
pub async fn order_moves(
    client: &IpcClient,
    job: &JobId,
    client_label: &str,
) -> Result<OrderMoves, DataError> {
    let (from, problems) = moves_of(client, job, client_label)
        .await
        .map_err(unavailable)?;
    Ok(OrderMoves {
        from,
        partial: !problems.is_empty(),
    })
}

#[async_trait]
impl DataSource for HubSource {
    type Snapshot = DashboardSnapshot;
    type Event = DashboardEvent;
    type Verdict = FitRow;

    async fn snapshot(&self) -> Result<DashboardSnapshot, DataError> {
        self.snapshot_page(HistoryWindow::default()).await
    }

    async fn snapshot_page(&self, history: HistoryWindow) -> Result<DashboardSnapshot, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let brokers = known_brokers(&client).await;
        let orders = hub_orders(&client).await;
        client.close().await;
        let brokers = brokers.map_err(unavailable)?;
        let (taken_at, by) = (now(), Instant::now() + ANSWER_WITHIN);
        let names = available(&brokers);
        let reads = self.desk.history(by);
        let (lives, slice) = tokio::join!(
            self.desk.lives(&names, by),
            history_slice(&reads, &names, &history, taken_at)
        );
        let behind = lives.iter().filter(|(_, got)| got.behind);
        let behind: Vec<String> = behind.map(|(name, _)| name.clone()).collect();
        let runs = Some((history.clone(), slice));
        let redactor = cli_redactor(&self.layout);
        let mut snap = assemble(taken_at, brokers, lives, runs, &redactor);
        add_newer_orders(&mut snap, orders, &StatusFilter::default(), &behind);
        let order = shown_queue_order(&snap);
        number_queue(&mut snap, &order);
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        keep_last_known(&mut snap, last.as_ref());
        *last = Some(snap.clone());
        retain_history(&mut snap, &history);
        Ok(snap)
    }

    async fn subscribe(&self) -> Result<Box<dyn EventStream<DashboardEvent>>, DataError> {
        let events = events_of(self.hub.open().await.map_err(unavailable)?).await?;
        Ok(with_late_answers(self.desk.clone(), events))
    }

    async fn log(&self, job: &JobId) -> Result<Vec<u8>, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let redactor = cli_redactor(&self.layout);
        let copy = match self.brokers_by_speed(&client).await {
            Ok(brokers) => log_copy_from(&client, &brokers, job, &redactor).await,
            Err(e) => Err(e),
        };
        client.close().await;
        copy
    }

    async fn explain(&self, job: &JobId) -> Result<Verdicts<FitRow>, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let brokers = known_brokers(&client).await;
        client.close().await;
        let names = available(&brokers.map_err(unavailable)?);
        let by = Instant::now() + ANSWER_WITHIN;
        let (holder, holding) = match self.desk.holding(&names, job, by).await {
            Ok(found) => found,
            Err(silent) if silent.iter().any(|s| s.pending) => return Ok(verdicts(None, silent)),
            Err(_) => return Err(DataError::NotFound),
        };
        let Some(holding) = holding.as_ref() else {
            return Err(DataError::NotFound);
        };
        let judged = match &holding.needs {
            Some(needs) => self.desk.fits(&names, needs, by).await,
            None => Vec::new(),
        };
        let mut rows = Vec::new();
        let mut silent = Vec::new();
        for (name, got) in judged {
            silent.extend(got.missing.map(|m| m.of(&name)));
            if let Some(fits) = got.value {
                rows.extend(rows_of(&name, fits.to_vec()));
            }
        }
        let own = || holding.fits.clone().map(|fits| rows_of(&holder, fits));
        let fits = if rows.is_empty() { own() } else { Some(rows) };
        Ok(verdicts(fits, silent))
    }

    async fn moves(&self, job: &JobId, client_label: &str) -> Result<OrderMoves, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let moves = order_moves(&client, job, client_label).await;
        client.close().await;
        moves
    }

    async fn load(&self, query: LoadQuery) -> Result<serde_json::Value, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let brokers = known_brokers(&client).await;
        client.close().await;
        let brokers = brokers.map_err(unavailable)?;
        let by = Instant::now() + ANSWER_WITHIN;
        let report = build_load(&self.desk, brokers, &query, by).await;
        serde_json::to_value(report).map_err(unavailable)
    }

    async fn profiles(&self, project: Option<String>) -> Result<serde_json::Value, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let page = crate::profiles_page::page(&self.layout, &client, project).await;
        client.close().await;
        page
    }

    async fn profile_fits(
        &self,
        project: &str,
        profile: &str,
    ) -> Result<Verdicts<FitRow>, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let profile = profile_of(&self.layout, &client, project, profile).await;
        let brokers = known_brokers(&client).await;
        client.close().await;
        let needs = lr_hub::profile_needs(&profile?).map_err(DataError::Refused)?;
        let brokers = brokers.map_err(unavailable)?;
        let names = available(&brokers);
        let by = Instant::now() + ANSWER_WITHIN;
        let judged = join_all(needs.platforms.into_iter().map(|r| {
            let (platform, needs, names) = (r.platform.clone(), needs_of(r), &names);
            async move { (platform, self.desk.fits(names, &needs, by).await) }
        }))
        .await;
        let mut rows = Vec::new();
        let mut silent = Vec::new();
        let mut answered = brokers.is_empty();
        for (at, name) in names.iter().enumerate() {
            let (mut told, mut untold, mut missing) = (Vec::new(), Vec::new(), Vec::new());
            for (platform, all) in &judged {
                let got = &all[at].1;
                let lacks = got.missing.as_ref().map(|m| m.of(name));
                match &got.value {
                    Some(fits) => told.push((platform.clone(), fits.to_vec())),
                    None => {
                        let why = match lacks.as_ref().is_some_and(|s| s.pending) {
                            true => "no answer yet",
                            false => "the broker did not answer",
                        };
                        untold.push((platform.clone(), vec![why.to_string()]));
                    }
                }
                missing.extend(lacks);
            }
            missing.sort_by_key(|s| !s.pending);
            silent.extend(missing.into_iter().next());
            if !told.is_empty() {
                answered = true;
                rows.extend(rows_of(name, on_any_platform(told, &untold)));
            }
        }
        let mut told = verdicts(answered.then_some(rows), silent);
        let away = brokers.iter().filter(|b| !b.available);
        told.unanswered.extend(away.map(|b| b.name.clone()));
        told.note = (!needs.left_to_run.is_empty()).then(|| {
            format!(
                "Every run gives its own values of {}: the runners are judged without them.",
                needs.left_to_run.join(", ")
            )
        });
        Ok(told)
    }

    async fn profile_runs(
        &self,
        project: &str,
        profile: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<DashboardSnapshot, DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let brokers = known_brokers(&client).await;
        client.close().await;
        let brokers = brokers.map_err(unavailable)?;
        let window = HistoryWindow {
            offset,
            limit,
            search: HistorySearch {
                exact_project: Some(recorded_project(project)),
                exact_profile: Some(profile.to_string()),
                ..HistorySearch::default()
            },
        };
        let reads = self.desk.history(Instant::now() + ANSWER_WITHIN);
        let taken_at = now();
        let slice = history_slice(&reads, &available(&brokers), &window, taken_at).await;
        let redactor = cli_redactor(&self.layout);
        let runs = Some((window, slice));
        Ok(assemble(taken_at, brokers, Vec::new(), runs, &redactor))
    }

    async fn set_profile_value(&self, edit: ProfileEdit) -> Result<(), DataError> {
        crate::profiles_page::edit(&self.layout, &edit)
    }

    async fn forget_project(&self, project: &str) -> Result<(), DataError> {
        let client = self.hub.open().await.map_err(unavailable)?;
        let done = crate::project_forget::forget(&self.layout, &client, project).await;
        client.close().await;
        done.map(|_| ()).map_err(DataError::Refused)
    }

    async fn cancel(&self, job: &JobId, request: CancelRequest) -> Result<(), DataError> {
        let cwd = std::env::current_dir().map_err(unavailable)?;
        let actor =
            crate::facts::collect_session(&request.actor, None, &cwd).map_err(unavailable)?;
        let client = self.hub.open().await.map_err(unavailable)?;
        let req = CliRequest::Cancel(lr_proto::CancelRequest {
            actor,
            target: CancelTarget::Job(job.clone()),
            force: true,
            reason: request.reason,
        });
        match client
            .call::<_, CliReply>(&req)
            .await
            .map_err(unavailable)?
        {
            CliReply::Cancelled { .. } => Ok(()),
            CliReply::Error(e) => Err(DataError::Refused(e.message)),
            other => Err(DataError::Refused(format!("{other:?}"))),
        }
    }
}

/// `dashboard`: without `foreground`, prints the link of the dashboard of this user, starting
/// it in the background first when none runs; the link is one line on stdout and carries a new
/// one-time token. With `foreground`, serves in this process until Ctrl+C or until `down` stops
/// the hub it serves. `background` marks the process this command started itself.
pub async fn run(
    layout: &Layout,
    foreground: bool,
    background: bool,
    open: bool,
) -> Result<i32, String> {
    if foreground {
        return serve(layout, background, open).await;
    }
    let link = background_link(layout).await?;
    println!("{}", link_text(&link, hyperlinks_supported()));
    if open {
        open_in_browser(&link)?;
    }
    eprintln!("dashboard on loopback; `localrunner down` stops it");
    Ok(0)
}

/// The link of the dashboard of this user with a new one-time token, starting the dashboard in
/// the background first when none runs.
pub async fn background_link(layout: &Layout) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    background_link_from(layout, &exe).await
}

/// [`background_link`] that starts the dashboard, when none runs, from the binary `exe`.
pub async fn background_link_from(layout: &Layout, exe: &Path) -> Result<String, String> {
    let client = match crate::dashboard_channel::find_running(layout).await {
        Some(client) => client,
        None => start_background(layout, exe).await?,
    };
    let link = crate::dashboard_channel::request_link(&client).await;
    client.close().await;
    link
}

async fn start_background(layout: &Layout, exe: &Path) -> Result<IpcClient, String> {
    let mut argv = vec![
        "dashboard".to_string(),
        "--foreground".into(),
        "--background".into(),
    ];
    argv.extend(crate::commands::up_cmd::dirs(layout));
    crate::commands::up_cmd::starter(exe.to_path_buf())(&argv)
        .map_err(|e| format!("cannot start the dashboard: {e}"))?;
    crate::commands::up_cmd::poll_until(
        || crate::dashboard_channel::find_running(layout),
        |found| found.is_some(),
        crate::commands::up_cmd::STARTED_WITHIN,
    )
    .await
    .ok_or_else(|| {
        "the dashboard did not start; `localrunner dashboard --foreground` shows why".to_string()
    })
}

/// The program and arguments that open `url` in the default browser of `os`; no shell is
/// involved, so the characters of the token are not interpreted.
pub fn open_command(os: crate::os_service::Os, url: &str) -> (String, Vec<String>) {
    use crate::os_service::Os;
    match os {
        Os::Windows => (
            "rundll32".into(),
            vec!["url.dll,FileProtocolHandler".into(), url.into()],
        ),
        Os::MacOs => ("open".into(), vec![url.into()]),
        _ => ("xdg-open".into(), vec![url.into()]),
    }
}

/// Opens `url` in the default browser.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    let (program, args) = open_command(crate::os_service::Os::current(), url);
    std::process::Command::new(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| {
            format!("cannot open the browser ({program}: {e}); open the link above by hand")
        })
}

/// `url` as the line is printed: with `hyperlinks` it is an OSC 8 link whose text is the URL
/// itself, so a script that reads the line still finds the plain URL after the escape codes
/// are removed; without them it is the plain URL.
pub fn link_text(url: &str, hyperlinks: bool) -> String {
    match hyperlinks {
        true => format!("\x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\"),
        false => url.to_string(),
    }
}

fn hyperlinks_supported() -> bool {
    use std::io::IsTerminal;
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    std::io::stdout().is_terminal()
        && !no_color
        && [
            "WT_SESSION",
            "VTE_VERSION",
            "ITERM_SESSION_ID",
            "KITTY_WINDOW_ID",
        ]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

async fn serve(layout: &Layout, background: bool, open: bool) -> Result<i32, String> {
    if background {
        crate::os_service::background_console();
    }
    let user = lr_net::current_os_user().map_err(|e| e.to_string())?;
    let listener = Arc::new(crate::dashboard_channel::listen(layout).await?);
    let source = Arc::new(HubSource::new(layout.clone()));
    let dashboard = Dashboard::new(source, DashboardOptions { user }).map_err(|e| e.to_string())?;
    let running = dashboard.serve().await.map_err(|e| e.to_string())?;
    let issuer = running.link_issuer();
    let stop = Arc::new(tokio::sync::Notify::new());
    let channel = tokio::spawn(crate::dashboard_channel::serve(
        listener.clone(),
        issuer.clone(),
        stop.clone(),
    ));
    if background {
        issuer.revoke_all();
    } else {
        println!("{}", link_text(running.url(), hyperlinks_supported()));
        eprintln!("dashboard on loopback; Ctrl+C or down stops it");
        if open {
            if let Err(e) = open_in_browser(running.url()) {
                eprintln!("{e}");
            }
        }
    }
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = stop.notified() => {}
        _ = crate::hub_watch::hub_stopped(layout, crate::hub_watch::HUB_CHECK) => eprintln!("the hub stopped; dashboard ends"),
    }
    listener.closed().await;
    channel.abort();
    running.shutdown().await;
    Ok(0)
}

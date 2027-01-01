use crate::guard::{data_error, guard, random_hex, AppState, LaunchTokens};
use crate::snapshot::{render, Mode, SCRIPT, STYLE};
use crate::{actions, sse};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{middleware, Json, Router};
use lr_abstractions::{DataError, DataSource, HistorySearch, HistoryWindow, LoadQuery, Verdicts};
use lr_core::JobId;
use lr_proto::DashboardSnapshot;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// What the dashboard needs besides its data source.
#[derive(Debug, Clone)]
pub struct DashboardOptions {
    /// OS user of the hub; cancels are recorded as `dashboard:<user>`.
    pub user: String,
}

/// Why the dashboard could not start.
#[derive(Debug)]
pub enum DashboardError {
    /// The OS gave no randomness for the launch token.
    Random(String),
    /// The loopback socket could not be bound.
    Bind(std::io::Error),
    /// The socket ended up on an address that is not loopback.
    NotLoopback(SocketAddr),
}

impl fmt::Display for DashboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DashboardError::Random(e) => write!(f, "no randomness for the launch token: {e}"),
            DashboardError::Bind(e) => write!(f, "cannot bind 127.0.0.1: {e}"),
            DashboardError::NotLoopback(a) => write!(f, "dashboard socket {a} is not loopback"),
        }
    }
}

impl std::error::Error for DashboardError {}

/// Accepts only a loopback socket address (`127.0.0.0/8`, `::1`); wildcard and LAN addresses
/// are refused. There is deliberately no way to widen this (spec 9.4).
pub fn ensure_loopback(addr: SocketAddr) -> Result<(), DashboardError> {
    let ip = match addr.ip() {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        ip => ip,
    };
    if ip.is_loopback() {
        Ok(())
    } else {
        Err(DashboardError::NotLoopback(addr))
    }
}

/// The live dashboard over a [`DataSource`]: page, JSON, SSE stream and the cancel action,
/// guarded by a random launch token, a session cookie and an anti-forgery header.
pub struct Dashboard<D> {
    source: Arc<D>,
    options: DashboardOptions,
    launch_token: String,
    unspent: Arc<LaunchTokens>,
    session: String,
    csrf: String,
    stop: watch::Sender<bool>,
}

/// A dashboard serving on loopback. [`RunningDashboard::shutdown`] stops it and waits for the
/// server tasks; dropping it also stops serving (open connections and live streams end), but
/// without waiting.
pub struct RunningDashboard {
    addr: SocketAddr,
    url: String,
    issuer: LinkIssuer,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

/// Issues links with new one-time launch tokens for a running dashboard. The tokens are never
/// part of its `Debug` output.
#[derive(Clone)]
pub struct LinkIssuer {
    tokens: Arc<LaunchTokens>,
    port: u16,
}

impl fmt::Debug for LinkIssuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LinkIssuer {{ port: {} }}", self.port)
    }
}

impl LinkIssuer {
    /// A link to the dashboard with a new one-time token. The dashboard keeps a few unspent
    /// tokens, so links printed by two terminals both work; beyond that the oldest unspent
    /// one is retired.
    pub fn fresh_url(&self) -> Result<String, DashboardError> {
        let token = random_hex(32).map_err(|e| DashboardError::Random(e.to_string()))?;
        self.tokens.add(token.clone());
        Ok(format!("http://127.0.0.1:{}/?token={token}", self.port))
    }

    /// Retires every unspent token, including the one of the first link.
    pub fn revoke_all(&self) {
        self.tokens.clear();
    }
}

impl RunningDashboard {
    /// The bound IPv4 loopback address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The issuer of links with new one-time tokens.
    pub fn link_issuer(&self) -> LinkIssuer {
        self.issuer.clone()
    }

    /// The address to open, carrying the launch token.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Stops serving, ends live streams and waits for the server tasks.
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

#[derive(Deserialize)]
struct IndexQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    history_offset: Option<u64>,
    history_limit: Option<u64>,
    h_text: Option<String>,
    h_project: Option<String>,
    h_source: Option<String>,
    h_label: Option<String>,
    h_runner: Option<String>,
    h_zone: Option<String>,
    h_broker: Option<String>,
    h_result: Option<String>,
    h_period: Option<String>,
}

const HISTORY_PAGE: u64 = 20;

impl<D> Dashboard<D>
where
    D: DataSource<Snapshot = DashboardSnapshot> + 'static,
    D::Event: Serialize + 'static,
    D::Verdict: Serialize + 'static,
{
    /// A dashboard with fresh random launch token, session and anti-forgery secrets.
    pub fn new(source: Arc<D>, options: DashboardOptions) -> Result<Self, DashboardError> {
        let secret = || random_hex(32).map_err(|e| DashboardError::Random(e.to_string()));
        let (stop, _) = watch::channel(false);
        let launch_token = secret()?;
        Ok(Dashboard {
            source,
            options,
            unspent: Arc::new(LaunchTokens::with(launch_token.clone())),
            launch_token,
            session: secret()?,
            csrf: secret()?,
            stop,
        })
    }

    /// The launch token the URL carries; the first exchange for the session cookie spends it,
    /// later exchanges are refused (other tabs of that browser share the cookie).
    pub fn launch_token(&self) -> &str {
        &self.launch_token
    }

    /// The routes for a dashboard reachable on `port`; requests naming another host or port
    /// are refused.
    pub fn router(&self, port: u16) -> Router {
        let state = Arc::new(AppState {
            source: self.source.clone(),
            user: self.options.user.clone(),
            launch_token: self.unspent.clone(),
            session: self.session.clone(),
            csrf: self.csrf.clone(),
            port,
            stop: self.stop.subscribe(),
        });
        Router::new()
            .route("/", get(index::<D>))
            .route("/app.js", get(script))
            .route("/app.css", get(style))
            .route("/api/snapshot", get(snapshot_json::<D>))
            .route("/api/log/{job}", get(log::<D>))
            .route("/api/explain/{job}", get(explain::<D>))
            .route("/api/moves/{job}", get(moves::<D>))
            .route("/api/load", get(load::<D>))
            .route(
                "/api/profiles",
                get(profiles::<D>).post(actions::set_profile::<D>),
            )
            .route("/api/profiles/fits", get(profile_fits::<D>))
            .route("/api/profiles/runs", get(profile_runs::<D>))
            .route("/api/forget-project", post(actions::forget_project::<D>))
            .route(
                "/api/speeds",
                get(speeds::<D>).post(actions::set_speed::<D>),
            )
            .route("/api/speeds/measure", post(actions::measure_speeds::<D>))
            .route("/api/events", get(sse::events::<D>))
            .route("/api/cancel", post(actions::cancel::<D>))
            .layer(middleware::from_fn_with_state(state.clone(), guard::<D>))
            .with_state(state)
    }

    /// Binds a random free port on `127.0.0.1` (and the same port on `::1` when available),
    /// checks the bound address is loopback and serves until [`RunningDashboard::shutdown`].
    pub async fn serve(self) -> Result<RunningDashboard, DashboardError> {
        let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(DashboardError::Bind)?;
        let addr = v4.local_addr().map_err(DashboardError::Bind)?;
        ensure_loopback(addr)?;
        let mut listeners = vec![v4];
        if let Ok(v6) =
            TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, addr.port()))).await
        {
            if v6
                .local_addr()
                .map(ensure_loopback)
                .is_ok_and(|r| r.is_ok())
            {
                listeners.push(v6);
            }
        }
        let router = self.router(addr.port());
        let tasks = listeners
            .into_iter()
            .map(|listener| {
                let mut stop = self.stop.subscribe();
                let router = router.clone();
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router)
                        .with_graceful_shutdown(async move {
                            let _ = stop.wait_for(|s| *s).await;
                        })
                        .await;
                })
            })
            .collect();
        Ok(RunningDashboard {
            url: format!(
                "http://127.0.0.1:{}/?token={}",
                addr.port(),
                self.launch_token
            ),
            addr,
            issuer: LinkIssuer {
                tokens: self.unspent.clone(),
                port: addr.port(),
            },
            stop: self.stop,
            tasks,
        })
    }
}

/// Largest log answer of `/api/log`: the tail of the saved log, cut at a line start, behind
/// a marker naming how much was left out.
pub const LOG_TAIL_BYTES: usize = 256 * 1024;

fn log_tail(bytes: &[u8]) -> (String, usize) {
    if bytes.len() <= LOG_TAIL_BYTES {
        return (String::from_utf8_lossy(bytes).into_owned(), 0);
    }
    let mut start = bytes.len() - LOG_TAIL_BYTES;
    if let Some(nl) = bytes[start..].iter().position(|b| *b == b'\n') {
        start += nl + 1;
    }
    let text = format!(
        "[… {start} bytes cut, last {} bytes shown …]\n{}",
        bytes.len() - start,
        String::from_utf8_lossy(&bytes[start..])
    );
    (text, start)
}

async fn index<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(query): Query<IndexQuery>,
) -> Response
where
    D: DataSource<Snapshot = DashboardSnapshot> + 'static,
{
    if let Some(token) = query.token {
        if !state.redeem(&token) {
            return (
                StatusCode::UNAUTHORIZED,
                "this link is one-time and already used (or wrong); `localrunner dashboard` prints a fresh one and restarts nothing",
            )
                .into_response();
        }
        let cookie = format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/",
            state.cookie_name(),
            state.session
        );
        return (
            StatusCode::SEE_OTHER,
            [
                (header::LOCATION, "/".to_string()),
                (header::SET_COOKIE, cookie),
            ],
        )
            .into_response();
    }
    let first = HistoryWindow {
        limit: Some(HISTORY_PAGE),
        ..Default::default()
    };
    match state.source.snapshot_page(first).await {
        Ok(snapshot) => html(render(&snapshot, Mode::Live { csrf: &state.csrf })),
        Err(e) => data_error(&e),
    }
}

fn html(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

async fn script() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        SCRIPT,
    )
        .into_response()
}

async fn style() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE).into_response()
}

async fn snapshot_json<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(query): Query<SnapshotQuery>,
) -> Response
where
    D: DataSource<Snapshot = DashboardSnapshot> + 'static,
{
    let period_s = match named(query.h_period).map(|p| p.parse::<u64>()) {
        Some(Err(_)) => {
            return (StatusCode::BAD_REQUEST, "h_period is a number of seconds").into_response()
        }
        period => period.and_then(Result::ok),
    };
    let window = HistoryWindow {
        offset: query.history_offset.unwrap_or(0),
        limit: query.history_limit,
        search: HistorySearch {
            text: named(query.h_text),
            project: named(query.h_project),
            source: named(query.h_source),
            label: named(query.h_label),
            runner: named(query.h_runner),
            zone: named(query.h_zone),
            broker: named(query.h_broker),
            result: named(query.h_result),
            period_s,
            ..HistorySearch::default()
        },
    };
    match state.source.snapshot_page(window).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => data_error(&e),
    }
}

async fn log<D>(State(state): State<Arc<AppState<D>>>, Path(job): Path<String>) -> Response
where
    D: DataSource + 'static,
{
    match state.source.log(&JobId(job)).await {
        Ok(bytes) => {
            let (text, cut) = log_tail(&bytes);
            (
                [
                    (
                        header::CONTENT_TYPE,
                        "text/plain; charset=utf-8".to_string(),
                    ),
                    (HeaderName::from_static("x-lr-log-cut"), cut.to_string()),
                ],
                text,
            )
                .into_response()
        }
        Err(e) => data_error(&e),
    }
}

const LOAD_PERIOD_MIN_S: u64 = 60;
const LOAD_PERIOD_MAX_S: u64 = 366 * 24 * 3600;

#[derive(Deserialize)]
struct LoadParams {
    period: u64,
    broker: Option<String>,
    runner: Option<String>,
    client: Option<String>,
}

fn named(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

async fn load<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(params): Query<LoadParams>,
) -> Response
where
    D: DataSource + 'static,
{
    if !(LOAD_PERIOD_MIN_S..=LOAD_PERIOD_MAX_S).contains(&params.period) {
        return (
            StatusCode::BAD_REQUEST,
            format!("period is {LOAD_PERIOD_MIN_S}..={LOAD_PERIOD_MAX_S} seconds"),
        )
            .into_response();
    }
    let query = LoadQuery {
        period_s: params.period,
        broker: named(params.broker),
        runner: named(params.runner),
        client: named(params.client),
    };
    match state.source.load(query).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Deserialize)]
struct ProfilesParams {
    project: Option<String>,
}

async fn profiles<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(params): Query<ProfilesParams>,
) -> Response
where
    D: DataSource + 'static,
{
    match state.source.profiles(named(params.project)).await {
        Ok(page) => Json(page).into_response(),
        Err(e) => data_error(&e),
    }
}

async fn speeds<D>(State(state): State<Arc<AppState<D>>>) -> Response
where
    D: DataSource + 'static,
{
    match state.source.speeds().await {
        Ok(table) => Json(table).into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Deserialize)]
struct ProfileFitsParams {
    project: String,
    profile: String,
}

async fn profile_fits<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(params): Query<ProfileFitsParams>,
) -> Response
where
    D: DataSource + 'static,
    D::Verdict: Serialize,
{
    let told = state.source.profile_fits(&params.project, &params.profile);
    told_fits(told.await)
}

#[derive(Deserialize)]
struct ProfileRunsParams {
    project: String,
    profile: String,
    #[serde(default)]
    offset: u64,
    limit: Option<u64>,
}

async fn profile_runs<D>(
    State(state): State<Arc<AppState<D>>>,
    Query(params): Query<ProfileRunsParams>,
) -> Response
where
    D: DataSource<Snapshot = DashboardSnapshot> + 'static,
{
    let ProfileRunsParams {
        project,
        profile,
        offset,
        limit,
    } = params;
    let runs = state.source.profile_runs(&project, &profile, offset, limit);
    match runs.await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Deserialize)]
struct MovesQuery {
    #[serde(default)]
    client: String,
}

#[derive(Serialize)]
struct Moves {
    moved_from: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    partial: bool,
}

async fn moves<D>(
    State(state): State<Arc<AppState<D>>>,
    Path(job): Path<String>,
    Query(query): Query<MovesQuery>,
) -> Response
where
    D: DataSource + 'static,
{
    match state.source.moves(&JobId(job), &query.client).await {
        Ok(moves) => Json(Moves {
            moved_from: moves.from,
            partial: moves.partial,
        })
        .into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Serialize)]
struct Fits<T> {
    fits: Option<Vec<T>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pending: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unanswered: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

fn told_fits<T: Serialize>(told: Result<Verdicts<T>, DataError>) -> Response {
    match told {
        Ok(told) => Json(Fits {
            fits: told.fits,
            pending: told.pending,
            unanswered: told.unanswered,
            note: told.note,
        })
        .into_response(),
        Err(e) => data_error(&e),
    }
}

async fn explain<D>(State(state): State<Arc<AppState<D>>>, Path(job): Path<String>) -> Response
where
    D: DataSource + 'static,
    D::Verdict: Serialize,
{
    told_fits(state.source.explain(&JobId(job)).await)
}

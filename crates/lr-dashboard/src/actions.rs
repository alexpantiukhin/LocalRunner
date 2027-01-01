use crate::guard::{data_error, AppState};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use lr_abstractions::{CancelRequest, DataSource, ProfileEdit};
use lr_core::JobId;
use serde::Deserialize;
use std::sync::Arc;

const REASON_MAX: usize = 200;

#[derive(Deserialize)]
pub(crate) struct CancelBody {
    job: String,
    reason: Option<String>,
}

fn request<D>(state: &AppState<D>, reason: Option<String>) -> CancelRequest {
    let reason = reason
        .map(|r| {
            r.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .trim()
                .chars()
                .take(REASON_MAX)
                .collect::<String>()
        })
        .filter(|r| !r.is_empty());
    CancelRequest {
        actor: format!("dashboard:{}", state.user),
        reason,
    }
}

fn forged() -> Response {
    (StatusCode::FORBIDDEN, "missing anti-forgery header").into_response()
}

/// Cancels one job (spec 9.4): `POST` with the anti-forgery header; counts as `--force` and is
/// recorded as `dashboard:<OS user>` with the reason from the dialog.
pub(crate) async fn cancel<D>(
    State(state): State<Arc<AppState<D>>>,
    headers: HeaderMap,
    Json(body): Json<CancelBody>,
) -> Response
where
    D: DataSource + 'static,
{
    if !state.csrf_ok(&headers) {
        return forged();
    }
    let req = request(&state, body.reason);
    match state.source.cancel(&JobId(body.job), req).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => data_error(&e),
    }
}

const PROFILE_KEYS: [&str; 4] = ["timeout_s", "mem_mb", "cpu", "disk_mb"];

#[derive(Deserialize)]
pub(crate) struct ProfileBody {
    project: String,
    profile: String,
    key: String,
    value: Option<String>,
}

/// The longest value of a cell of the profiles tab.
const VALUE_LEN: usize = 200;

impl ProfileBody {
    fn edit(self) -> Option<ProfileEdit> {
        let formula = matches!(self.key.as_str(), "timeout_s" | "cpu");
        let fits = |v: &String| match formula {
            true => !v.trim().is_empty() && v.len() <= VALUE_LEN,
            false => v.parse::<u64>().is_ok_and(|v| v > 0),
        };
        let good = PROFILE_KEYS.contains(&self.key.as_str())
            && !self.project.is_empty()
            && !self.profile.is_empty()
            && self.value.as_ref().is_none_or(fits);
        good.then_some(ProfileEdit {
            project: self.project,
            profile: self.profile,
            key: self.key,
            value: self.value,
        })
    }
}

/// Sets or resets one hub value of a profile: `POST` with the anti-forgery header.
pub(crate) async fn set_profile<D>(
    State(state): State<Arc<AppState<D>>>,
    headers: HeaderMap,
    Json(body): Json<ProfileBody>,
) -> Response
where
    D: DataSource + 'static,
{
    if !state.csrf_ok(&headers) {
        return forged();
    }
    let Some(edit) = body.edit() else {
        return (StatusCode::BAD_REQUEST, "unknown value or bad number").into_response();
    };
    match state.source.set_profile_value(edit).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Deserialize)]
pub(crate) struct SpeedBody {
    runner: String,
    value: Option<String>,
}

/// Measures every runner and this machine: `POST` with the anti-forgery header.
pub(crate) async fn measure_speeds<D>(
    State(state): State<Arc<AppState<D>>>,
    headers: HeaderMap,
) -> Response
where
    D: DataSource + 'static,
{
    if !state.csrf_ok(&headers) {
        return forged();
    }
    match state.source.measure_speeds().await {
        Ok(table) => Json(table).into_response(),
        Err(e) => data_error(&e),
    }
}

/// Sets or removes the speed of one runner set by hand: `POST` with the anti-forgery header.
pub(crate) async fn set_speed<D>(
    State(state): State<Arc<AppState<D>>>,
    headers: HeaderMap,
    Json(body): Json<SpeedBody>,
) -> Response
where
    D: DataSource + 'static,
{
    if !state.csrf_ok(&headers) {
        return forged();
    }
    let value = match body.value.as_deref().map(|v| v.trim().parse::<f64>()) {
        None => None,
        Some(Ok(value)) if value.is_finite() => Some(value),
        Some(_) => return (StatusCode::BAD_REQUEST, "a speed is a number").into_response(),
    };
    if body.runner.is_empty() || body.runner.len() > VALUE_LEN {
        return (StatusCode::BAD_REQUEST, "no runner is named").into_response();
    }
    match state.source.set_speed(&body.runner, value).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => data_error(&e),
    }
}

#[derive(Deserialize)]
pub(crate) struct ForgetBody {
    project: String,
}

/// Removes a project from the list with its hub values: `POST` with the anti-forgery header.
pub(crate) async fn forget_project<D>(
    State(state): State<Arc<AppState<D>>>,
    headers: HeaderMap,
    Json(body): Json<ForgetBody>,
) -> Response
where
    D: DataSource + 'static,
{
    if !state.csrf_ok(&headers) {
        return forged();
    }
    if body.project.is_empty() {
        return (StatusCode::BAD_REQUEST, "no project is named").into_response();
    }
    match state.source.forget_project(&body.project).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => data_error(&e),
    }
}

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use common::http::{dashboard, host, login, send};
use lr_abstractions::{CancelRequest, ProfileEdit};
use lr_core::JobId;
use lr_dashboard::{CSRF_HEADER, LOG_TAIL_BYTES};

fn post(uri: &str, cookie: &str, csrf: Option<&str>, body: String) -> Request<Body> {
    let mut req = Request::post(uri)
        .header(header::HOST, host())
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        req = req.header(CSRF_HEADER, csrf);
    }
    req.body(Body::from(body)).unwrap()
}

#[tokio::test]
async fn there_is_no_route_that_cancels_several_jobs_at_once() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, csrf) = login(&router, dash.launch_token()).await;
    let body = serde_json::json!({"jobs": ["j-run", "j-queued"], "reason": "bulk"}).to_string();
    let (status, _, _) = send(
        &router,
        post("/api/cancel-many", &cookie, Some(&csrf), body),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(source.cancels().is_empty());
}

#[tokio::test]
async fn cancel_reason_loses_control_characters() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, csrf) = login(&router, dash.launch_token()).await;
    let body = serde_json::json!({"job": "j-run", "reason": "stuck\n[fake] passed\r\u{1b}[31m"})
        .to_string();
    let (status, _, _) = send(&router, post("/api/cancel", &cookie, Some(&csrf), body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        source.cancels(),
        [(
            JobId("j-run".into()),
            CancelRequest {
                actor: "dashboard:alex".into(),
                reason: Some("stuck [fake] passed  [31m".into()),
            }
        )]
    );
}

#[tokio::test]
async fn log_answer_is_a_bounded_tail() {
    let source = common::source();
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let log = format!(
        "FIRST LINE\n{}LAST LINE\n",
        line.repeat(LOG_TAIL_BYTES / line.len() + 10)
    );
    source.set_log(JobId("j-run".into()), log.clone().into_bytes());
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, _) = login(&router, dash.launch_token()).await;
    let req = Request::get("/api/log/j-run")
        .header(header::HOST, host())
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, headers, text) = send(&router, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(text.len() <= LOG_TAIL_BYTES + 100, "{}", text.len());
    assert!(text.starts_with("[… "), "{}", &text[..60]);
    assert!(text.ends_with("LAST LINE\n"));
    assert!(!text.contains("FIRST LINE"));
    let cut: usize = headers["x-lr-log-cut"].to_str().unwrap().parse().unwrap();
    assert!(cut > 0);
    assert_eq!(&text[text.find('\n').unwrap() + 1..], &log[cut..]);
}

async fn profile_post(csrf_given: bool, body: serde_json::Value) -> (StatusCode, Vec<ProfileEdit>) {
    let source = common::source();
    source.set_profiles(serde_json::json!({"rows": []}));
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, csrf) = login(&router, dash.launch_token()).await;
    let csrf = csrf_given.then_some(csrf.as_str());
    let request = post("/api/profiles", &cookie, csrf, body.to_string());
    let (status, _, _) = send(&router, request).await;
    (status, source.edits())
}

fn edit_of(key: &str, value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"project": "o/r", "profile": "build", "key": key, "value": value})
}

#[tokio::test]
async fn a_profile_post_without_the_header_is_refused() {
    let (status, edits) = profile_post(false, edit_of("mem_mb", "1".into())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(edits.is_empty());
}

#[tokio::test]
async fn a_profile_post_of_an_unknown_key_or_a_bad_value_is_400() {
    for body in [
        edit_of("command", "1".into()),
        edit_of("mem_mb", "0".into()),
        edit_of("mem_mb", "1 / speed".into()),
        edit_of("disk_mb", "".into()),
        edit_of("timeout_s", " ".into()),
    ] {
        let (status, edits) = profile_post(true, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(edits.is_empty(), "{body}");
    }
}

#[tokio::test]
async fn a_profile_post_reaches_the_source() {
    for (key, value, want) in [
        ("mem_mb", serde_json::json!("4096"), Some("4096")),
        ("cpu", serde_json::json!("2 / speed"), Some("2 / speed")),
        ("mem_mb", serde_json::Value::Null, None),
    ] {
        let (status, edits) = profile_post(true, edit_of(key, value)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            edits,
            [ProfileEdit {
                project: "o/r".into(),
                profile: "build".into(),
                key: key.into(),
                value: want.map(str::to_string),
            }]
        );
    }
}

#[tokio::test]
async fn profiles_are_served_for_the_asked_project() {
    let source = common::source();
    source.set_profiles(serde_json::json!({"project": "o/r"}));
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, _) = login(&router, dash.launch_token()).await;
    let req = Request::get("/api/profiles?project=o%2Fr")
        .header(header::HOST, host())
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, text) = send(&router, req).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("\"o/r\""), "{text}");
    assert_eq!(source.projects_asked(), [Some("o/r".to_string())]);
}

#[tokio::test]
async fn a_project_is_forgotten_only_by_a_post_with_the_header_that_names_it() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, csrf) = login(&router, dash.launch_token()).await;
    for (csrf, project, want) in [
        (None, "o/r", StatusCode::FORBIDDEN),
        (Some(csrf.as_str()), "", StatusCode::BAD_REQUEST),
    ] {
        let body = serde_json::json!({ "project": project }).to_string();
        let request = post("/api/forget-project", &cookie, csrf, body);
        assert_eq!(send(&router, request).await.0, want);
        assert!(source.forgotten().is_empty());
    }
    let body = serde_json::json!({"project": "o/r"}).to_string();
    let request = post("/api/forget-project", &cookie, Some(&csrf), body);
    assert_eq!(send(&router, request).await.0, StatusCode::NO_CONTENT);
    assert_eq!(source.forgotten(), ["o/r"]);
}

async fn speed_post(
    uri: &str,
    csrf_given: bool,
    body: serde_json::Value,
) -> (StatusCode, Vec<String>) {
    let source = common::source();
    source.set_speeds(serde_json::json!({"rows": []}));
    let dash = dashboard(source.clone());
    let router = dash.router(common::http::PORT);
    let (cookie, csrf) = login(&router, dash.launch_token()).await;
    let csrf = csrf_given.then_some(csrf.as_str());
    let request = post(uri, &cookie, csrf, body.to_string());
    let (status, _, _) = send(&router, request).await;
    (status, source.speed_calls())
}

#[tokio::test]
async fn speeds_are_measured_and_set_only_by_a_post_with_the_header() {
    let own = |value: serde_json::Value| serde_json::json!({"runner": "vps:box", "value": value});
    for (uri, body) in [
        ("/api/speeds/measure", serde_json::json!({})),
        ("/api/speeds", own("1.1".into())),
    ] {
        let (status, calls) = speed_post(uri, false, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(calls.is_empty());
    }
    for (uri, body, call) in [
        ("/api/speeds/measure", serde_json::json!({}), "measure"),
        ("/api/speeds", own("1.1".into()), "set vps:box 1.1"),
        ("/api/speeds", own(serde_json::Value::Null), "clear vps:box"),
    ] {
        let (status, calls) = speed_post(uri, true, body).await;
        assert!(status.is_success(), "{status}");
        assert_eq!(calls, [call]);
    }
    for value in ["fast", "", "nan"] {
        let (status, calls) = speed_post("/api/speeds", true, own(value.into())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert!(calls.is_empty());
    }
}

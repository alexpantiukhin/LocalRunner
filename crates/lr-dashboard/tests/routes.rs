mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::http::{dashboard, get, host, login, send, PORT};
use lr_dashboard::CSRF_HEADER;

fn authorized(method: Method, uri: &str, cookie: &str, csrf: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host())
        .header(header::ORIGIN, format!("http://127.0.0.1:{PORT}"))
        .header(header::COOKIE, cookie)
        .header(CSRF_HEADER, csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"job":"j-queued","profile":"unit"}"#))
        .unwrap()
}

const READ: &[&str] = &[
    "/",
    "/app.js",
    "/app.css",
    "/api/snapshot",
    "/api/speeds",
    "/api/log/{job}",
    "/api/explain/{job}",
    "/api/moves/{job}",
    "/api/load",
    "/api/profiles",
    "/api/profiles/fits",
    "/api/profiles/runs",
    "/api/events",
];
const CANCEL: &[&str] = &["/api/cancel"];
const EDIT: &[&str] = &["/api/profiles", "/api/speeds", "/api/speeds/measure"];
const FORGET: &[&str] = &["/api/forget-project"];
const METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "head", "options", "trace", "connect", "any", "on",
];

fn sources(dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(std::fs::read_to_string(path).unwrap());
        }
    }
}

fn call_of(text: &str) -> &str {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return &text[..i],
            ')' => depth -= 1,
            _ => {}
        }
    }
    text
}

fn declared_routes(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in text.split(".route(").skip(1) {
        let call = call_of(part);
        let path = call.split('"').nth(1).expect("a literal path").to_string();
        let handler = &call[call.find(',').expect("a handler")..];
        let mut found = false;
        for m in METHODS {
            let pattern = format!("{m}(");
            for (at, _) in handler.match_indices(&pattern) {
                let before = handler[..at].chars().last();
                if !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') {
                    out.push((m.to_string(), path.clone()));
                    found = true;
                }
            }
        }
        assert!(found, "no method router in .route({call})");
    }
    out
}

#[test]
fn the_router_declares_exactly_the_read_routes_cancel_and_the_profile_changes() {
    let mut texts = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut texts,
    );
    let mut declared: Vec<(String, String)> =
        texts.iter().flat_map(|t| declared_routes(t)).collect();
    declared.sort();
    let mut allowed: Vec<(String, String)> = READ
        .iter()
        .map(|p| ("get".to_string(), p.to_string()))
        .chain(
            CANCEL
                .iter()
                .chain(EDIT)
                .chain(FORGET)
                .map(|p| ("post".to_string(), p.to_string())),
        )
        .collect();
    allowed.sort();
    assert_eq!(declared, allowed);
    for other in [
        ".nest(",
        ".nest_service(",
        ".merge(",
        ".route_service(",
        ".fallback(",
        ".fallback_service(",
    ] {
        assert!(
            texts.iter().all(|t| !t.contains(other)),
            "the router grows outside .route: {other}"
        );
    }
    assert_eq!(
        declared_routes(r#"x.route("/a", get(h).post(p)).route("/b", any(h))"#),
        [
            ("get".to_string(), "/a".to_string()),
            ("post".to_string(), "/a".to_string()),
            ("any".to_string(), "/b".to_string())
        ]
    );
}

#[tokio::test]
async fn router_answers_only_get_on_read_routes_and_post_on_cancel() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, csrf) = login(&router, &token).await;
    let all = [
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::PATCH,
        Method::OPTIONS,
        Method::TRACE,
    ];
    for uri in [
        "/api/submit",
        "/api/cancel/j-run",
        "/api/snapshot/x",
        "/api",
    ] {
        for method in all.iter().chain([&Method::GET]) {
            let (status, _, _) =
                send(&router, authorized(method.clone(), uri, &cookie, &csrf)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        }
    }
    for uri in READ.iter().map(|p| p.replace("{job}", "j-run")) {
        for method in &all {
            if *method == Method::POST && EDIT.contains(&uri.as_str()) {
                continue;
            }
            let (status, _, _) =
                send(&router, authorized(method.clone(), &uri, &cookie, &csrf)).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
        }
    }
    for uri in CANCEL.iter().chain(FORGET) {
        for method in all.iter().skip(1).chain([&Method::GET]) {
            let (status, _, _) =
                send(&router, authorized(method.clone(), uri, &cookie, &csrf)).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
        }
    }
    assert!(source.cancels().is_empty());
}

#[tokio::test]
async fn every_answer_is_kept_out_of_indexes_caches_and_type_sniffing() {
    let source = common::source();
    source.set_log(lr_core::JobId("j-run".into()), b"line\n".to_vec());
    let dash = dashboard(source);
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let with_cookie = |uri: &str| {
        Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let answers = [
        send(&router, with_cookie("/")).await,
        send(&router, with_cookie("/api/snapshot")).await,
        send(&router, with_cookie("/api/log/j-run")).await,
        send(&router, get("/api/log/j-run", &host())).await,
    ];
    let statuses: Vec<StatusCode> = answers.iter().map(|a| a.0).collect();
    assert_eq!(
        statuses,
        [
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::UNAUTHORIZED
        ]
    );
    for (status, headers, _) in &answers {
        assert_eq!(headers["x-robots-tag"], "noindex, nofollow", "{status}");
        assert_eq!(
            headers[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff",
            "{status}"
        );
        assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{status}");
    }
}

#[tokio::test]
async fn queue_row_shows_place_wait_reason_and_where_the_job_runs() {
    let source = common::source();
    let mut snap = common::snapshot();
    snap.jobs[1].priority = Some(50);
    snap.jobs[1].detail.summary.labels = vec!["release".into(), "night".into()];
    source.set_snapshot(snap);
    let dash = dashboard(source);
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let page = Request::get("/")
        .header(header::HOST, host())
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let page = send(&router, page).await.2;
    let start = page.find("<tr data-job=\"j-queued\">").expect("queued row");
    let row = &page[start..start + page[start..].find("</tr>").unwrap() + 5];
    assert_eq!(
        row,
        "<tr data-job=\"j-queued\"><td data-col=\"position\">1</td><td data-col=\"job\">j-queued</td>\
         <td data-col=\"state\">queued</td><td data-col=\"priority\">50</td>\
         <td data-col=\"project\">alpha</td><td data-col=\"source\">github</td>\
         <td data-col=\"client_label\">agent-1</td><td data-col=\"labels\">release, night</td>\
         <td data-col=\"profile\">unit</td><td data-col=\"cwd\">D:/work/alpha</td>\
         <td data-col=\"runner\"></td><td data-col=\"zone\"></td><td data-col=\"broker\">home</td>\
         <td data-col=\"wait\">runner busy</td></tr>"
    );
    let start = page.find("<tr data-job=\"j-run\">").expect("running row");
    let row = &page[start..start + page[start..].find("</tr>").unwrap()];
    assert!(row.contains("<td data-col=\"runner\">box-1</td>"), "{row}");
    assert!(row.contains("<td data-col=\"state\">running</td>"), "{row}");
    let api = Request::get("/api/snapshot")
        .header(header::HOST, host())
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&send(&router, api).await.2).unwrap();
    let card = &json["jobs"][1]["detail"];
    assert_eq!(card["summary"]["job"], "j-queued");
    assert!(card.get("branch").is_none(), "{card}");
    assert_eq!(card["cwd"], "D:/work/alpha");
    assert_eq!(card["note"], common::XSS);
    assert_eq!(card["summary"]["queued_at"], 1_700_000_000_000u64);
}

#[tokio::test]
async fn explain_returns_the_fits_of_a_job_and_404_for_an_unknown_job() {
    use lr_core::JobId;
    use lr_proto::{RunnerFit, RunnerLiveness};
    let source = common::source();
    source.set_fits(
        JobId("j-queued".into()),
        Some(vec![
            RunnerFit {
                runner: "box-1".into(),
                fits: true,
                reasons: Vec::new(),
                state: RunnerLiveness::Online,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            },
            RunnerFit {
                runner: "mac-1".into(),
                fits: false,
                reasons: vec!["tag gradle is not declared".into()],
                state: RunnerLiveness::Offline,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            },
        ]),
    );
    source.set_fits(JobId("j-run".into()), None);
    source.set_verdicts(
        JobId("j-late".into()),
        lr_abstractions::Verdicts {
            fits: None,
            pending: vec!["office".into()],
            unanswered: vec!["vps".into()],
            note: None,
        },
    );
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let ask = |uri: &str| {
        Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let (status, headers, body) = send(&router, ask("/api/explain/j-queued")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json"),
        "{headers:?}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"fits": [
            {"runner": "box-1", "fits": true, "state": "online"},
            {"runner": "mac-1", "fits": false, "reasons": ["tag gradle is not declared"], "state": "offline"}
        ]})
    );
    let (status, _, body) = send(&router, ask("/api/explain/j-late")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"fits": null, "pending": ["office"], "unanswered": ["vps"]})
    );
    let (status, _, body) = send(&router, ask("/api/explain/j-run")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"fits": null}),
        "an older broker gives no verdict"
    );
    let (status, _, _) = send(&router, ask("/api/explain/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = send(&router, get("/api/explain/j-queued", &host())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the route is guarded");
    assert_eq!(
        source.explained(),
        [
            JobId("j-queued".into()),
            JobId("j-late".into()),
            JobId("j-run".into()),
            JobId("nope".into())
        ]
    );
}

fn load_source(report: serde_json::Value) -> std::sync::Arc<common::Source> {
    std::sync::Arc::new(common::Source::new(common::snapshot()).with_load(report))
}

#[tokio::test]
async fn load_returns_the_json_of_the_source_for_the_asked_period() {
    use lr_abstractions::LoadQuery;
    let report = serde_json::json!({"brokers": [{"name": "home", "runs": 3}], "truncated": false});
    let source = load_source(report.clone());
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let ask = |uri: &str| {
        Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let (status, headers, body) =
        send(&router, ask("/api/load?period=3600&broker=&runner=r-1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        report
    );
    let (status, _, _) = send(&router, ask("/api/load?period=86400&client=key-7")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        source.loads(),
        [
            LoadQuery {
                period_s: 3600,
                broker: None,
                runner: Some("r-1".into()),
                client: None,
            },
            LoadQuery {
                period_s: 86_400,
                broker: None,
                runner: None,
                client: Some("key-7".into()),
            },
        ]
    );
}

#[tokio::test]
async fn load_with_a_period_under_60_s_or_over_366_days_or_not_a_number_is_400() {
    let source = load_source(serde_json::json!({}));
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    for uri in [
        "/api/load?period=59",
        "/api/load?period=31622401",
        "/api/load?period=abc",
        "/api/load?period=-5",
        "/api/load",
    ] {
        let req = Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let (status, _, _) = send(&router, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }
    for uri in ["/api/load?period=60", "/api/load?period=31622400"] {
        let req = Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap();
        let (status, _, _) = send(&router, req).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
    assert_eq!(
        source.loads().len(),
        2,
        "a refused period never reaches the source"
    );
}

#[tokio::test]
async fn load_needs_the_session_cookie_like_the_other_api_routes() {
    let source = load_source(serde_json::json!({}));
    let dash = dashboard(source.clone());
    let router = dash.router(PORT);
    let (status, _, _) = send(&router, get("/api/load?period=3600", &host())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(source.loads().is_empty());
}

#[tokio::test]
async fn a_source_that_cannot_serve_load_answers_503_with_its_text() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let req = Request::get("/api/load?period=3600")
        .header(header::HOST, host())
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&router, req).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        body.contains("statistics are not served by this source"),
        "{body}"
    );
}

#[tokio::test]
async fn the_moves_of_an_order_are_a_guarded_read() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let ask = || {
        Request::get("/api/moves/j-run?client=alex%40laptop")
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let (status, _, body) = send(&router, ask()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"moved_from": []}),
        "a source that keeps no moves gives none"
    );
    source.set_moves(lr_abstractions::OrderMoves {
        from: vec!["home".into()],
        partial: true,
    });
    let (_, _, body) = send(&router, ask()).await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"moved_from": ["home"], "partial": true}),
        "the page is told that a broker did not answer"
    );
    let (status, _, _) = send(&router, get("/api/moves/j-run", &host())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_fits_of_a_profile_are_asked_by_project_and_name() {
    use lr_proto::{RunnerFit, RunnerLiveness};
    let source = common::source();
    source.set_profile_fits(
        "o/r",
        "unit",
        lr_abstractions::Verdicts {
            fits: Some(vec![RunnerFit {
                runner: "box-1".into(),
                fits: true,
                reasons: Vec::new(),
                state: RunnerLiveness::Online,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            }]),
            pending: vec!["office".into()],
            unanswered: vec!["vps".into()],
            note: Some("each run brings --mem".into()),
        },
    );
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let ask = |uri: &str| {
        Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let asked = ask("/api/profiles/fits?project=o%2Fr&profile=unit");
    let (status, _, body) = send(&router, asked).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({
            "fits": [{"runner": "box-1", "fits": true, "state": "online"}],
            "pending": ["office"],
            "unanswered": ["vps"],
            "note": "each run brings --mem"
        })
    );
    let asked = ask("/api/profiles/fits?project=o%2Fother&profile=unit");
    assert_eq!(send(&router, asked).await.0, StatusCode::NOT_FOUND);
    let asked = get("/api/profiles/fits?project=o%2Fr&profile=unit", &host());
    assert_eq!(
        send(&router, asked).await.0,
        StatusCode::UNAUTHORIZED,
        "the route is guarded"
    );
}

#[tokio::test]
async fn the_runs_of_a_profile_are_asked_by_project_name_and_page() {
    let source = common::source();
    let dash = dashboard(source.clone());
    let token = dash.launch_token().to_string();
    let router = dash.router(PORT);
    let (cookie, _) = login(&router, &token).await;
    let ask = |uri: &str| {
        Request::get(uri)
            .header(header::HOST, host())
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let asked = ask("/api/profiles/runs?project=o%2Fr&profile=unit&offset=20&limit=50");
    let (status, _, body) = send(&router, asked).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["jobs"][0]["detail"]["summary"]["job"], "j-run");
    let asked = ask("/api/profiles/runs?project=o%2Fr&profile=unit");
    assert_eq!(send(&router, asked).await.0, StatusCode::OK);
    assert_eq!(
        source.runs_asked(),
        [
            ("o/r".into(), "unit".into(), 20, Some(50)),
            ("o/r".into(), "unit".into(), 0, None),
        ]
    );
    let asked = ask("/api/profiles/runs?project=o%2Fr");
    assert_eq!(send(&router, asked).await.0, StatusCode::BAD_REQUEST);
    let asked = get("/api/profiles/runs?project=o%2Fr&profile=unit", &host());
    assert_eq!(
        send(&router, asked).await.0,
        StatusCode::UNAUTHORIZED,
        "the route is guarded"
    );
}

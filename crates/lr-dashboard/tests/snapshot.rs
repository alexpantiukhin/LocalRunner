mod common;

use base64::Engine;
use lr_core::JobId;
use lr_dashboard::render_snapshot;
use sha2::Digest;

fn assert_self_contained(html: &str) {
    assert!(html.starts_with("<!doctype html>"), "{}", &html[..40]);
    let lower = html.to_ascii_lowercase();
    let lower = lower.replacen(
        "<link rel=\"icon\" href=\"data:image/svg+xml;base64,",
        "<icon ",
        1,
    );
    for external in [" src=", "<link", "<iframe", "<object", "<embed", "<img"] {
        assert!(!lower.contains(external), "external resource `{external}`");
    }
    assert_eq!(lower.matches("<style>").count(), 1);
    let style = &lower[lower.find("<style>").unwrap()..lower.find("</style>").unwrap()];
    for external in ["@import", "url("] {
        assert!(
            !style.contains(external),
            "external style resource `{external}`"
        );
    }
    assert!(lower.contains("<script>"), "page code must be inline");
    assert!(
        lower.contains("connect-src 'none'"),
        "no network from the file"
    );
    assert!(
        !lower.contains("unsafe-inline"),
        "inline code allowed by hash only"
    );
    let csp_start = html.find("Content-Security-Policy\" content=\"").unwrap();
    let csp = &html[csp_start..csp_start + html[csp_start..].find("\">").unwrap()];
    for (open, close) in [("<style>", "</style>"), ("<script>", "</script>")] {
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find(close).unwrap();
        let inline = &html[start..end];
        assert!(!inline.contains('\r'), "parser-normalized line ends");
        let digest = sha2::Sha256::digest(inline.as_bytes());
        let hash = base64::engine::general_purpose::STANDARD.encode(digest);
        assert!(
            csp.contains(&format!("'sha256-{hash}'")),
            "{open} hash in {csp}"
        );
    }
}

#[test]
fn the_page_has_no_pause_export_or_save_controls() {
    let html = render_snapshot(&common::snapshot(), &[]);
    for gone in [
        "id=\"pause\"",
        "id=\"export-csv\"",
        "id=\"export-json\"",
        "id=\"save-snapshot\"",
        "snapshot.html",
        "exportRows",
        "csvCell",
    ] {
        assert!(!html.contains(gone), "{gone}");
    }
}

#[test]
fn the_logo_is_inline_in_the_header_and_is_the_favicon() {
    let html = render_snapshot(&common::snapshot(), &[]);
    assert!(html.contains("<link rel=\"icon\" href=\"data:image/svg+xml;base64,"));
    let header = &html[html.find("<header").unwrap()..html.find("</header>").unwrap()];
    assert!(
        header.contains("<svg") && header.contains("class=\"logo\""),
        "{header}"
    );
    assert_self_contained(&html);
    let logo = &header[header.find("<svg").unwrap()..header.find("</svg>").unwrap()];
    assert_eq!(logo.matches("<circle").count(), 3, "{logo}");
    assert_eq!(logo.matches("fill=\"none\"").count(), 3, "{logo}");
    for dark in ["#161b22", "#0d1117", "<polygon"] {
        assert!(!logo.contains(dark), "{dark}: {logo}");
    }
}

#[test]
fn snapshot_is_single_file() {
    let snapshot = common::snapshot();
    let html = render_snapshot(&snapshot, &[]);
    assert_self_contained(&html);

    assert!(html.contains("data-job=\"j-queued\""));
    assert!(html.contains("<td data-col=\"project\">alpha</td>"));
    assert!(html.contains("\"live\":false"));
    assert!(
        html.contains("var LRCharts = (function"),
        "the chart code is inlined under the same hash"
    );
    assert!(html.contains("content=\"\""), "no CSRF token in a snapshot");
    assert!(!html.contains("<script>alert"));
    assert!(html.contains("\\u003cscript\\u003ealert(1)"));
    assert!(
        !html.contains("tail secret line"),
        "last lines are log text, kept out without logs"
    );
    assert!(!html.contains("secret line"));

    let logs = vec![(
        JobId("j-run".into()),
        "secret line\n</script><b>".to_string(),
    )];
    let with_logs = render_snapshot(&snapshot, &logs);
    assert_self_contained(&with_logs);
    assert!(with_logs.contains("secret line"));
    assert!(with_logs.contains("tail secret line"));
    assert!(!with_logs.contains("</script><b>"));
}

#[test]
fn job_card_shows_secret_names_without_values() {
    let mut snapshot = common::snapshot();
    snapshot.jobs[0].detail.secrets = vec!["registry_auth".into(), "signing".into()];
    let html = render_snapshot(&snapshot, &[]);
    assert!(
        html.contains("\"secrets\":[\"registry_auth\",\"signing\"]"),
        "the card data carries the names"
    );
    let script = include_str!("../src/page.js");
    let card = &script[script.find("function fillCard(").unwrap()..];
    let card = &card[..card.find("var dl").unwrap()];
    assert!(
        card.contains("[\"Secrets\", (d.secrets || []).join(\", \")]"),
        "the card lists the names under Secrets"
    );
    let detail = serde_json::to_value(&snapshot.jobs[0].detail).unwrap();
    let mut keys: Vec<&str> = detail
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "cancelled_by",
            "cwd",
            "github_run_url",
            "note",
            "os_user",
            "secrets",
            "source",
            "steps",
            "summary",
            "wait_reason"
        ],
        "the card model has no field a secret value could travel in"
    );
    let mut with_value = detail.clone();
    with_value["secrets"] = serde_json::json!([{"name": "registry_auth", "value": "hunter2"}]);
    assert!(
        serde_json::from_value::<lr_proto::JobDetail>(with_value).is_err(),
        "a secret entry is a bare name: an entry with a value does not fit the model"
    );
}

#[test]
fn job_card_shows_the_end_in_words() {
    let mut snapshot = common::snapshot();
    snapshot.jobs[0].detail.summary.reason = Some(lr_proto::ReasonCode::SenderGone);
    snapshot.jobs[0].ending = Some("cancelled by the hub (sender_gone)".into());
    let html = render_snapshot(&snapshot, &[]);
    assert!(
        html.contains("\"reason\":\"sender_gone\""),
        "the card data carries the code"
    );
    assert!(html.contains("\"ending\":\"cancelled by the hub (sender_gone)\""));
    let script = include_str!("../src/page.js");
    let card = &script[script.find("function fillCard(").unwrap()..];
    let card = &card[..card.find("var dl").unwrap()];
    assert!(
        card.contains("s = d.summary"),
        "s is the summary of the card"
    );
    assert!(
        card.contains("[\"Outcome\", j.ending]"),
        "the card lists the end in words under Outcome"
    );
}

#[test]
fn job_card_shows_peaks() {
    let mut snapshot = common::snapshot();
    snapshot.jobs[0].detail.summary.reason = Some(lr_proto::ReasonCode::ResourceExceeded);
    snapshot.jobs[0].detail.summary.peak_mem_mb = Some(900);
    snapshot.jobs[0].detail.summary.peak_disk_mb = Some(40);
    snapshot.jobs[0].detail.summary.cpu_held = Some(lr_core::CpuHeld {
        held_ms: 4_600,
        run_ms: 12_000,
        cores: 6.0,
    });
    let html = render_snapshot(&snapshot, &[]);
    assert!(
        html.contains("\"reason\":\"resource_exceeded\""),
        "the card data carries the code"
    );
    assert!(html.contains("\"peak_mem_mb\":900") && html.contains("\"peak_disk_mb\":40"));
    let script = include_str!("../src/page.js");
    let card = &script[script.find("function fillCard(").unwrap()..];
    let card = &card[..card.find("var dl").unwrap()];
    assert!(card.contains("[\"Peak memory\", s.peak_mem_mb"));
    assert!(card.contains("[\"Peak disk\", s.peak_disk_mb"));
    assert!(html.contains("\"held_ms\":4600"));
    assert!(card.contains("[\"CPU quota\", s.cpu_held"));
}

#[test]
fn the_snapshot_carries_the_nodes_tab_and_the_graph_code() {
    let html = render_snapshot(&common::snapshot(), &[]);
    assert!(html.contains("data-tab=\"nodes\"") && html.contains("id=\"tab-nodes\""));
    assert!(html.contains("id=\"node-card\""));
    assert!(html.contains("function buildGraph(") && html.contains("function layoutGraph("));
    assert!(html.contains("function renderNodes("));
    assert!(html.contains("id=\"queue-count\""));
}

#[test]
fn the_nodes_tab_lists_an_unmanaged_runner_with_a_state_and_the_pool_share() {
    let mut snap = common::snapshot();
    snap.runners = vec![serde_json::from_value(serde_json::json!({
        "broker": "home", "stale": false,
        "pool": {"used_mem_mb": 16384, "total_mem_mb": 16384, "used_cpu": 8, "total_cpu": 8},
        "runners": [{"name": "gh-held", "online": true, "last_seen": null, "kind": "unmanaged",
            "caps": {"platforms": [], "mem_mb": 16384, "cpu": 8, "disk_mb": 0,
                "programs": [], "tags": [], "services": {}},
            "free_mem_mb": 0, "free_cpu": 0, "held_tags": [], "services": [], "unmet": [],
            "unmanaged": {"kind": "actions", "dir": "/opt/runner", "ttl_s": 7200, "state": "held",
                "held_since": 1700000000000u64, "hooks_seen_at": 1700000000000u64, "last_hook": "job-started"}}]
    }))
    .unwrap()];
    let html = render_snapshot(&snap, &[]);
    assert!(
        html.contains("\"name\":\"gh-held\""),
        "the runner is in the page data"
    );
    assert!(html.contains("\"kind\":\"unmanaged\"") && html.contains("\"state\":\"held\""));
    let graph = &html[html.find("function graphRunner(").unwrap()..];
    let graph = &graph[..graph.find("function graphMachine(").unwrap()];
    assert!(graph.contains("unmanaged"));
    let runner = &html[html.find("function nodeRunner(").unwrap()..];
    let runner = &runner[..runner.find("function nodeColumn(").unwrap()];
    for want in ["unmanaged", "unmanagedWord(", "pool fully held"] {
        assert!(runner.contains(want), "{want}");
    }
    assert!(html.contains("\"holds the pool\""));
}

#[test]
fn the_style_turns_rows_into_cards_on_narrow_screens() {
    let html = render_snapshot(&common::snapshot(), &[]);
    let style = &html[html.find("<style>").unwrap()..html.find("</style>").unwrap()];
    for want in [
        "@media (max-width: 640px)",
        "content: attr(data-label)",
        ".menu-item",
        "[hidden] { display: none !important; }",
    ] {
        assert!(style.contains(want), "{want}");
    }
    let header = &html[html.find("<header").unwrap()..html.find("</header>").unwrap()];
    assert!(header.contains("id=\"menu-toggle\""), "{header}");
    assert!(!header.contains("live-only"), "a snapshot has the menu too");
    for want in [
        "class=\"filters menu-item\" id=\"filters\"",
        "id=\"ld-controls\" class=\"ld-controls menu-item\"",
        "id=\"sort-bar\" class=\"bar menu-item\"",
    ] {
        assert!(html.contains(want), "{want}");
    }
}

#[test]
fn the_phone_menu_is_one_popup_and_long_names_wrap() {
    let html = render_snapshot(&common::snapshot(), &[]);
    let menu = &html[html.find("id=\"menu\"").unwrap()..html.find("<main>").unwrap()];
    for id in [
        "menu-close",
        "filters",
        "sort-bar",
        "ld-controls",
        "menu-nodes",
    ] {
        assert!(menu.contains(&format!("id=\"{id}\"")), "{id}");
    }
    let style = &html[html.find("<style>").unwrap()..html.find("</style>").unwrap()];
    for want in [
        "body.menu-open .menu { display: block; position: fixed;",
        ".node-filters label, .ld-controls label { white-space: normal; overflow-wrap: anywhere; max-width: 100%; }",
    ] {
        assert!(style.contains(want), "{want}");
    }
}

#[test]
fn a_wrapped_link_in_a_card_starts_at_the_left() {
    let html = render_snapshot(&common::snapshot(), &[]);
    let rule = &html[html.find(".lnk {").unwrap()..];
    let rule = &rule[..rule.find('}').unwrap()];
    assert!(rule.contains("text-align: left"), "{rule}");
}

#[test]
fn snapshot_has_no_profiles_tab() {
    let html = render_snapshot(&common::snapshot(), &[]);
    assert!(html.contains("data-tab=\"nodes\""));
    assert!(!html.contains("data-tab=\"profiles\""));
    assert!(!html.contains("id=\"tab-profiles\""));
    assert!(!html.contains("id=\"forget-dialog\""));
    assert!(!html.contains("id=\"profile-card\""));
    assert!(!html.contains("id=\"pf-filters\""));
}

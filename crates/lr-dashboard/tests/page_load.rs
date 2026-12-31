mod common;

use serde_json::{json, Value};

const DOM: &str = include_str!("page_dom.js");
const CHARTS: &str = include_str!("../src/page_charts.js");
const LOAD: &str = include_str!("../src/page_load.js");
const GRAPH: &str = include_str!("../src/page_graph.js");
const PAGE: &str = include_str!("../src/page.js");
const HTML: &str = include_str!("../src/page.html");

const LIVE: &str = "{ live: true, logs: {} }";

fn summary(min: u64, avg: u64, median: u64, p95: u64, max: u64) -> Value {
    json!({"count": 5, "min": min, "avg": avg, "median": median, "p95": p95, "max": max})
}

fn report() -> Value {
    let jobs = json!({
        "run_ms": summary(10_000, 90_000, 80_000, 300_000, 400_000),
        "req_mem_mb": summary(512, 2048, 2048, 4096, 8192),
        "req_cpu": summary(1, 2, 2, 4, 4),
        "req_timeout_s": summary(600, 1200, 1200, 1800, 3600),
        "peak_mem_mb": summary(100, 900, 800, 3000, 3500),
        "peak_vs_req_pct": summary(5, 44, 40, 80, 91)
    });
    let row = |extra: Value| {
        let mut v = jobs.clone();
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    let v = json!({
        "taken_at": 1_700_000_100_000u64,
        "since": 1_700_000_100_000u64 - 86_400_000,
        "truncated": false,
        "brokers": [
            row(json!({"name": "home", "runners": 2, "mem_mb": 32768, "cpu": 16, "runs": 30, "lost": 1,
                "busy_ms": 36_000_000u64, "mem_fill_bp": 4200, "cpu_fill_bp": 3100})),
            row(json!({"name": "vps", "runners": 1, "mem_mb": 4096, "cpu": 4, "runs": 10, "lost": 0,
                "busy_ms": 12_000_000u64, "mem_fill_bp": 1500, "cpu_fill_bp": 900}))
        ],
        "runners": [
            row(json!({"name": "box-1", "broker": "home", "runners": 1, "mem_mb": 16384, "cpu": 8, "runs": 25,
                "lost": 1, "busy_ms": 30_000_000u64})),
            row(json!({"name": "box-2", "broker": "home", "runners": 1, "mem_mb": 16384, "cpu": 8, "runs": 5,
                "busy_ms": 6_000_000u64})),
            row(json!({"name": "vps-1", "broker": "vps", "runners": 1, "mem_mb": 4096, "cpu": 4, "runs": 10,
                "busy_ms": 12_000_000u64}))
        ],
        "clients": [
            row(json!({"name": "alex@laptop", "key": "c-alex", "runs": 28, "busy_ms": 40_000_000u64,
                "wait_ms": summary(0, 60_000, 30_000, 240_000, 600_000)})),
            row(json!({"name": "key-7", "key": "key-7", "runs": 12, "busy_ms": 8_000_000u64,
                "wait_ms": summary(1_000, 1_500_000, 1_234_000, 2_000_000, 2_500_000)}))
        ],
        "wait_ms": summary(0, 4_000_000, 4_242_000, 5_000_000, 6_000_000),
        "without_load": []
    });
    serde_json::from_value::<lr_proto::LoadReport>(v.clone()).expect("the fixture is a LoadReport");
    v
}

const HELP: &str = r##"
  var asks = function () { return urls.filter(function (u) { return u.indexOf("/api/load") === 0; }); };
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  var find = function (root, pred, acc) { acc = acc || []; if (pred(root)) acc.push(root); (root.children || []).forEach(function (c) { find(c, pred, acc); }); return acc; };
  var block = function (name) { var b = find($("ld-blocks"), function (n) { return n.attrs && n.attrs["data-block"] === name; })[0]; return b ? b.text() : null; };
  var shown = function () { return $("ld-note").text() + "\n" + $("ld-blocks").text(); };
  var set = function (id, value) { $(id).value = value; $(id).fire("change"); };
  var later = [], plainTimeout = setTimeout;
  globalThis.setTimeout = function (f, ms) { if (ms === 300) { later.push(f); return 0; } return plainTimeout(f, ms); };
"##;

fn run_with(config: &str, report: &Value, scenario: &str, test: &str) -> Value {
    let first = serde_json::to_string(&common::snapshot()).unwrap();
    let program = format!(
        "{DOM}\nstart({config}, {first});\nloadData = {report};\n{CHARTS}\n{LOAD}\n{GRAPH}\n{PAGE}\n\
         var $ = function (id) {{ return document.getElementById(id); }};\n\
         (async function () {{ var out = {{}};\n{HELP}\n{scenario}\n\
         console.log(JSON.stringify(out)); }}()).catch(function (e) {{ console.error(e); process.exit(1); }});"
    );
    common::node::run(&program, test)
}

fn run(scenario: &str, test: &str) -> Value {
    run_with(LIVE, &report(), scenario, test)
}

fn text(out: &Value, key: &str) -> String {
    out[key].as_str().unwrap_or_default().to_string()
}

#[test]
fn opening_the_stats_tab_asks_for_the_load_once_and_a_snapshot_refresh_does_not_ask_again() {
    let out = run(
        r##"
  sources[0].onopen(); await tick();
  out.before = asks().length;
  press("g"); press("s"); await tick();
  out.opened = asks().slice();
  out.hidden = $("tab-stats").hidden;
  out.text = shown();
  sources[0].listeners.update(); later.splice(0).forEach(function (f) { f(); }); await tick();
  sources[0].onopen(); await tick();
  out.after = asks().length;
  out.again = shown();
"##,
        "opening_the_stats_tab_asks_once",
    );
    assert_eq!(out["before"], 0, "{out}");
    assert_eq!(out["opened"], json!(["/api/load?period=86400"]), "{out}");
    assert_eq!(out["hidden"], false, "g s opens the tab: {out}");
    assert!(text(&out, "text").contains("home"), "{out}");
    assert_eq!(out["after"], 1, "a snapshot refresh does not ask: {out}");
    assert!(text(&out, "again").contains("home"), "{out}");
}

#[test]
fn refresh_asks_again_and_changing_a_control_asks_again() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  $("ld-refresh").fire("click"); await tick();
  out.refreshed = asks().length;
  set("ld-period", "3600"); await tick();
  out.period = asks().slice();
  $("ld-show-hub").checked = false; $("ld-show-hub").fire("change"); await tick();
  out.toggled = asks().length;
  out.stamp = $("ld-stamp").textContent;
"##,
        "refresh_asks_again",
    );
    assert_eq!(out["refreshed"], 2, "{out}");
    assert_eq!(out["period"][2], "/api/load?period=3600", "{out}");
    assert_eq!(out["toggled"], 3, "a block toggle only redraws: {out}");
    let stamp = text(&out, "stamp");
    assert!(
        stamp.starts_with("as of ") && stamp.len() == "as of HH:MM:SS".len(),
        "{stamp}"
    );
}

#[test]
fn the_common_filter_bar_is_hidden_on_the_stats_tab_only() {
    let out = run(
        r##"
  out.queue = $("filters").hidden;
  press("g"); press("s"); await tick();
  out.stats = $("filters").hidden;
  press("g"); press("q"); await tick();
  out.back = $("filters").hidden;
"##,
        "the_common_filter_bar_is_hidden_on_the_stats_tab_only",
    );
    assert_eq!(out["queue"], false, "{out}");
    assert_eq!(out["stats"], true, "{out}");
    assert_eq!(out["back"], false, "{out}");
}

#[test]
fn the_nodes_tab_has_no_job_filters() {
    let out = run(
        r##"
  press("g"); press("n"); await tick();
  out.nodes = $("filters").hidden;
  press("g"); press("h"); await tick();
  out.history = $("filters").hidden;
"##,
        "the_nodes_tab_has_no_job_filters",
    );
    assert_eq!(out["nodes"], true, "{out}");
    assert_eq!(out["history"], false, "{out}");
}

#[test]
fn the_ask_carries_period_and_filters() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  set("ld-period", "3600"); await tick();
  set("ld-broker", "vps"); await tick();
  out.broker = asks().pop();
  set("ld-runner", "vps-1"); await tick();
  set("ld-client", "key 7"); await tick();
  out.all = asks().pop();
  set("ld-period", "custom"); await tick();
  set("ld-hours", "2"); await tick();
  out.custom = asks().pop();
  out.brokers = $("ld-broker").children.map(function (o) { return o.attrs.value; });
"##,
        "the_ask_carries_period_and_filters",
    );
    assert_eq!(out["broker"], "/api/load?period=3600&broker=vps", "{out}");
    assert_eq!(
        out["all"], "/api/load?period=3600&broker=vps&runner=vps-1&client=key%207",
        "{out}"
    );
    assert_eq!(
        out["custom"], "/api/load?period=7200&broker=vps&runner=vps-1&client=key%207",
        "{out}"
    );
    assert_eq!(out["brokers"], json!(["", "home", "vps"]), "{out}");
}

#[test]
fn grouping_by_runner_or_client_redraws_without_a_new_ask() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.broker = block("group");
  set("ld-group", "runner"); await tick();
  out.runner = block("group");
  out.runnerJobs = block("jobs");
  set("ld-group", "client"); await tick();
  out.client = block("group");
  set("ld-metric", "runs"); await tick();
  out.runs = block("group");
  out.asks = asks().length;
"##,
        "grouping_redraws_without_a_new_ask",
    );
    let broker = text(&out, "broker");
    assert!(broker.contains("home (2 runners)"), "{broker}");
    assert!(broker.contains("10h0m · 75% of all busy time"), "{broker}");
    let runner = text(&out, "runner");
    assert!(
        runner.contains("box-1")
            && runner.contains("vps-1")
            && !runner.contains("home (2 runners)"),
        "{runner}"
    );
    assert!(
        text(&out, "runnerJobs").contains("box-2 · home — 5 jobs"),
        "{out}"
    );
    let client = text(&out, "client");
    assert!(
        client.contains("key-7"),
        "a client without a label is named by its key: {client}"
    );
    assert!(text(&out, "runs").contains("28 runs · 70%"), "{out}");
    assert_eq!(out["asks"], 1, "{out}");
}

#[test]
fn the_fill_metric_is_available_for_brokers_only_and_a_switch_away_resets_it_to_busy() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.enabled = !$("ld-metric-fill").disabled;
  set("ld-metric", "fill"); await tick();
  out.fill = block("group");
  set("ld-group", "runner"); await tick();
  out.metric = $("ld-metric").value;
  out.disabled = $("ld-metric-fill").disabled;
  out.runner = block("group");
  set("ld-group", "broker"); await tick();
  out.back = { metric: $("ld-metric").value, disabled: $("ld-metric-fill").disabled };
"##,
        "the_fill_metric_is_for_brokers_only",
    );
    assert_eq!(out["enabled"], true, "{out}");
    let fill = text(&out, "fill");
    assert!(fill.contains("home · memory"), "{fill}");
    assert!(fill.contains("42% of 32 GB on average"), "{fill}");
    assert!(fill.contains("31% of 16 cores on average"), "{fill}");
    assert_eq!(out["metric"], "busy", "{out}");
    assert_eq!(out["disabled"], true, "{out}");
    assert!(!text(&out, "runner").contains("on average"), "{out}");
    assert_eq!(
        out["back"],
        json!({"metric": "busy", "disabled": false}),
        "{out}"
    );
}

#[test]
fn wait_is_in_the_hub_block_and_in_no_group_row() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.hub = block("hub");
  out.groups = [];
  ["broker", "runner", "client"].forEach(function (g) {
    set("ld-group", g);
    ["busy", "runs"].forEach(function (m) { set("ld-metric", m); out.groups.push(block("group")); });
  });
  out.jobs = block("jobs");
  $("ld-show-hub").checked = false; $("ld-show-hub").fire("change");
  out.hidden = block("hub");
"##,
        "wait_is_in_the_hub_block",
    );
    let hub = text(&out, "hub");
    for want in [
        "all orders",
        "1h10m",
        "by client: key-7",
        "20m34s",
        "by client: alex@laptop",
        "30s",
    ] {
        assert!(hub.contains(want), "{want} in {hub}");
    }
    for g in out["groups"].as_array().unwrap() {
        let g = g.as_str().unwrap();
        assert!(
            !g.contains("1h10m") && !g.contains("20m34s") && !g.to_lowercase().contains("wait"),
            "{g}"
        );
    }
    assert!(!text(&out, "jobs").contains("20m34s"), "{out}");
    assert_eq!(out["hidden"], Value::Null, "{out}");
}

#[test]
fn a_broker_without_load_is_named_in_a_note() {
    let mut r = report();
    r["without_load"] = json!(["ci-box", "old"]);
    let out = run_with(
        LIVE,
        &r,
        r##"press("g"); press("s"); await tick(); out.text = shown();"##,
        "a_broker_without_load",
    );
    let shown = text(&out, "text");
    assert!(
        shown.contains("No statistics from: ci-box, old."),
        "{shown}"
    );
    assert!(!shown.contains("oldest are left out"), "{shown}");
}

fn own_only(mut r: Value, brokers: &[usize], runs: u64) -> Value {
    for i in brokers {
        r["brokers"][*i]["own_only"] = json!(true);
        r["brokers"][*i]["others"] = json!({"runs": runs, "busy_ms": 3_600_000u64});
    }
    r
}

const MARKS: &str = r##"
  press("g"); press("s"); await tick();
  var rowText = function (name) { return find($("ld-blocks"), function (n) { return n.attrs && n.attrs["data-broker"] === name; })[0].text(); };
  var hints = function () { return find($("ld-blocks"), function (n) { return n.className === "hint" && n.text().indexOf("only your own") >= 0; }).map(function (n) { return n.text(); }); };
  var marks = function () { return find($("ld-blocks"), function (n) { return n.tagName === "TEXT" && n.textContent.indexOf("own runs only") === 0; }).length; };
  var notes = function () { return find($("ld-blocks"), function (n) { return n.className.indexOf("note") === 0; }).map(function (n) { return n.text(); }); };
"##;

#[test]
fn a_broker_that_counts_only_your_runs_is_marked_in_its_row_with_one_hint_under_the_chart() {
    let out = run_with(
        LIVE,
        &own_only(report(), &[1], 162),
        &format!(
            r##"{MARKS}
  out.vps = rowText("vps"); out.home = rowText("home"); out.hints = hints(); out.notes = notes();
  out.group = block("group");
  set("ld-metric", "runs"); await tick();
  out.runs = rowText("vps");
  set("ld-metric", "fill"); await tick();
  out.fill = marks();
"##
        ),
        "a_broker_that_counts_only_your_runs",
    );
    let vps = text(&out, "vps");
    assert!(vps.contains("own runs only · others 1h0m"), "{vps}");
    assert!(!text(&out, "home").contains("own runs only"), "{out}");
    assert_eq!(
        out["hints"],
        json!(["vps: only your own runs are counted (you do not own this broker)."]),
        "{out}"
    );
    assert_eq!(out["notes"], json!([]), "{out}");
    let group = text(&out, "group");
    assert!(
        group.find("own runs only").unwrap() < group.find("vps: only your own").unwrap(),
        "{group}"
    );
    let runs = text(&out, "runs");
    assert!(runs.contains("own runs only · others 162 runs"), "{runs}");
    assert_eq!(out["fill"], 1, "{out}");
}

#[test]
fn others_without_runs_are_not_named_and_several_brokers_share_one_hint() {
    let out = run_with(
        LIVE,
        &own_only(report(), &[0, 1], 0),
        &format!(r##"{MARKS} out.vps = rowText("vps"); out.hints = hints(); out.all = shown();"##),
        "others_without_runs_are_not_named",
    );
    assert!(text(&out, "vps").contains("own runs only"), "{out}");
    assert!(!text(&out, "all").contains("others"), "{out}");
    assert_eq!(
        out["hints"],
        json!(["home, vps: only your own runs are counted (you do not own these brokers)."]),
        "{out}"
    );
}

#[test]
fn grouped_by_runner_the_runners_of_a_broker_that_counts_only_your_runs_are_marked() {
    let out = run_with(
        LIVE,
        &own_only(report(), &[1], 162),
        &format!(
            r##"{MARKS}
  set("ld-group", "runner"); await tick();
  out.group = block("group"); out.hints = hints(); out.marks = marks();
"##
        ),
        "runners_of_a_broker_that_counts_only_your_runs",
    );
    let group = text(&out, "group");
    assert_eq!(out["marks"], 1, "{out}");
    assert!(
        group.find("vps-1").unwrap() < group.find("own runs only").unwrap(),
        "{group}"
    );
    assert!(!group.contains("others"), "{group}");
    assert_eq!(out["hints"].as_array().unwrap().len(), 1, "{out}");
}

#[test]
fn the_own_only_mark_of_an_older_answer_is_grey_with_its_row() {
    let mut old = own_only(report(), &[0, 1], 3);
    old["stale"] = json!(["vps"]);
    let out = run_with(
        LIVE,
        &old,
        &format!(
            r##"{MARKS}
  out.grey = find($("ld-blocks"), function (n) {{ return /\bstale\b/.test(n.attrs["class"] || "") && n.text().indexOf("own runs only") >= 0; }}).map(function (n) {{ return n.text(); }});
"##
        ),
        "own_only_mark_of_an_older_answer",
    );
    let grey = out["grey"].as_array().unwrap();
    assert_eq!(grey.len(), 1, "{out}");
    assert!(grey[0].as_str().unwrap().contains("vps"), "{out}");
    assert!(!grey[0].as_str().unwrap().contains("home"), "{out}");
}

#[test]
fn a_broker_that_failed_with_its_old_figures_shown_is_named_in_the_mark() {
    let mut r = report();
    r["without_load"] = json!(["old", "vps"]);
    r["stale"] = json!(["vps"]);
    let out = run_with(
        LIVE,
        &r,
        r##"
  press("g"); press("s"); await tick();
  out.text = shown();
  out.mark = ["ld-wait", "head-wait"].map(function (id) { return [$(id).textContent, $(id).title]; });
"##,
        "a_broker_that_failed_with_old_figures",
    );
    let shown = text(&out, "text");
    assert!(shown.contains("No statistics from: old."), "{shown}");
    assert!(shown.contains("vps (1 runner)"), "{shown}");
    let mark = json!([
        "no answer: vps",
        "figures may be missing or out of date, no answer from: vps (its last figures are shown)"
    ]);
    assert_eq!(out["mark"], json!([mark, mark]), "{out}");
}

#[test]
fn a_truncated_report_shows_its_note() {
    let mut r = report();
    r["truncated"] = json!(true);
    let out = run_with(
        LIVE,
        &r,
        r##"press("g"); press("s"); await tick(); out.text = shown();"##,
        "a_truncated_report",
    );
    let shown = text(&out, "text");
    assert!(
        shown.contains("The broker holds more runs than were counted; the oldest are left out."),
        "{shown}"
    );
    assert!(!shown.contains("No statistics from"), "{shown}");
}

#[test]
fn a_static_snapshot_says_statistics_are_live_only_and_asks_nothing() {
    let out = run_with(
        "{ live: false, logs: {} }",
        &report(),
        r##"
  press("g"); press("s"); await tick();
  location.hash = "#tab=stats&ld_period=3600"; handlers.hashchange(); await tick();
  out.text = shown();
  out.controls = $("ld-controls").hidden;
  out.asks = asks().length;
  out.fetches = fetches.length;
"##,
        "a_static_snapshot_asks_nothing",
    );
    assert_eq!(
        text(&out, "text").trim(),
        "Statistics are shown by the live dashboard.",
        "{out}"
    );
    assert_eq!(out["controls"], true, "{out}");
    assert_eq!(out["asks"], 0, "{out}");
    assert_eq!(out["fetches"], 0, "{out}");
}

#[test]
fn the_choice_is_kept_in_the_address_and_restored() {
    let out = run(
        r##"
  var saved = {};
  localStorage.setItem = function (k, v) { saved[k] = v; };
  localStorage.getItem = function (k) { return saved[k] == null ? null : saved[k]; };
  press("g"); press("s"); await tick();
  out.plain = location.hash;
  set("ld-group", "client"); set("ld-metric", "runs"); set("ld-period", "604800"); await tick();
  set("ld-broker", "vps"); await tick();
  $("ld-show-lost").checked = false; $("ld-show-lost").fire("change");
  out.hash = location.hash;
  out.stored = JSON.parse(saved["lr.load"]);
  location.hash = "#tab=stats&ld_group=runner&ld_period=custom&ld_hours=5&ld_runner=box-1";
  handlers.hashchange(); await tick();
  out.restored = { group: $("ld-group").value, metric: $("ld-metric").value, period: $("ld-period").value,
    hours: $("ld-hours").value, runner: $("ld-runner").value, broker: $("ld-broker").value, ask: asks().pop(),
    lost: $("ld-show-lost").checked, lostBlock: block("lost") };
  saved["lr.load"] = JSON.stringify({ group: "client", metric: "runs", period: "3600", show: { hub: false } });
  location.hash = "#tab=stats";
  handlers.hashchange(); await tick();
  out.fromStore = { group: $("ld-group").value, metric: $("ld-metric").value, ask: asks().pop(), hub: block("hub") };
"##,
        "the_choice_is_kept_in_the_address",
    );
    assert_eq!(
        out["plain"], "#tab=stats",
        "defaults stay out of the address: {out}"
    );
    let hash = text(&out, "hash");
    for want in [
        "tab=stats",
        "ld_group=client",
        "ld_metric=runs",
        "ld_period=604800",
        "ld_broker=vps",
    ] {
        assert!(hash.contains(want), "{want} in {hash}");
    }
    assert_eq!(out["stored"]["group"], "client", "{out}");
    assert_eq!(out["stored"]["show"]["lost"], false, "{out}");
    assert_eq!(
        out["restored"],
        json!({"group": "runner", "metric": "busy", "period": "custom", "hours": "5", "runner": "box-1",
            "broker": "", "ask": "/api/load?period=18000&runner=box-1", "lost": false, "lostBlock": null}),
        "{out}"
    );
    assert_eq!(
        out["fromStore"],
        json!({"group": "client", "metric": "runs", "ask": "/api/load?period=3600", "hub": null}),
        "{out}"
    );
}

#[test]
fn there_is_no_profile_on_the_tab() {
    let part = |from: &str, to: &str| {
        let start = HTML.find(from).unwrap();
        &HTML[start..start + HTML[start..].find(to).unwrap()]
    };
    let controls = part("<div id=\"ld-controls\"", "<div id=\"menu-nodes\"");
    let section = part("<section id=\"tab-stats\"", "</section>");
    assert!(controls.contains("id=\"ld-group\""), "{controls}");
    for markup in [controls, section] {
        assert!(!markup.to_lowercase().contains("profile"), "{markup}");
    }
    let out = run(
        r##"
  location.hash = "#tab=stats&profile=zzz"; handlers.hashchange(); await tick();
  out.texts = [];
  ["broker", "runner", "client"].forEach(function (g) {
    set("ld-group", g);
    ["busy", "runs"].forEach(function (m) { set("ld-metric", m); out.texts.push(shown()); });
  });
"##,
        "there_is_no_profile_on_the_tab",
    );
    let texts = out["texts"].as_array().unwrap();
    assert!(
        texts[0].as_str().unwrap().contains("home"),
        "the profile filter does not hide the load: {out}"
    );
    for t in texts {
        assert!(
            !t.as_str().unwrap().to_lowercase().contains("profile"),
            "{t}"
        );
    }
}

#[test]
fn an_error_from_the_route_shows_its_text_and_keeps_the_last_report() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  loadFail = { status: 503, text: "statistics are not served by this source" };
  $("ld-refresh").fire("click"); await tick();
  out.text = shown();
"##,
        "an_error_from_the_route",
    );
    let shown = text(&out, "text");
    assert!(
        shown.contains("503 statistics are not served by this source"),
        "{shown}"
    );
    assert!(
        shown.contains("home (2 runners)"),
        "the last report stays: {shown}"
    );
}

#[test]
fn the_client_filter_shows_the_label_and_asks_with_the_key() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.options = $("ld-client").children.map(function (o) { return [o.attrs.value, o.textContent]; });
  set("ld-client", "c-alex"); await tick();
  out.ask = asks().pop();
  out.chosen = $("ld-client").value;
"##,
        "the_client_filter_asks_with_the_key",
    );
    assert_eq!(
        out["options"],
        json!([["", "all"], ["c-alex", "alex@laptop"], ["key-7", "key-7"]]),
        "{out}"
    );
    assert_eq!(out["ask"], "/api/load?period=86400&client=c-alex", "{out}");
    assert_eq!(out["chosen"], "c-alex", "{out}");
}

#[test]
fn a_broker_row_expands_into_its_runners_and_closes_again() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  var row = function (name) { return find($("ld-blocks"), function (n) { return n.attrs && n.attrs["data-broker"] === name; })[0]; };
  var subs = function (name) { var s = find($("ld-blocks"), function (n) { return n.attrs && n.attrs["data-runners-of"] === name; })[0]; return s ? s.text() : null; };
  out.closed = { home: subs("home"), expanded: row("home").attrs["aria-expanded"] };
  row("home").fire("click");
  out.open = { home: subs("home"), vps: subs("vps"), expanded: row("home").attrs["aria-expanded"] };
  row("home").fire("click");
  out.again = subs("home");
  out.asks = asks().length;
"##,
        "a_broker_row_expands",
    );
    assert_eq!(out["closed"]["home"], Value::Null, "{out}");
    assert_eq!(out["closed"]["expanded"], "false", "{out}");
    let home = out["open"]["home"].as_str().unwrap();
    assert!(home.contains("box-1") && home.contains("box-2"), "{home}");
    assert!(home.contains("8h20m · 63% of all busy time"), "{home}");
    assert!(!home.contains("vps-1"), "{home}");
    assert_eq!(out["open"]["vps"], Value::Null, "{out}");
    assert_eq!(out["open"]["expanded"], "true", "{out}");
    assert_eq!(out["again"], Value::Null, "a second click closes it: {out}");
    assert_eq!(out["asks"], 1, "opening a row asks nothing: {out}");
}

#[test]
fn a_snapshot_update_does_not_redraw_the_stats_tab() {
    let out = run(
        r##"
  sources[0].onopen(); await tick();
  press("g"); press("s"); await tick();
  var block = $("ld-blocks").children[0], option = $("ld-client").children[1];
  sources[0].listeners.update(); later.splice(0).forEach(function (f) { f(); }); await tick();
  sources[0].onopen(); await tick();
  out.sameBlock = $("ld-blocks").children[0] === block;
  out.sameOption = $("ld-client").children[1] === option;
  out.asks = asks().length;
  set("ld-group", "runner");
  out.redrawn = $("ld-blocks").children[0] !== block;
"##,
        "a_snapshot_update_does_not_redraw",
    );
    assert_eq!(
        out,
        json!({"sameBlock": true, "sameOption": true, "asks": 1, "redrawn": true})
    );
}

#[test]
fn a_late_answer_of_an_older_ask_is_dropped() {
    let mut newer = report();
    newer["brokers"][0]["name"] = json!("newer");
    let scenario = format!(
        r##"
  var pending = [], plainFetch = globalThis.fetch;
  globalThis.fetch = function (u) {{
    if (String(u).indexOf("/api/load") !== 0) return plainFetch(u);
    urls.push(String(u));
    return new Promise(function (res) {{ pending.push(res); }});
  }};
  var answer = function (d) {{ return {{ ok: true, status: 200, json: function () {{ return Promise.resolve(d); }} }}; }};
  var older = JSON.parse(JSON.stringify(loadData)); older.brokers[0].name = "older";
  press("g"); press("s"); await tick();
  $("ld-refresh").fire("click"); await tick();
  pending[1](answer({newer})); await tick();
  pending[0](answer(older)); await tick();
  out.text = $("ld-blocks").text();
  out.asks = asks().length;
"##
    );
    let out = run(&scenario, "a_late_answer_is_dropped");
    let text = text(&out, "text");
    assert!(text.contains("newer"), "{text}");
    assert!(!text.contains("older"), "{text}");
    assert_eq!(out["asks"], 2, "{out}");
}

#[test]
fn the_why_block_shows_only_here_and_any_and_the_as_of_now_note() {
    let mut r = report();
    r["runners"][0]["only_here"] = json!(17);
    r["runners"][0]["any"] = json!(8);
    r["runners"][1]["only_here"] = json!(0);
    r["runners"][1]["any"] = json!(5);
    let out = run_with(
        LIVE,
        &r,
        r##"
  var saved = {};
  localStorage.setItem = function (k, v) { saved[k] = v; };
  localStorage.getItem = function (k) { return saved[k] == null ? null : saved[k]; };
  press("g"); press("s"); await tick();
  out.why = block("why");
  $("ld-show-why").checked = false; $("ld-show-why").fire("change");
  out.hidden = block("why");
  out.stored = JSON.parse(saved["lr.load"]).show.why;
  location.hash = "#tab=stats"; handlers.hashchange(); await tick();
  out.restored = { box: $("ld-show-why").checked, why: block("why") };
"##,
        "the_why_block_shows_only_here_and_any",
    );
    let why = text(&out, "why");
    for want in [
        "box-1",
        "17",
        "8",
        "box-2",
        "fit only this runner",
        "could go to any runner",
        "The verdict is computed from the stored requirements of the orders against the \
         runners as they are now, not as they were then.",
        "It is judged for you, the viewer of this page: the zone of a runner is taken from where \
         you ask, so for the client that sent an order other runners may fit.",
    ] {
        assert!(why.contains(want), "{want} in {why}");
    }
    assert!(
        !why.contains("vps-1"),
        "a runner without the counts is not listed: {why}"
    );
    assert_eq!(out["hidden"], Value::Null, "{out}");
    assert_eq!(out["stored"], false, "{out}");
    assert_eq!(out["restored"], json!({"box": false, "why": null}), "{out}");
}

#[test]
fn an_older_broker_without_fits_hides_the_why_block() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.why = block("why");
  out.box = $("ld-show-why").checked;
  out.text = shown();
"##,
        "an_older_broker_without_fits",
    );
    assert_eq!(out["why"], Value::Null, "{out}");
    assert_eq!(out["box"], true, "{out}");
    let shown = text(&out, "text");
    assert!(shown.contains("home (2 runners)"), "{shown}");
    assert!(!shown.to_lowercase().contains("error"), "{shown}");
}

#[test]
fn the_rejected_block_lists_reasons_and_says_the_hub_own_refusals_are_not_here() {
    let mut r = report();
    r["rejected"] = json!([
        {"code": "rejected_pool_memory", "orders": 3, "example": "needs 9 MB, the pool has 4 MB",
         "clients": ["alex@laptop", "key-7"]},
        {"code": "rejected_no_matching_runner", "orders": 1, "example": "no runner has tag gpu",
         "clients": ["key-7"]}
    ]);
    serde_json::from_value::<lr_proto::LoadReport>(r.clone()).expect("a LoadReport");
    let out = run_with(
        LIVE,
        &r,
        r##"
  var saved = {};
  localStorage.setItem = function (k, v) { saved[k] = v; };
  localStorage.getItem = function (k) { return saved[k] == null ? null : saved[k]; };
  press("g"); press("s"); await tick();
  out.rejected = block("rejected");
  $("ld-show-rejected").checked = false; $("ld-show-rejected").fire("change");
  out.hidden = block("rejected");
  out.stored = JSON.parse(saved["lr.load"]).show.rejected;
  location.hash = "#tab=stats"; handlers.hashchange(); await tick();
  out.restored = { box: $("ld-show-rejected").checked, block: block("rejected") };
"##,
        "the_rejected_block_lists_reasons",
    );
    let block = text(&out, "rejected");
    for want in [
        "Rejected orders",
        "rejected_pool_memory",
        "3",
        "needs 9 MB, the pool has 4 MB",
        "alex@laptop, key-7",
        "rejected_no_matching_runner",
        "no runner has tag gpu",
        "Refusals made by the hub itself are not counted here.",
    ] {
        assert!(block.contains(want), "{want} in {block}");
    }
    assert_eq!(out["hidden"], Value::Null, "{out}");
    assert_eq!(out["stored"], false, "{out}");
    assert_eq!(
        out["restored"],
        json!({"box": false, "block": null}),
        "{out}"
    );
}

#[test]
fn a_report_without_the_rejected_field_hides_the_block_and_an_empty_list_says_none() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.block = block("rejected");
  out.box = $("ld-show-rejected").checked;
"##,
        "a_report_without_the_rejected_field",
    );
    assert_eq!(out["block"], Value::Null, "{out}");
    assert_eq!(out["box"], true, "{out}");
    let mut r = report();
    r["rejected"] = json!([]);
    let out = run_with(
        LIVE,
        &r,
        r##"press("g"); press("s"); await tick(); out.block = block("rejected");"##,
        "an_empty_rejected_list",
    );
    let block = text(&out, "block");
    assert!(block.contains("No order was rejected"), "{block}");
    assert!(block.contains("not counted here"), "{block}");
}

#[test]
fn under_a_runner_filter_the_rejected_block_is_one_line_saying_to_clear_the_filter() {
    let mut r = report();
    r["rejected"] = json!([]);
    let out = run_with(
        LIVE,
        &r,
        r##"
  press("g"); press("s"); await tick();
  out.free = block("rejected");
  set("ld-runner", "vps-1"); await tick();
  out.filtered = block("rejected");
"##,
        "the_rejected_block_under_a_runner_filter",
    );
    assert!(
        text(&out, "free").contains("No order was rejected"),
        "{out}"
    );
    let line = text(&out, "filtered");
    assert!(
        line.contains("Rejected orders have no runner; clear the runner filter to see them."),
        "{line}"
    );
    assert!(!line.contains("No order was rejected"), "{line}");
}

#[test]
fn a_custom_period_under_an_hour_is_clamped_to_one_and_written_back_to_the_input() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  set("ld-period", "custom"); await tick();
  set("ld-hours", "0.5"); await tick();
  out.ask = asks().pop();
  out.input = $("ld-hours").value;
"##,
        "a_custom_period_under_an_hour",
    );
    assert_eq!(out["ask"], "/api/load?period=3600", "{out}");
    assert_eq!(out["input"], "1", "{out}");
}

#[test]
fn load_table_cells_name_their_column() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  var hub = find($("ld-blocks"), function (n) { return n.attrs && n.attrs["data-block"] === "hub"; })[0];
  out.rows = find(hub, function (n) { return n.tagName === "TD"; }).map(function (n) { return n.getAttribute("data-label"); }).slice(0, 7);
"##,
        "load_table_cells_name_their_column",
    );
    assert_eq!(
        out["rows"],
        json!(["wait", "orders", "min", "avg", "median", "p95", "max"]),
        "{out}"
    );
}

#[test]
fn a_phone_chart_stacks_label_bar_and_value_and_a_wider_window_redraws_it_in_a_row() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  var chart = function () { return find($("ld-blocks"), function (n) { return n.tagName === "SVG"; })[0]; };
  var y = function (tag, i) { return Number(find(chart(), function (n) { return n.tagName === tag; })[i].attrs.y); };
  out.phone = Number(chart().attrs.width);
  out.order = [y("TEXT", 0), y("RECT", 0), y("TEXT", 1)];
  narrow.matches = false; narrow.listeners.forEach(function (f) { f(); }); await tick();
  out.wide = Number(chart().attrs.width);
  out.asks = asks().length;
"##,
        "a_phone_chart_stacks",
    );
    assert_eq!(out["phone"], 320, "{out}");
    let order: Vec<f64> = serde_json::from_value(out["order"].clone()).unwrap();
    assert!(order[0] < order[1] && order[1] < order[2], "{out}");
    assert_eq!(out["wide"], 640, "{out}");
    assert_eq!(out["asks"], 1, "a redraw does not ask again: {out}");
}

#[test]
fn an_answer_that_comes_during_the_first_ask_of_the_stats_tab_is_not_missed() {
    let mut waiting = report();
    waiting["pending"] = json!(["office"]);
    let out = run_with(
        LIVE,
        &waiting,
        r##"
  press("g"); press("s");
  sources[0].listeners.update({ data: JSON.stringify({ broker: "office", event: { type: "unknown" } }) });
  await tick(); await tick();
  out.asked = asks().length;
"##,
        "statistics_that_come_during_the_first_ask",
    );
    assert_eq!(out["asked"], 2, "{out}");
}

#[test]
fn a_broker_whose_statistics_are_awaited_is_named_and_asked_for_when_it_answers() {
    let mut waiting = report();
    waiting["pending"] = json!(["office"]);
    let full = report();
    let out = run_with(
        LIVE,
        &waiting,
        &format!(
            r##"
  var update = function (broker) {{ sources[0].listeners.update({{ data: JSON.stringify({{ broker: broker, event: {{ type: "unknown" }} }}) }}); }};
  press("g"); press("s"); await tick();
  out.waiting = shown();
  var mark = function () {{ return [$("ld-wait").textContent, $("ld-wait").title, $("head-wait").textContent, $("ld-note").hidden]; }};
  out.mark = mark();
  update("home"); await tick();
  out.other = asks().length;
  update("office"); update("office"); await tick(); await tick();
  out.asked = asks().length;
  loadData = {full};
  update("office"); update("office"); await tick(); await tick();
  out.answered = asks().length;
  out.full = shown();
  out.gone = mark();
  update("office"); sources[0].onopen(); await tick();
  out.settled = asks().length;
"##
        ),
        "statistics_of_a_slow_broker",
    );
    let waiting = text(&out, "waiting");
    assert_eq!(
        out["mark"],
        json!([
            "waiting: office",
            "still waiting for the answer of office; its figures are added when it comes",
            "waiting: office",
            true
        ])
    );
    assert_eq!(out["gone"], json!(["", "", "", true]));
    assert!(waiting.contains("home"), "the rest is shown: {waiting}");
    assert_eq!(out["other"], 1, "another broker does not ask again: {out}");
    assert_eq!(out["asked"], 3, "one ask at a time, then once more: {out}");
    assert_eq!(out["answered"], 4, "the answer needs no other ask: {out}");
    assert!(!text(&out, "full").contains("still waiting"), "{out}");
    assert_eq!(out["settled"], 4, "nothing is awaited any more: {out}");
}

#[test]
fn the_figures_of_an_older_answer_are_grey_and_the_others_are_not() {
    let mut old = report();
    old["pending"] = json!(["vps"]);
    old["stale"] = json!(["vps"]);
    old["rejected"] = json!([]);
    old["runners"][0]["only_here"] = json!(1);
    old["runners"][2]["only_here"] = json!(2);
    let scenario = format!(
        r##"
  var cls = function (n) {{ return (n.className || "") + " " + (n.attrs && n.attrs["class"] || ""); }};
  var grey = function () {{
    var tops = [], walk = function (n) {{ if (/\bstale\b/.test(cls(n))) {{ tops.push(n.text()); return; }} (n.children || []).forEach(walk); }};
    walk($("ld-blocks")); return tops;
  }};
  var group = async function (g, m) {{ set("ld-group", g); set("ld-metric", m); await tick(); return grey(); }};
  press("g"); press("s"); await tick();
  $("ld-show-why").checked = true; $("ld-show-why").fire("change");
  out.broker = await group("broker", "busy");
  out.fill = await group("broker", "fill");
  out.runner = await group("runner", "busy");
  out.client = await group("client", "busy");
  loadData = {next};
  $("ld-refresh").fire("click"); await tick(); await tick();
  out.none = grey();
"##,
        next = report()
    );
    let out = run_with(LIVE, &old, &scenario, "figures_of_an_older_answer");
    for view in ["broker", "fill", "runner"] {
        let grey = out[view].as_array().unwrap();
        let grey: Vec<&str> = grey.iter().map(|t| t.as_str().unwrap()).collect();
        for want in ["vps", "Run time", "Hub: waiting", "Rejected orders"] {
            assert!(
                grey.iter().any(|t| t.contains(want)),
                "{view}: {want} in {grey:?}"
            );
        }
        for text in &grey {
            assert!(
                !text.contains("home") && !text.contains("box-1"),
                "{view}: {text}"
            );
        }
    }
    let client = out["client"].to_string();
    for want in ["Busy time by client", "Hub: waiting", "Jobs: run time"] {
        assert!(client.contains(want), "{want}: {client}");
    }
    assert_eq!(out["none"], json!([]), "{out}");
}

#[test]
fn reset_clears_the_filters_and_the_period_of_the_stats_tab_only() {
    let out = run(
        r##"
  press("g"); press("s"); await tick();
  out.start = $("ld-reset").disabled;
  set("ld-group", "runner"); await tick();
  out.grouped = $("ld-reset").disabled;
  set("ld-broker", "vps"); set("ld-period", "custom"); set("ld-hours", "2"); await tick();
  out.filtered = [$("ld-reset").disabled, $("menu-toggle").textContent];
  $("ld-reset").fire("click"); await tick();
  out.reset = [$("ld-reset").disabled, $("ld-broker").value, $("ld-period").value, $("ld-group").value, location.hash];
  out.asked = asks().pop();
"##,
        "reset_of_the_stats_tab",
    );
    assert_eq!(out["start"], true, "{out}");
    assert_eq!(out["grouped"], true, "a grouping is not a filter: {out}");
    assert_eq!(out["filtered"], json!([false, "Filters (2)"]), "{out}");
    assert_eq!(
        out["reset"],
        json!([true, "", "86400", "runner", "#tab=stats&ld_group=runner"]),
        "{out}"
    );
    assert_eq!(out["asked"], "/api/load?period=86400", "{out}");
}

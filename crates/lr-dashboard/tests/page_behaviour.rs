mod common;

use lr_core::{JobState, StepState, Timestamp};
use lr_proto::{DashboardSnapshot, StepView};
use serde_json::Value;

const DOM: &str = include_str!("page_dom.js");
const CHARTS: &str = include_str!("../src/page_charts.js");
const LOAD: &str = include_str!("../src/page_load.js");
const GRAPH: &str = include_str!("../src/page_graph.js");
const PAGE: &str = include_str!("../src/page.js");

const LOG: &str = "=== started on runner box-1 at 5 ===\n\
                   === step build | project=beta ===\nb1\n\
                   === step test ===\nt1\n";

fn step(ord: u32, name: &str, state: StepState) -> StepView {
    StepView {
        ord,
        name: name.into(),
        state,
        exit_code: None,
        started_at: (state != StepState::Queued).then_some(Timestamp(1_700_000_000_000)),
        finished_at: None,
        timeout_s: 600,
    }
}

fn running(build: StepState, test: StepState, job: JobState) -> String {
    let mut snap: DashboardSnapshot = common::snapshot();
    let run = &mut snap.jobs[0].detail;
    run.summary.state = job;
    run.summary.started_at = Some(Timestamp(1_700_000_000_000));
    run.steps = vec![step(0, "build", build), step(1, "test", test)];
    let mut v = serde_json::to_value(&snap).unwrap();
    v["runners"] = serde_json::json!([{
        "broker": "home", "stale": false,
        "pool": {"used_mem_mb": 0, "total_mem_mb": 16384, "used_cpu": 0, "total_cpu": 8},
        "runners": [{"name": "box-1", "online": true, "last_seen": null,
            "caps": {"platforms": ["windows"], "mem_mb": 16384, "cpu": 8},
            "free_mem_mb": 16384, "free_cpu": 8, "held_tags": [], "services": [], "unmet": []}]
    }]);
    v.to_string()
}

fn run(scenario: &str, test: &str) -> Value {
    run_with("{ live: true, logs: {} }", scenario, test)
}

fn run_with(config: &str, scenario: &str, test: &str) -> Value {
    let first = running(StepState::Running, StepState::Queued, JobState::Running);
    run_snapshot(config, &first, scenario, test)
}

fn run_snapshot(config: &str, first: &str, scenario: &str, test: &str) -> Value {
    let program = format!(
        "{DOM}\nstart({config}, {first});\n{CHARTS}\n{LOAD}\n{GRAPH}\n{PAGE}\n\
         var $ = function (id) {{ return document.getElementById(id); }};\n\
         var LOG = {};\n\
         (async function () {{ var out = {{}};\n{scenario}\n\
         console.log(JSON.stringify(out)); }}()).catch(function (e) {{ console.error(e); process.exit(1); }});",
        serde_json::to_string(LOG).unwrap()
    );
    common::node::run(&program, test)
}

const CARD: &str = r#"
  var steps = function () { return $("card-steps").children.map(function (s) { return s.className; }); };
  var seen = function () { return { steps: steps(), title: $("log-title").textContent, log: $("log").textContent }; };
  sources[0].onopen(); await tick();
  logText = LOG;
  $("queue-body").children[0].fire("click"); await tick();
  out.opened = seen();
  $("card-steps").children[1].fire("click");
  out.picked = seen();
  $("card-steps").children[1].fire("click");
  out.unpicked = seen();
"#;

#[test]
fn the_card_shows_the_log_of_the_running_step_and_of_the_step_clicked() {
    let out = run(CARD, "the_card_shows_the_log_of_the_running_step");
    assert_eq!(out["opened"]["steps"][0], "step chosen", "{out}");
    assert_eq!(out["opened"]["title"], "Log · step build");
    assert_eq!(
        out["opened"]["log"],
        "=== step build | project=beta ===\nb1"
    );
    assert_eq!(out["picked"]["steps"][1], "step chosen");
    assert_eq!(out["picked"]["steps"][0], "step");
    assert_eq!(out["picked"]["title"], "Log · step test");
    assert_eq!(out["picked"]["log"], "=== step test ===\nt1\n");
    assert_eq!(
        out["unpicked"]["title"], "Log",
        "a second click shows the whole log"
    );
    assert_eq!(out["unpicked"]["log"], LOG);
}

const CLOCK: &str = r#"
  var clock = 1700000030000;
  Date.now = function () { return clock; };
  var cell = function () {
    var tds = $("queue-body").children[0].children;
    return tds.filter(function (td) { return td.getAttribute("data-col") === "wait"; })[0].textContent;
  };
  var bar = function () { return $("card-steps").children[0].children[2].textContent; };
  var tickSecond = function () { intervals.filter(function (i) { return i.ms === 1000; }).forEach(function (i) { i.f(); }); };
  sources[0].onopen(); await tick();
  logText = LOG;
  $("queue-body").children[0].fire("click"); await tick();
  out.before = { grid: cell(), card: bar() };
  clock += 5000;
  tickSecond();
  out.after = { grid: cell(), card: bar() };
"#;

#[test]
fn the_time_of_a_running_job_ticks_in_the_grid_and_in_the_card_without_a_new_snapshot() {
    let out = run(CLOCK, "the_time_of_a_running_job_ticks");
    assert_eq!(out["before"]["grid"], "30s / 20m0s", "{out}");
    assert_eq!(out["before"]["card"], "30s / 10m0s");
    assert_eq!(out["after"]["grid"], "35s / 20m0s", "{out}");
    assert_eq!(out["after"]["card"], "35s / 10m0s");
}

const RESTART: &str = r#"
  var clock = 1700000000000;
  Date.now = function () { return clock; };
  var shown = function () { return { hidden: $("conn-hint").hidden, text: $("conn-hint").textContent }; };
  sources[0].onopen(); await tick();
  sources[0].onerror();
  out.first = shown();
  clock += 59000; sources[0].onerror();
  out.before_a_minute = shown();
  clock += 2000; sources[0].onerror();
  out.after_a_minute = shown();
  sources[0].onopen(); await tick();
  out.back = shown();
  clock += 100000; sources[0].onerror();
  out.new_outage = shown();
"#;

#[test]
fn a_page_that_cannot_reconnect_for_a_minute_says_to_ask_for_a_new_link() {
    let out = run(RESTART, "a_page_that_cannot_reconnect_for_a_minute");
    assert_eq!(out["first"]["hidden"], true, "{out}");
    assert_eq!(out["before_a_minute"]["hidden"], true, "{out}");
    assert_eq!(out["after_a_minute"]["hidden"], false, "{out}");
    let text = out["after_a_minute"]["text"].as_str().unwrap();
    assert!(text.contains("localrunner dashboard"), "{text}");
    assert!(!text.contains("token"), "no secret on the page: {text}");
    assert_eq!(
        out["back"]["hidden"], true,
        "the hint goes with the outage: {out}"
    );
    assert_eq!(
        out["new_outage"]["hidden"], true,
        "the minute counts from the new outage: {out}"
    );
}

#[test]
fn the_chosen_step_follows_the_run_and_a_missing_section_is_said() {
    let next = running(StepState::Passed, StepState::Running, JobState::Running);
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let scenario = format!(
        r#"
  sources[0].onopen(); await tick();
  $("log-follow").checked = true;
  logText = "=== step test ===\nt1\n";
  $("queue-body").children[0].fire("click"); await tick();
  out.cut = {{ title: $("log-title").textContent, log: $("log").textContent }};
  logText = LOG;
  nextData = {next}; sources[0].onopen(); await tick();
  out.next = {{ title: $("log-title").textContent, log: $("log").textContent }};
  nextData = {done}; sources[0].onopen(); await tick();
  out.done = {{ title: $("log-title").textContent }};
"#
    );
    let out = run(&scenario, "the_chosen_step_follows_the_run");
    assert_eq!(
        out["cut"]["title"], "Log (step build is not in the loaded part)",
        "{out}"
    );
    assert_eq!(out["cut"]["log"], "=== step test ===\nt1\n");
    assert_eq!(out["next"]["title"], "Log · step test");
    assert_eq!(out["next"]["log"], "=== step test ===\nt1\n");
    assert_eq!(
        out["done"]["title"], "Log",
        "a finished run shows the whole log"
    );
}

#[test]
fn a_changed_hash_restores_the_view_with_its_tab_and_filters() {
    let scenario = r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.nodes = { queue: $("tab-queue").hidden, nodes: $("tab-nodes").hidden, text: $("tab-nodes").text() };
  location.hash = "#tab=stats";
  handlers.hashchange();
  out.stats = { hidden: $("tab-stats").hidden, asked: urls.filter(function (u) { return u.indexOf("/api/load") === 0; }).length };
  location.hash = "#tab=queue&project=alpha";
  handlers.hashchange();
  out.queue = { project: $("f-project").value, rows: $("queue-body").children.map(function (r) { return r.attrs["data-job"]; }) };
"##;
    let out = run(scenario, "a_changed_hash_restores_the_view");
    assert_eq!(out["nodes"]["queue"], true, "{out}");
    assert_eq!(out["nodes"]["nodes"], false);
    let nodes = out["nodes"]["text"].as_str().unwrap();
    assert!(nodes.contains("queue 2 orders"), "{nodes}");
    assert_eq!(
        out["stats"],
        serde_json::json!({"hidden": false, "asked": 1}),
        "{out}"
    );
    assert_eq!(out["queue"]["project"], "alpha");
    assert_eq!(out["queue"]["rows"], serde_json::json!(["j-queued"]));
}

#[test]
fn a_step_that_never_ran_shows_a_full_skipped_bar_once_the_run_is_over() {
    let over = running(StepState::Failed, StepState::Queued, JobState::Cancelled);
    let scenario = format!(
        r#"
  sources[0].onopen(); await tick();
  $("queue-body").children[0].fire("click"); await tick();
  nextData = {over}; sources[0].onopen(); await tick();
  var row = $("card-steps").children[1], fill = row.children[1].children[0];
  out.label = row.children[0].textContent;
  out.cls = fill.className;
  out.width = fill.style.width;
"#
    );
    let out = run(&scenario, "a_step_that_never_ran_shows_a_full_skipped_bar");
    assert_eq!(out["label"], "test · skipped", "{out}");
    assert_eq!(out["cls"], "fill skipped");
    assert_eq!(out["width"], "100%");
}

#[test]
fn a_snapshot_without_logs_says_so_once_and_offers_nothing_to_copy() {
    let scenario = r#"
  await tick();
  $("queue-body").children[0].fire("click"); await tick();
  out.title = $("log-title").textContent;
  out.log = $("log").textContent;
  out.copy = $("log-copy").disabled;
  out.download = $("log-download").disabled;
"#;
    let config = "{ live: false, logs: {}, with_logs: false }";
    let out = run_with(config, scenario, "a_snapshot_without_logs_says_so_once");
    assert_eq!(out["title"], "Log", "{out}");
    assert_eq!(out["log"], "(logs are not included in this snapshot)");
    assert_eq!(out["copy"], true);
    assert_eq!(out["download"], true);
}

#[test]
fn a_refused_order_is_shown_as_rejected_not_as_cancelled() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Cancelled,
    ))
    .unwrap();
    v["jobs"][0]["detail"]["summary"]["reason"] = serde_json::json!("rejected_pool_memory");
    let scenario = r#"
      sources[0].onopen(); await tick();
      var tr = $("queue-body").children[0];
      out.states = tr.children.filter(function (c) { return c.className && c.className.indexOf("state-") === 0; }).map(function (c) { return c.className; });
    "#;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "rejected",
    );
    assert_eq!(out["states"][0], "state-rejected", "{out}");
}

#[test]
fn the_history_grid_has_a_finished_column_sorted_by_finish_time_until_a_header_is_clicked() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Passed,
    ))
    .unwrap();
    let mut done = |idx: usize, job: &str, queued: u64, finished: Option<u64>| {
        let mut j = v["jobs"][0].clone();
        j["list"] = serde_json::json!("history");
        j["detail"]["summary"]["job"] = serde_json::json!(job);
        j["detail"]["summary"]["queued_at"] = serde_json::json!(queued);
        j["detail"]["summary"]["finished_at"] = serde_json::json!(finished);
        j["detail"]["summary"]["state"] = serde_json::json!("passed");
        v["jobs"].as_array_mut().unwrap().insert(idx, j);
    };
    done(0, "queued-first", 1_000, Some(9_000));
    done(1, "queued-last", 5_000, Some(6_000));
    done(2, "unfinished", 7_000, None);
    done(3, "middle", 3_000, Some(8_000));
    let scenario = r##"
      sources[0].onopen(); await tick();
      var ids = function () { return $("history-body").children.map(function (r) { return r.attrs["data-job"]; }); };
      location.hash = "#tab=history";
      handlers.hashchange();
      out.default = ids();
      out.hash = location.hash;
      out.cols = $("history-body").children[0].children.map(function (c) { return c.attrs["data-col"]; });
      location.hash = "#tab=history&sort=-queued";
      handlers.hashchange();
      out.byQueued = ids();
      location.hash = "#tab=history&sort=-finished";
      handlers.hashchange();
      out.explicit = ids();
    "##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "finished",
    );
    assert_eq!(
        out["default"],
        serde_json::json!(["queued-first", "middle", "queued-last", "unfinished"]),
        "{out}"
    );
    assert_eq!(out["cols"][12], "finished", "{out}");
    assert_eq!(
        out["byQueued"][0], "unfinished",
        "a header click overrides the default: {out}"
    );
    assert_eq!(out["explicit"][0], "queued-first", "{out}");
}

#[test]
fn the_history_pager_shows_the_position_and_asks_the_server_for_the_page_wanted() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Passed,
    ))
    .unwrap();
    let mut done = v["jobs"][0].clone();
    done["list"] = serde_json::json!("history");
    v["jobs"].as_array_mut().unwrap().push(done);
    v["history_page"] = serde_json::json!({"offset": 0, "limit": 20, "total": 250});
    v["queue_count"] = serde_json::json!({"shown": 1, "total": 7});
    let scenario = r##"
      var urls = [], plainFetch = globalThis.fetch;
      globalThis.fetch = function (u) { urls.push(String(u)); return plainFetch(u); };
      sources[0].onopen(); await tick();
      urls.length = 0;
      out.note = $("queue-note").textContent;
      out.noteHidden = $("queue-note").hidden;
      location.hash = "#tab=history";
      handlers.hashchange();
      out.text = $("hp-text").textContent;
      out.prevDisabled = $("hp-prev").disabled;
      out.nextDisabled = $("hp-next").disabled;
      $("hp-next").fire("click"); await tick();
      out.next = urls.slice();
      $("hp-size").value = "50";
      $("hp-size").fire("change"); await tick();
      out.size = urls.slice(1);
    "##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "history_pager",
    );
    assert_eq!(
        out["note"], "shown 1 of 7 queued orders; the broker's list limit cut the rest",
        "{out}"
    );
    assert_eq!(out["noteHidden"], false, "{out}");
    assert_eq!(out["text"], "shown 1 of 250 runs, page 1 of 13", "{out}");
    assert_eq!(out["prevDisabled"], true, "{out}");
    assert_eq!(out["nextDisabled"], false, "{out}");
    assert_eq!(
        out["next"][0], "/api/snapshot?history_offset=20&history_limit=20",
        "{out}"
    );
    assert_eq!(
        out["size"][0], "/api/snapshot?history_offset=0&history_limit=50",
        "a new page size starts from the first page: {out}"
    );
}

const LATER: &str = r##"
  var later = [], plainTimeout = setTimeout;
  globalThis.setTimeout = function (f, ms) { if (ms === 300) { later.push(f); return 0; } return plainTimeout(f, ms); };
  var run_later = async function () { later.splice(0).forEach(function (f) { f(); }); await tick(); };
  var set = function (id, value) { $(id).value = value; $(id).fire("input"); };
  var jobs = function (id) { return $(id).children.map(function (r) { return r.attrs["data-job"]; }); };
"##;

#[test]
fn history_asks_twenty_rows_and_sends_its_filters() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Passed,
    ))
    .unwrap();
    let mut done = v["jobs"][0].clone();
    done["list"] = serde_json::json!("history");
    v["jobs"].as_array_mut().unwrap().push(done);
    v["history_page"] = serde_json::json!({"offset": 0, "limit": 20, "total": 250});
    let scenario = format!(
        "{LATER}{}",
        r##"
  sources[0].onopen(); await tick();
  out.queueResult = $("f-result").hidden;
  location.hash = "#tab=history";
  handlers.hashchange(); await run_later();
  out.historyResult = $("f-result").hidden;
  out.first = urls[urls.length - 1];
  $("hp-next").fire("click"); await tick();
  set("f-result", "failed");
  set("f-broker", "home");
  set("f-zone", "lan");
  await run_later();
  out.filtered = urls[urls.length - 1];
  out.rows = jobs("history-body").length;
  set("f-text", "a b&c");
  set("f-period", "3600");
  await run_later();
  out.encoded = urls[urls.length - 1];
  location.hash = "#tab=history&project=alpha";
  handlers.hashchange(); await run_later();
  out.hashed = urls[urls.length - 1];
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "history_filters",
    );
    assert_eq!(out["queueResult"], true, "{out}");
    assert_eq!(out["historyResult"], false, "{out}");
    assert_eq!(
        out["first"], "/api/snapshot?history_offset=0&history_limit=20",
        "{out}"
    );
    assert_eq!(
        out["filtered"],
        "/api/snapshot?history_offset=0&history_limit=20&h_zone=lan&h_broker=home&h_result=failed",
        "{out}"
    );
    assert_eq!(
        out["rows"], 1,
        "the server filtered the live history, the page does not filter it again: {out}"
    );
    assert_eq!(
        out["encoded"],
        "/api/snapshot?history_offset=0&history_limit=20&h_text=a%20b%26c&h_zone=lan&h_broker=home&h_period=3600&h_result=failed",
        "{out}"
    );
    assert_eq!(
        out["hashed"], "/api/snapshot?history_offset=0&history_limit=20&h_project=alpha",
        "{out}"
    );
}

#[test]
fn queue_filters_by_zone_and_broker_and_has_no_state_or_profile() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Running,
    ))
    .unwrap();
    v["jobs"][1]["broker"] = serde_json::json!("vps");
    v["jobs"][1]["detail"]["summary"]["zone"] = serde_json::json!("remote");
    let scenario = format!(
        "{LATER}{}",
        r##"
  var options = function () { return $("f-broker").children.map(function (o) { return o.attrs.value; }); };
  out.all = jobs("queue-body");
  out.brokers = options();
  set("f-broker", "vps");
  out.broker = jobs("queue-body");
  out.chosen = { options: options(), value: $("f-broker").value };
  set("f-broker", ""); set("f-zone", "remote");
  out.zone = jobs("queue-body");
  set("f-zone", ""); set("f-result", "passed");
  out.result = jobs("queue-body");
  location.hash = "#tab=queue&profile=zzz&state=zzz";
  handlers.hashchange(); await run_later();
  out.old = jobs("queue-body");
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "queue_filters",
    );
    let all = serde_json::json!(["j-run", "j-queued", "j-xss"]);
    assert_eq!(out["all"], all, "{out}");
    assert_eq!(out["brokers"], serde_json::json!(["", "home"]), "{out}");
    assert_eq!(out["broker"], serde_json::json!(["j-queued"]), "{out}");
    assert_eq!(
        out["chosen"],
        serde_json::json!({"options": ["", "home", "vps"], "value": "vps"}),
        "a chosen broker the hub does not list stays: {out}"
    );
    assert_eq!(out["zone"], serde_json::json!(["j-queued"]), "{out}");
    assert_eq!(out["result"], all, "the result filters history only: {out}");
    assert_eq!(out["old"], all, "{out}");
    let page = include_str!("../src/page.html");
    assert!(!page.contains("f-profile") && !page.contains("f-state"));
}

#[test]
fn a_saved_page_filters_its_history_by_zone_broker_and_result() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Running,
    ))
    .unwrap();
    for (id, broker, zone, state) in [
        ("ok", "home", "lan", "passed"),
        ("bad", "home", "lan", "failed"),
        ("far", "vps", "remote", "failed"),
    ] {
        let mut j = v["jobs"][0].clone();
        j["list"] = serde_json::json!("history");
        j["broker"] = serde_json::json!(broker);
        j["detail"]["summary"]["job"] = serde_json::json!(id);
        j["detail"]["summary"]["zone"] = serde_json::json!(zone);
        j["detail"]["summary"]["state"] = serde_json::json!(state);
        v["jobs"].as_array_mut().unwrap().push(j);
    }
    let scenario = format!(
        "{LATER}{}",
        r##"
  location.hash = "#tab=history&result=failed";
  handlers.hashchange();
  out.failed = jobs("history-body").sort();
  set("f-zone", "lan");
  out.lan = jobs("history-body");
  set("f-zone", ""); set("f-broker", "vps");
  out.vps = jobs("history-body");
"##
    );
    let out = run_snapshot(
        "{ live: false, logs: {} }",
        &v.to_string(),
        &scenario,
        "saved_history_filters",
    );
    assert_eq!(out["failed"], serde_json::json!(["bad", "far"]), "{out}");
    assert_eq!(out["lan"], serde_json::json!(["bad"]), "{out}");
    assert_eq!(out["vps"], serde_json::json!(["far"]), "{out}");
}

#[test]
fn an_answer_that_arrives_after_a_newer_one_is_dropped() {
    let older = running(StepState::Queued, StepState::Queued, JobState::Running);
    let mut newer: Value = serde_json::from_str(&older).unwrap();
    newer["queue_count"] = serde_json::json!({"shown": 3, "total": 9});
    let scenario = format!(
        r##"
  var answers = [];
  globalThis.fetch = function () {{
    return new Promise(function (done) {{ answers.push(function (d) {{ done({{ ok: true, json: function () {{ return Promise.resolve(d); }} }}); }}); }});
  }};
  sources[0].onopen(); sources[0].onopen();
  answers[1]({newer}); await tick();
  answers[0]({older}); await tick();
  out.note = $("queue-note").textContent;
"##
    );
    let out = run(&scenario, "a_late_snapshot_answer_is_dropped");
    assert_eq!(
        out["note"], "shown 3 of 9 queued orders; the broker's list limit cut the rest",
        "{out}"
    );
}

const HELD: &str = r##"
  var answers = [], asked = [];
  globalThis.fetch = function (u) {
    asked.push(String(u));
    return new Promise(function (done) { answers.push(function (d) { done({ ok: true, json: function () { return Promise.resolve(d); } }); }); });
  };
  var note = function () { return $("queue-note").textContent; };
"##;

fn counted(total: u64) -> String {
    let base = running(StepState::Queued, StepState::Queued, JobState::Running);
    let mut v: Value = serde_json::from_str(&base).unwrap();
    v["queue_count"] = serde_json::json!({"shown": 3, "total": total});
    v.to_string()
}

fn cut(total: u64) -> String {
    format!("shown 3 of {total} queued orders; the broker's list limit cut the rest")
}

#[test]
fn a_slow_answer_is_shown_although_a_newer_request_is_already_on_its_way() {
    let scenario = format!(
        r##"{LATER}{HELD}
  sources[0].onopen();
  sources[0].listeners.update(); await run_later();
  out.requests = asked.length;
  answers[0]({first}); await tick();
  out.first = note();
  answers[1]({second}); await tick();
  out.second = note();
"##,
        first = counted(8),
        second = counted(9),
    );
    let out = run(&scenario, "a_slow_snapshot_answer_is_shown");
    assert_eq!(out["requests"], 2, "{out}");
    assert_eq!(out["first"], cut(8), "{out}");
    assert_eq!(out["second"], cut(9), "{out}");
}

#[test]
fn an_answer_for_filters_or_a_page_that_changed_is_dropped_before_the_next_request() {
    let scenario = format!(
        r##"{LATER}{HELD}
  sources[0].onopen();
  set("f-project", "a");
  out.requests = asked.length;
  answers[0]({stale}); await tick();
  out.typed = note();
  await run_later();
  answers[1]({fresh}); await tick();
  out.fresh = note();
  sources[0].onopen();
  $("hp-next").fire("click");
  answers[2]({stale}); await tick();
  out.paged = note();
"##,
        stale = counted(8),
        fresh = counted(9),
    );
    let out = run(&scenario, "a_snapshot_answer_for_old_parameters_is_dropped");
    assert_eq!(
        out["requests"], 1,
        "the new request waits for the timer: {out}"
    );
    assert_eq!(out["typed"], "", "{out}");
    assert_eq!(out["fresh"], cut(9), "{out}");
    assert_eq!(out["paged"], cut(9), "{out}");
}

#[test]
fn without_a_total_the_history_cannot_page_and_a_complete_queue_has_no_note() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Passed,
    ))
    .unwrap();
    v["queue_count"] = serde_json::json!({"shown": 3, "total": 3});
    let scenario = r##"
      sources[0].onopen(); await tick();
      out.noteHidden = $("queue-note").hidden;
      location.hash = "#tab=history";
      handlers.hashchange();
      out.prevDisabled = $("hp-prev").disabled;
      out.nextDisabled = $("hp-next").disabled;
    "##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "history_without_total",
    );
    assert_eq!(out["noteHidden"], true, "{out}");
    assert_eq!(out["prevDisabled"], true, "{out}");
    assert_eq!(out["nextDisabled"], true, "{out}");
}

const COUNTED: &str = r##"
  var set = function (id, value) { $(id).value = value; $(id).fire("input"); };
  var count = function () { return $("queue-count").textContent; };
  if (sources[0]) { sources[0].onopen(); await tick(); }
  out.all = count();
  set("f-project", "alpha");
  out.filtered = count();
  set("f-project", "nothing-matches");
  out.none = count();
  set("f-project", "");
  set("f-text", "j-run");
  out.searched = count();
  set("f-text", "");
  out.again = count();
  out.note = $("queue-note").hidden ? "" : $("queue-note").textContent;
"##;

#[test]
fn the_queue_tab_counts_its_jobs_and_follows_every_filter() {
    let first = running(StepState::Queued, StepState::Queued, JobState::Running);
    for (config, test) in [
        ("{ live: true, logs: {} }", "queue_count_live"),
        ("{ live: false, logs: {} }", "queue_count_saved"),
    ] {
        let out = run_snapshot(config, &first, COUNTED, test);
        assert_eq!(out["all"], "3 jobs", "{out}");
        assert_eq!(out["filtered"], "1 of 3 jobs", "{out}");
        assert_eq!(out["none"], "0 of 3 jobs", "{out}");
        assert_eq!(out["searched"], "1 of 3 jobs", "{out}");
        assert_eq!(out["again"], "3 jobs", "{out}");
        assert_eq!(out["note"], "", "{out}");
    }
}

#[test]
fn the_count_of_a_cut_queue_does_not_pass_the_listed_jobs_off_as_all() {
    let mut v: Value = serde_json::from_str(&counted(7)).unwrap();
    v["queue_count"] = serde_json::json!({"shown": 2, "total": 7});
    let out = run_snapshot(
        "{ live: false, logs: {} }",
        &v.to_string(),
        COUNTED,
        "queue_count_cut",
    );
    assert_eq!(out["all"], "3 of 8 jobs listed", "{out}");
    assert_eq!(
        out["filtered"], "1 of 3 listed jobs, 8 jobs in all",
        "{out}"
    );
    assert_eq!(out["none"], "0 of 3 listed jobs, 8 jobs in all", "{out}");
    assert_eq!(
        out["note"], "shown 2 of 7 queued orders; the broker's list limit cut the rest",
        "{out}"
    );
}

const FOLLOW_SETUP: &str = r#"
  var logFetches = 0;
  var plainFetch = globalThis.fetch;
  globalThis.fetch = function (url) { if (String(url).indexOf("/api/log/") === 0) logFetches += 1; return plainFetch(url); };
  var pre = $("log");
  pre.scrollHeight = 1000; pre.clientHeight = 100;
  var follow = $("log-follow");
  follow.checked = true;
  var tickLog = function () { intervals.filter(function (i) { return i.ms === 2000; }).forEach(function (i) { i.f(); }); };
  sources[0].onopen(); await tick();
  logText = LOG;
  $("queue-body").children[0].fire("click"); await tick();
  var state = function () { return { checked: follow.checked, disabled: !!follow.disabled, top: pre.scrollTop, loads: logFetches }; };
"#;

#[test]
fn a_finished_job_opens_with_follow_off_and_a_scroll_up_survives_the_timer_and_a_refresh() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let scenario = format!(
        "{FOLLOW_SETUP}{}",
        r#"
  out.opened = state();
  pre.scrollTop = 120; pre.fire("scroll");
  tickLog(); await tick();
  sources[0].onopen(); await tick();
  out.after = state();
"#
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &done,
        &scenario,
        "finished_follow",
    );
    assert_eq!(out["opened"]["checked"], false, "{out}");
    assert_eq!(out["opened"]["disabled"], true, "{out}");
    assert_eq!(
        out["after"]["top"], 120,
        "the scroll position is kept: {out}"
    );
    assert_eq!(out["after"]["loads"], out["opened"]["loads"], "{out}");
    assert_eq!(out["after"]["checked"], false, "{out}");
}

#[test]
fn a_running_job_follows_the_end_until_scrolled_up_and_ticking_follow_returns_to_it() {
    let scenario = format!(
        "{FOLLOW_SETUP}{}",
        r#"
  out.opened = state();
  logText = LOG + "more\n";
  tickLog(); await tick();
  out.followed = state();
  pre.scrollTop = 100; pre.fire("scroll");
  out.scrolledUp = state();
  tickLog(); await tick();
  out.idle = state();
  follow.checked = true; follow.fire("change");
  out.back = state();
"#
    );
    let out = run_with("{ live: true, logs: {} }", &scenario, "running_follow");
    assert_eq!(out["opened"]["checked"], true, "{out}");
    assert_eq!(out["opened"]["disabled"], false, "{out}");
    assert_eq!(out["followed"]["top"], 1000, "{out}");
    assert_eq!(out["scrolledUp"]["checked"], false, "{out}");
    assert_eq!(out["scrolledUp"]["top"], 100, "{out}");
    assert_eq!(out["idle"]["top"], 100, "{out}");
    assert_eq!(out["back"]["checked"], true, "{out}");
    assert_eq!(out["back"]["top"], 1000, "{out}");
}

#[test]
fn a_followed_job_that_finishes_gets_one_last_load_and_follow_switches_off() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let scenario = FOLLOW_SETUP.to_string()
        + &format!(
            r#"
  pre.scrollTop = 1000;
  var before = state();
  logText = LOG + "last\n";
  nextData = {done}; sources[0].onopen(); await tick(); await tick();
  out.atEnd = state();
  out.atEndLog = pre.textContent;
  tickLog(); await tick();
  sources[0].onopen(); await tick();
  out.atEndLater = state();
  out.before = before;
"#
        );
    let out = run_with("{ live: true, logs: {} }", &scenario, "finishing_follow");
    assert_eq!(out["atEnd"]["checked"], false, "{out}");
    assert_eq!(out["atEnd"]["disabled"], true, "{out}");
    assert_eq!(out["atEnd"]["top"], 1000, "{out}");
    assert!(
        out["atEndLog"].as_str().unwrap().ends_with(
            "last
"
        ),
        "{out}"
    );
    assert_eq!(out["atEndLater"]["loads"], out["atEnd"]["loads"], "{out}");
}

#[test]
fn a_job_that_finishes_while_scrolled_up_keeps_the_scroll_position() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let scenario = FOLLOW_SETUP.to_string()
        + &format!(
            r#"
  pre.scrollTop = 100; pre.fire("scroll");
  logText = LOG + "last\n";
  nextData = {done}; sources[0].onopen(); await tick(); await tick();
  out.state = state();
"#
        );
    let out = run_with(
        "{ live: true, logs: {} }",
        &scenario,
        "finishing_scrolled_up",
    );
    assert_eq!(out["state"]["checked"], false, "{out}");
    assert_eq!(out["state"]["disabled"], true, "{out}");
    assert_eq!(out["state"]["top"], 100, "{out}");
}

#[test]
fn the_own_runs_pin_does_not_override_the_history_order_and_a_zero_finish_is_kept() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Queued,
        StepState::Queued,
        JobState::Passed,
    ))
    .unwrap();
    let mut add = |job: &str, label: &str, finished: Option<u64>| {
        let mut j = v["jobs"][0].clone();
        j["list"] = serde_json::json!("history");
        j["detail"]["summary"]["job"] = serde_json::json!(job);
        j["detail"]["summary"]["label"] = serde_json::json!(label);
        j["detail"]["summary"]["finished_at"] = serde_json::json!(finished);
        j["detail"]["summary"]["state"] = serde_json::json!("passed");
        v["jobs"].as_array_mut().unwrap().push(j);
    };
    add("own-old", "me", Some(1_000));
    add("other-new", "they", Some(9_000));
    add("epoch", "they", Some(0));
    add("open", "they", None);
    let scenario = r##"
      sources[0].onopen(); await tick();
      var ids = function () { return $("history-body").children.map(function (r) { return r.attrs["data-job"]; }); };
      location.hash = "#tab=history";
      handlers.hashchange();
      out.default = ids();
      out.epoch = $("history-body").children[2].children.filter(function (c) { return c.attrs["data-col"] === "finished"; })[0].textContent;
      location.hash = "#tab=history&sort=finished";
      handlers.hashchange();
      out.clicked = ids();
    "##;
    let out = run_snapshot(
        "(location.search = \"?as=me\", { live: true, logs: {} })",
        &v.to_string(),
        scenario,
        "pin_history",
    );
    assert_eq!(
        out["default"],
        serde_json::json!(["other-new", "own-old", "epoch", "open"]),
        "{out}"
    );
    assert_ne!(out["epoch"], "", "{out}");
    assert_eq!(
        out["clicked"],
        serde_json::json!(["epoch", "own-old", "other-new", "open"]),
        "{out}"
    );
}

const DEFERRED: &str = r#"
  var pending = [];
  var plainFetch = globalThis.fetch;
  globalThis.fetch = function (url) {
    if (String(url).indexOf("/api/log/") !== 0) return plainFetch(url);
    return new Promise(function (resolve) {
      pending.push({ url: String(url), answer: function (text) { resolve({ ok: true, text: function () { return Promise.resolve(text); } }); } });
    });
  };
  var flush = async function () { for (var i = 0; i < 30; i += 1) await Promise.resolve(); };
  var pre = $("log");
  pre.scrollHeight = 1000; pre.clientHeight = 100;
  var follow = $("log-follow");
  follow.checked = true;
  var tickLog = function () { intervals.filter(function (i) { return i.ms === 2000; }).forEach(function (i) { i.f(); }); };
  sources[0].onopen(); await flush();
  $("queue-body").children[0].fire("click"); await flush();
  pending[0].answer(LOG); await flush();
  var settle = pending.length;
"#;

fn deferred(next: &str, body: &str) -> Value {
    let scenario = format!("{DEFERRED}{body}");
    let first = running(StepState::Running, StepState::Queued, JobState::Running);
    let program_next = format!("var done = {next};\n{scenario}");
    run_snapshot(
        "{ live: true, logs: {} }",
        &first,
        &program_next,
        "deferred_log",
    )
}

#[test]
fn a_slow_request_from_before_the_finish_never_overwrites_the_final_log() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let out = deferred(
        &done,
        r#"
  nextData = done; sources[0].onopen(); await flush();
  out.started = pending.length - settle;
  pending[pending.length - 1].answer(LOG + "final\n"); await flush();
  pending[settle].answer(LOG + "stale\n"); await flush();
  out.text = pre.textContent;
  out.checked = follow.checked;
"#,
    );
    let text = out["text"].as_str().unwrap();
    assert!(text.ends_with("final\n"), "{out}");
    assert!(!text.contains("stale"), "{out}");
    assert_eq!(out["checked"], false, "{out}");
}

#[test]
fn a_scroll_up_while_the_final_load_is_pending_survives_its_response() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let out = deferred(
        &done,
        r#"
  pre.scrollTop = 1000;
  nextData = done; sources[0].onopen(); await flush();
  out.disabled = !!follow.disabled;
  out.checkedAtFinish = follow.checked;
  pre.scrollTop = 100; pre.fire("scroll");
  pending[pending.length - 1].answer(LOG + "final\n"); await flush();
  out.top = pre.scrollTop;
  out.text = pre.textContent;
"#,
    );
    assert_eq!(out["disabled"], true, "{out}");
    assert_eq!(out["checkedAtFinish"], false, "{out}");
    assert_eq!(out["top"], 100, "{out}");
    assert!(out["text"].as_str().unwrap().ends_with("final\n"), "{out}");
}

#[test]
fn a_followed_job_that_finishes_shows_the_end_of_its_final_log() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let out = deferred(
        &done,
        r#"
  pre.scrollTop = 1000;
  nextData = done; sources[0].onopen(); await flush();
  pending[pending.length - 1].answer(LOG + "final\n"); await flush();
  out.top = pre.scrollTop;
  out.checked = follow.checked;
"#,
    );
    assert_eq!(out["top"], 1000, "{out}");
    assert_eq!(out["checked"], false, "{out}");
}

#[test]
fn a_response_for_a_job_closed_or_replaced_meanwhile_is_ignored() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let out = deferred(
        &done,
        r#"
  sources[0].onopen(); await flush();
  var slow = pending[pending.length - 1];
  var other = $("queue-body").children.filter(function (r) { return r.attrs["data-job"] === "j-queued"; })[0];
  other.fire("click"); await flush();
  pending[pending.length - 1].answer("other job\n"); await flush();
  slow.answer("old job\n"); await flush();
  out.text = pre.textContent;
"#,
    );
    assert_eq!(out["text"], "other job\n", "{out}");
}

#[test]
fn no_load_is_started_by_the_timer_or_a_refresh_once_the_job_is_known_finished() {
    let done = running(StepState::Passed, StepState::Passed, JobState::Passed);
    let out = deferred(
        &done,
        r#"
  nextData = done; sources[0].onopen(); await flush();
  var atFinish = pending.length;
  tickLog(); tickLog(); await flush();
  sources[0].onopen(); await flush();
  out.extra = pending.length - atFinish;
"#,
    );
    assert_eq!(out["extra"], 0, "{out}");
}

fn nodes_snapshot() -> String {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Running,
        StepState::Queued,
        JobState::Running,
    ))
    .unwrap();
    v["brokers"][0]["zone"] = "local".into();
    v["runners"][0]["runners"][0]["liveness"] = "online".into();
    v["runners"][0]["runners"][0]["busy"] = false.into();
    v["runners"][0]["runners"].as_array_mut().unwrap().push(serde_json::json!({
        "name": "docker-1", "online": true, "liveness": "online", "busy": true, "last_seen": null,
        "caps": {"platforms": ["linux"], "mem_mb": 8192, "cpu": 4, "environment": "container", "tags": ["gradle", "docker"]},
        "free_mem_mb": 4096, "free_cpu": 2, "held_tags": [], "services": [], "unmet": []
    }));
    v.to_string()
}

#[test]
fn the_nodes_tab_draws_the_machine_with_its_runners_and_the_totals() {
    let scenario = r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.nodes = { queue: $("tab-queue").hidden, nodes: $("tab-nodes").hidden, text: $("tab-nodes").text() };
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        scenario,
        "the_nodes_tab_draws",
    );
    assert_eq!(out["nodes"]["queue"], true, "{out}");
    assert_eq!(out["nodes"]["nodes"], false, "{out}");
    let text = out["nodes"]["text"].as_str().unwrap();
    for want in [
        "home",
        "hub",
        "broker",
        "box-1",
        "docker-1",
        "on the machine",
        "in a container",
        "Runners online",
        "Machines online",
        "Cores free",
        "Memory free",
        "Disk free",
        "Runners working",
        "Orders waiting",
        "working",
        "idle",
        "docker, gradle",
        "no tags",
        "queue 2 orders",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
}

fn unmanaged_runner(name: &str, state: &str, seen: bool) -> Value {
    serde_json::json!({
        "name": name, "online": true, "liveness": "online", "busy": state == "held",
        "last_seen": null, "kind": "unmanaged", "can_start_now": false,
        "caps": {"platforms": [], "mem_mb": 16384, "cpu": 8, "tags": []},
        "free_mem_mb": 0, "free_cpu": 0, "held_tags": [], "services": [], "unmet": [],
        "unmanaged": {
            "kind": "actions", "dir": "/opt/runner", "ttl_s": 7200, "state": state,
            "held_since": null, "hooks_seen_at": if seen { Value::from(1_700_000_000_000u64) } else { Value::Null },
            "last_hook": null
        }
    })
}

#[test]
fn unmanaged_runners_collapse_into_one_line_that_expands() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    let runners = v["runners"][0]["runners"].as_array_mut().unwrap();
    runners.push(unmanaged_runner("gh-held", "held", true));
    runners.push(unmanaged_runner("gh-idle", "idle", true));
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var rows = function (name) {{ return find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === name; }}).length; }};
  var more = function () {{ return find($("tab-nodes"), function (n) {{ return n.className === "rn-more"; }})[0]; }};
  var look = function () {{ return {{ text: $("tab-nodes").text(), held: rows("gh-held"), idle: rows("gh-idle"), expanded: more().attrs["aria-expanded"], card: $("node-card").hidden }}; }};
  out.closed = look();
  more().fire("click");
  out.opened = look();
  more().fire("click");
  out.again = look();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "unmanaged_runners_collapse",
    );
    let text = out["closed"]["text"].as_str().unwrap();
    assert!(text.contains("unmanaged: 2 · 1 busy"), "{text}");
    for (step, rows, expanded) in [
        ("closed", 0, "false"),
        ("opened", 1, "true"),
        ("again", 0, "false"),
    ] {
        assert_eq!(out[step]["held"], rows, "{step}: {out}");
        assert_eq!(out[step]["idle"], rows, "{step}: {out}");
        assert_eq!(out[step]["expanded"], expanded, "{step}: {out}");
        assert_eq!(out[step]["card"], true, "{step}: {out}");
    }
}

#[test]
fn the_nodes_tab_lists_an_unmanaged_runner_with_a_state_and_the_pool_share() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    let runners = v["runners"][0]["runners"].as_array_mut().unwrap();
    runners.push(unmanaged_runner("gh-held", "held", true));
    runners.push(unmanaged_runner("gh-idle", "idle", true));
    runners.push(unmanaged_runner("gh-new", "idle", false));
    for (name, state, freeze) in [
        ("gh-frozen", "idle", "frozen"),
        ("gh-left", "idle", "left_frozen"),
        ("gh-ready", "idle", "ready"),
        ("gh-holder", "held", "frozen"),
    ] {
        let mut runner = unmanaged_runner(name, state, true);
        runner["unmanaged"]["freeze"] = Value::from(freeze);
        runners.push(runner);
    }
    let scenario = r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  (function walk(n) { if (n.className === "rn-more") n.fire("click"); (n.children || []).forEach(walk); })($("tab-nodes"));
  out.text = $("tab-nodes").text();
  var rows = [];
  (function walk(n) { if (n.attrs && n.attrs["data-runner"]) rows.push(n); (n.children || []).forEach(walk); })($("tab-nodes"));
  out.rows = {};
  rows.forEach(function (r) { out.rows[r.attrs["data-runner"]] = r.text(); });
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "the_nodes_tab_lists_an_unmanaged",
    );
    let held = out["rows"]["gh-held"].as_str().unwrap();
    assert!(held.contains("unmanaged"), "{held}");
    assert!(held.contains("holds the pool"), "{held}");
    assert!(held.contains("pool fully held"), "{held}");
    let idle = out["rows"]["gh-idle"].as_str().unwrap();
    assert!(
        idle.contains("unmanaged") && idle.contains("idle"),
        "{idle}"
    );
    assert!(
        !idle.contains("pool fully held") && !idle.contains("cores"),
        "{idle}"
    );
    for (name, word) in [
        ("gh-frozen", "unmanagedfrozen"),
        ("gh-left", "unmanagedfrozen"),
        ("gh-ready", "unmanagedidle"),
        ("gh-holder", "unmanagedholds the pool"),
    ] {
        let row = out["rows"][name]
            .as_str()
            .unwrap()
            .replace("unmanaged ", "unmanaged");
        assert!(row.contains(word), "{name}: {row}");
    }
    let new = out["rows"]["gh-new"].as_str().unwrap();
    assert!(new.contains("unknown"), "{new}");
    assert!(!new.contains("no tags"), "{new}");
}

#[test]
fn the_card_of_an_unmanaged_runner_has_no_empty_description_or_capability_rows() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["runners"][0]["runners"]
        .as_array_mut()
        .unwrap()
        .push(unmanaged_runner("gh-held", "held", true));
    v["runner_cards"] = serde_json::json!([
        {"broker": "home", "runner": "gh-held", "rows": [
            {"label": "name", "value": "gh-held", "tone": "plain"},
            {"label": "state", "value": "holds the pool", "tone": "plain"},
            {"label": "kind", "value": "unmanaged (actions)", "tone": "plain"},
            {"label": "dir", "value": "/opt/runner", "tone": "plain"},
            {"label": "slot", "value": "held", "tone": "plain"}
        ]},
        {"broker": "home", "runner": "box-1", "rows": [
            {"label": "name", "value": "box-1", "tone": "plain"},
            {"label": "kind", "value": "local", "tone": "plain"}
        ]}
    ]);
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  find($("tab-nodes"), function (n) {{ return n.className === "rn-more"; }})[0].fire("click");
  var open = function (name) {{
    find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === name; }})[0].fire("click");
    return $("node-card-fields").text();
  }};
  out.unmanaged = open("gh-held");
  out.plain = open("box-1");
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_card_of_an_unmanaged",
    );
    let card = out["unmanaged"].as_str().unwrap();
    assert!(
        card.contains("holds the pool") && card.contains("/opt/runner"),
        "{card}"
    );
    assert!(!card.contains("Description"), "{card}");
    assert!(!card.contains("Provided capabilities"), "{card}");
    assert!(
        out["plain"].as_str().unwrap().contains("Description"),
        "{out}"
    );
}

#[test]
fn a_click_on_a_machine_opens_its_card_and_escape_closes_it() {
    let scenario = r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var cards = [];
  (function walk(n) { if (n.attrs && n.attrs["data-node"]) cards.push(n); (n.children || []).forEach(walk); })($("tab-nodes"));
  out.count = cards.length;
  cards[0].fire("click");
  out.open = { hidden: $("node-card").hidden, title: $("node-card-title").textContent, fields: $("node-card-fields").text() };
  handlers["doc:keydown"]({ key: "Escape", target: { tagName: "BODY" } });
  out.closed = $("node-card").hidden;
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        scenario,
        "a_click_on_a_machine",
    );
    assert_eq!(out["count"], 1, "{out}");
    assert_eq!(out["open"]["hidden"], false, "{out}");
    assert_eq!(out["open"]["title"], "home", "{out}");
    let fields = out["open"]["fields"].as_str().unwrap();
    for want in ["Zone", "local", "docker-1", "container", "Orders in outbox"] {
        assert!(fields.contains(want), "{want} in {fields}");
    }
    assert_eq!(out["closed"], true, "{out}");
}

#[test]
fn g_then_n_opens_the_nodes_tab() {
    let scenario = r##"
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  press("g"); press("n");
  out.hidden = $("tab-nodes").hidden;
  out.hash = location.hash;
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        scenario,
        "g_then_n",
    );
    assert_eq!(out["hidden"], false, "{out}");
    assert!(out["hash"].as_str().unwrap().contains("tab=nodes"), "{out}");
}

const WALK: &str = r#"
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
"#;

#[test]
fn the_nodes_tab_follows_a_live_event_that_changes_a_runner() {
    let mut after: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    after["runners"][0]["runners"][1]["busy"] = false.into();
    let scenario = format!(
        r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.before = $("tab-nodes").text();
  nextData = {after}; sources[0].onopen(); await tick();
  out.after = $("tab-nodes").text();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "the_nodes_tab_follows",
    );
    assert!(
        out["before"].as_str().unwrap().contains("Runners working1"),
        "{out}"
    );
    assert!(
        out["after"].as_str().unwrap().contains("Runners working0"),
        "{out}"
    );
}

#[test]
fn a_live_update_keeps_the_zoomed_view() {
    let mut after: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    after["runners"][0]["runners"][1]["busy"] = false.into();
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var one = function (pred) {{ return find($("tab-nodes"), pred)[0]; }};
  var shown = function () {{ return one(function (n) {{ return n.className === "graph"; }}).style.transform; }};
  var press = function (id) {{ one(function (n) {{ return n.attrs && n.attrs.id === id; }}).fire("click"); }};
  press("g-full");
  out.fit = shown();
  press("g-in");
  out.zoomed = shown();
  nextData = {after}; sources[0].onopen(); await tick();
  out.live = shown();
  out.text = $("tab-nodes").text();
  press("g-out");
  out.back = shown();
  press("g-in");
  press("g-fit");
  out.again = shown();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "a_live_update_keeps_the_zoomed_view",
    );
    let fit = out["fit"].as_str().unwrap();
    assert!(
        fit.starts_with("translate(") && fit.contains("scale("),
        "{out}"
    );
    assert_ne!(out["zoomed"], out["fit"], "{out}");
    assert_eq!(out["live"], out["zoomed"], "{out}");
    assert!(
        out["text"].as_str().unwrap().contains("Runners working0"),
        "{out}"
    );
    assert_ne!(out["back"], out["live"], "{out}");
    assert_eq!(out["again"], out["fit"], "{out}");
}

#[test]
fn a_drag_pans_the_graph_and_swallows_the_click_after_it() {
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var one = function (name) {{ return find($("tab-nodes"), function (n) {{ return n.className === name; }})[0]; }};
  var view = one("graph-view"), shown = function () {{ return one("graph").style.transform; }};
  var send = function (type, e) {{
    var seen = {{ stopped: false }};
    e.preventDefault = function () {{}};
    e.stopPropagation = function () {{ seen.stopped = true; }};
    (view.listeners[type] || []).forEach(function (f) {{ f(e); }});
    return seen.stopped;
  }};
  var at = function (x, y) {{ return {{ pointerId: 1, isPrimary: true, button: 0, buttons: 1, clientX: x, clientY: y }}; }};
  find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "g-full"; }})[0].fire("click");
  out.start = shown();
  send("pointerdown", at(100, 100)); send("pointermove", at(102, 101));
  out.nudged = shown();
  send("pointerup", at(102, 101));
  out.clickAfterNudge = send("click", {{}});
  send("pointerdown", at(100, 100)); send("pointermove", at(150, 130));
  out.dragged = shown();
  send("pointerup", at(150, 130));
  out.clickAfterDrag = send("click", {{}});
  out.nextClick = send("click", {{}});
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "a_drag_pans_the_graph",
    );
    assert_eq!(out["nudged"], out["start"], "{out}");
    assert_ne!(out["dragged"], out["start"], "{out}");
    assert_eq!(out["clickAfterNudge"], false, "{out}");
    assert_eq!(out["clickAfterDrag"], true, "{out}");
    assert_eq!(out["nextClick"], false, "{out}");
}

#[test]
fn the_graph_takes_the_height_left_below_it_in_the_window() {
    let scenario = format!(
        r##"{WALK}
  var top = 260;
  El.prototype.getBoundingClientRect = function () {{ return {{ left: 0, top: top }}; }};
  window.innerHeight = 800;
  Object.defineProperty(El.prototype, "clientHeight", {{ get: function () {{ return parseInt(this.style.height, 10) || 0; }} }});
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var one = function (name) {{ return find($("tab-nodes"), function (n) {{ return n.className === name; }})[0]; }};
  var look = function () {{ return [one("graph-view").style.height, one("graph").style.transform]; }};
  out.first = look();
  top = 300; window.innerHeight = 600; handlers.resize();
  out.resized = look();
  window.innerHeight = 900; handlers.resize();
  out.taller = look();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "the_graph_takes_the_height_left",
    );
    assert_eq!(out["first"][0], "528px", "{out}");
    assert_eq!(out["resized"][0], "288px", "{out}");
    assert_ne!(out["resized"][1], out["first"][1], "{out}");
    assert_eq!(out["taller"][0], "588px", "{out}");
}

#[test]
fn the_graph_is_fixed_until_it_is_expanded_to_the_full_screen() {
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var one = function (pred) {{ return find($("tab-nodes"), pred)[0]; }};
  var view = one(function (n) {{ return n.className === "graph-view"; }});
  var shown = function () {{ return one(function (n) {{ return n.className === "graph"; }}).style.transform; }};
  var button = function (id) {{ return one(function (n) {{ return n.attrs && n.attrs.id === id; }}); }};
  var state = function () {{
    var full = button("g-full");
    return {{ view: view.className, label: full.textContent, title: full.attrs.title,
      hidden: ["g-in", "g-out", "g-fit"].map(function (id) {{ return button(id).hidden; }}) }};
  }};
  var prevented = false;
  var send = function (type, e) {{
    e.preventDefault = function () {{ prevented = true; }};
    e.stopPropagation = function () {{}};
    (view.listeners[type] || []).forEach(function (f) {{ f(e); }});
  }};
  var at = function (x, y) {{ return {{ pointerId: 1, isPrimary: true, button: 0, buttons: 1, clientX: x, clientY: y }}; }};
  var move = function () {{
    send("wheel", {{ deltaY: -1, clientX: 10, clientY: 10 }});
    send("pointerdown", at(100, 100)); send("pointermove", at(150, 130)); send("pointerup", at(150, 130));
  }};
  out.small = state(); out.fit = shown();
  move(); out.moved = shown(); out.wheelTaken = prevented;
  button("g-full").fire("click");
  out.big = state();
  move(); out.bigMoved = shown(); out.bigWheelTaken = prevented;
  button("g-full").fire("click");
  out.closed = state(); out.after = shown();
  button("g-full").fire("click");
  handlers["doc:keydown"]({{ key: "Escape", target: {{ tagName: "BODY" }} }});
  out.escaped = state();
  button("g-full").fire("click");
  $("help-dialog").open = true;
  handlers["doc:keydown"]({{ key: "Escape", target: {{ tagName: "BODY" }} }});
  out.underDialog = state();
  $("help-dialog").open = false;
  location.hash = "#tab=queue";
  handlers.hashchange();
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.returned = state();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "the_graph_is_fixed_until_it_is_expanded",
    );
    assert_eq!(out["small"]["view"], "graph-view", "{out}");
    assert_eq!(out["small"]["label"], "Expand", "{out}");
    assert_eq!(out["small"]["title"], "Expand to full screen", "{out}");
    assert_eq!(
        out["small"]["hidden"],
        serde_json::json!([true, true, true]),
        "{out}"
    );
    assert_eq!(out["moved"], out["fit"], "{out}");
    assert_eq!(out["wheelTaken"], false, "{out}");
    assert_eq!(out["big"]["view"], "graph-view full", "{out}");
    assert_eq!(out["big"]["label"], "Collapse", "{out}");
    assert_eq!(out["big"]["title"], "Exit full screen", "{out}");
    assert_eq!(
        out["big"]["hidden"],
        serde_json::json!([false, false, false]),
        "{out}"
    );
    assert_ne!(out["bigMoved"], out["fit"], "{out}");
    assert_eq!(out["bigWheelTaken"], true, "{out}");
    assert_eq!(out["closed"]["view"], "graph-view", "{out}");
    assert_eq!(out["after"], out["fit"], "{out}");
    assert_eq!(out["escaped"]["view"], "graph-view", "{out}");
    assert_eq!(out["underDialog"]["view"], "graph-view full", "{out}");
    assert_eq!(out["returned"]["view"], "graph-view", "{out}");
}

#[test]
fn a_graph_far_down_the_page_takes_the_height_of_the_window() {
    let scenario = format!(
        r##"{WALK}
  El.prototype.getBoundingClientRect = function () {{ return {{ left: 0, top: 700 }}; }};
  window.innerHeight = 800;
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.height = find($("tab-nodes"), function (n) {{ return n.className === "graph-view"; }})[0].style.height;
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "a_graph_far_down_the_page",
    );
    assert_eq!(out["height"], "776px", "{out}");
}

#[test]
fn a_search_that_matches_an_unmanaged_runner_opens_its_group() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    let runners = v["runners"][0]["runners"].as_array_mut().unwrap();
    runners.push(unmanaged_runner("gh-held", "held", true));
    runners.push(unmanaged_runner("gh-idle", "idle", true));
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var rows = function () {{ return find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === "gh-idle"; }}).length; }};
  var more = function () {{ return find($("tab-nodes"), function (n) {{ return n.className === "rn-more"; }})[0]; }};
  var search = function (text) {{
    var box = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "node-search"; }})[0];
    box.value = text; box.fire("input");
  }};
  search("gh-idle"); out.found = rows();
  more().fire("click"); out.closedByHand = rows();
  search("gh-idl"); out.again = rows();
  search("home"); out.machine = rows();
  search(""); out.cleared = rows();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_search_that_matches_an_unmanaged",
    );
    assert_eq!(out["found"], 1, "{out}");
    assert_eq!(out["closedByHand"], 0, "{out}");
    assert_eq!(out["again"], 1, "{out}");
    assert_eq!(out["machine"], 0, "{out}");
    assert_eq!(out["cleared"], 0, "{out}");
}

#[test]
fn the_toggle_of_the_unmanaged_group_keeps_the_focus() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["runners"][0]["runners"]
        .as_array_mut()
        .unwrap()
        .push(unmanaged_runner("gh-idle", "idle", true));
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var more = function () {{ return find($("tab-nodes"), function (n) {{ return n.className === "rn-more"; }})[0]; }};
  var press = function () {{ var b = more(); b.focus(); b.fire("click"); return [b !== more(), document.activeElement === more()]; }};
  out.opened = press();
  out.closed = press();
  nextData = JSON.parse(JSON.stringify(nextData)); sources[0].onopen(); await tick();
  out.live = document.activeElement === more();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_toggle_of_the_unmanaged_group",
    );
    assert_eq!(out["opened"], serde_json::json!([true, true]), "{out}");
    assert_eq!(out["closed"], serde_json::json!([true, true]), "{out}");
    assert_eq!(out["live"], true, "{out}");
}

#[test]
fn the_nodes_tab_shows_names_as_text_not_html() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["runners"][0]["runners"][0]["name"] = "<b>x</b>".into();
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.text = $("tab-nodes").text();
  out.bold = find($("tab-nodes"), function (n) {{ return n.tagName === "B"; }}).length;
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_nodes_tab_shows_names",
    );
    assert!(out["text"].as_str().unwrap().contains("<b>x</b>"), "{out}");
    assert_eq!(out["bold"], 0, "{out}");
}

#[test]
fn a_broker_without_runners_is_drawn_and_a_missing_local_broker_is_said() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["brokers"][0]["zone"] = "lan".into();
    v["runners"][0]["runners"] = serde_json::json!([]);
    let scenario = r##"
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.text = $("tab-nodes").text();
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "a_broker_without_runners",
    );
    let text = out["text"].as_str().unwrap();
    assert!(
        text.contains("home") && text.contains("pool free"),
        "{text}"
    );
    assert!(text.contains("No local broker"), "{text}");
}

fn with_cards(v: &mut Value) {
    v["runner_cards"] = serde_json::json!([
        {"broker": "home", "runner": "box-1", "rows": [
            {"label": "name", "value": "box-1", "tone": "plain"},
            {"label": "machine", "value": "home-pc", "tone": "plain"}
        ]},
        {"broker": "home", "runner": "docker-1", "rows": [
            {"label": "name", "value": "docker-1", "tone": "plain"},
            {"label": "state", "value": "online, busy; can start a job now: no", "tone": "ok"},
            {"label": "programs", "value": "git (only the programs declared in [programs] are listed)", "tone": "plain"},
            {"label": "", "value": "programs not found: adb", "tone": "warn"},
            {"label": "unmet", "value": "adb not found", "tone": "bad"}
        ]}
    ]);
}

#[test]
fn the_runner_card_lists_the_rows_of_the_model_and_has_no_field_list_of_its_own() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    with_cards(&mut v);
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var rows = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === "docker-1"; }});
  out.rows = rows.length;
  rows[0].fire("click");
  out.hidden = $("node-card").hidden;
  out.title = $("node-card-title").textContent;
  out.cells = $("node-card-fields").children.map(function (c) {{ return [c.tagName, c.textContent, c.className]; }});
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_runner_card_lists_the_rows",
    );
    assert_eq!(out["rows"], 1, "{out}");
    assert_eq!(out["hidden"], false, "{out}");
    assert_eq!(out["title"], "docker-1", "{out}");
    assert_eq!(
        out["cells"],
        serde_json::json!([
            ["DT", "Description", "section-head"],
            ["DD", "", "section-head"],
            ["DT", "name", ""],
            ["DD", "docker-1", ""],
            ["DT", "state", ""],
            ["DD", "online, busy; can start a job now: no", "tone-ok"],
            ["DT", "unmet", ""],
            ["DD", "adb not found", "tone-bad"],
            ["DT", "Provided capabilities", "section-head"],
            ["DD", "", "section-head"],
            ["DT", "programs", ""],
            [
                "DD",
                "git (only the programs declared in [programs] are listed)",
                ""
            ],
            ["DT", "", ""],
            ["DD", "programs not found: adb", "tone-warn"]
        ]),
        "{out}"
    );
}

#[test]
fn a_snapshot_without_runner_cards_shows_the_graph_and_no_card_error() {
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.text = $("tab-nodes").text();
  var rows = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === "box-1"; }});
  rows[0].fire("click");
  out.hidden = $("node-card").hidden;
  out.title = $("node-card-title").textContent;
  out.fields = $("node-card-fields").text();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        &scenario,
        "a_snapshot_without_runner_cards",
    );
    let text = out["text"].as_str().unwrap();
    assert!(
        text.contains("box-1") && text.contains("docker-1"),
        "{text}"
    );
    assert_eq!(out["hidden"], false, "{out}");
    assert_eq!(out["title"], "box-1", "{out}");
    assert_eq!(
        out["fields"], "This snapshot carries no card for this runner.",
        "{out}"
    );
}

#[test]
fn there_are_no_runners_or_brokers_tabs_and_g_r_does_nothing() {
    let html = include_str!("../src/page.html");
    for gone in [
        "data-tab=\"runners\"",
        "data-tab=\"brokers\"",
        "id=\"tab-runners\"",
        "id=\"tab-brokers\"",
        "runners, brokers",
    ] {
        assert!(!html.contains(gone), "{gone} in page.html");
    }
    assert!(html.contains(
        "<dt>g q | h | s | p | n</dt><dd>queue, history, stats, profiles (live page), nodes</dd>"
    ));
    assert!(!PAGE.contains("function renderRunners(") && !PAGE.contains("function renderBrokers("));
    let scenario = r##"
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  press("g"); press("r");
  out.r = { queue: $("tab-queue").hidden, hash: location.hash };
  press("g"); press("b");
  out.b = { queue: $("tab-queue").hidden, hash: location.hash };
  location.hash = "#tab=runners";
  handlers.hashchange();
  out.old = { nodes: $("tab-nodes").hidden, queue: $("tab-queue").hidden };
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        scenario,
        "no_runners_tab",
    );
    assert_eq!(
        out["r"],
        serde_json::json!({"queue": false, "hash": ""}),
        "{out}"
    );
    assert_eq!(
        out["b"],
        serde_json::json!({"queue": false, "hash": ""}),
        "{out}"
    );
    assert_eq!(
        out["old"],
        serde_json::json!({"nodes": false, "queue": true}),
        "an old link to the Runners tab opens Nodes: {out}"
    );
}

#[test]
fn the_search_box_of_nodes_hides_the_runners_that_do_not_match() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    with_cards(&mut v);
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var box = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "node-search"; }})[0];
  out.box = !!box;
  box.value = "docker";
  box.fire("input");
  out.runners = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"]; }}).map(function (n) {{ return n.attrs["data-runner"]; }});
  out.kept = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "node-search"; }})[0] === box;
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_search_box_of_nodes",
    );
    assert_eq!(out["box"], true, "{out}");
    assert_eq!(out["runners"], serde_json::json!(["docker-1"]), "{out}");
    assert_eq!(out["kept"], true, "the box survives the redraw: {out}");
}

#[test]
fn a_runner_with_programs_not_found_is_marked_in_the_graph() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["runners"][0]["runners"][1]["caps"]["programs_missing"] = serde_json::json!(["adb"]);
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.marks = find($("tab-nodes"), function (n) {{ return n.className === "rn-warn"; }}).length;
  var row = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-runner"] === "docker-1"; }})[0];
  out.marked = find(row, function (n) {{ return n.className === "rn-warn"; }}).length;
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_runner_with_programs_not_found_is_marked",
    );
    assert_eq!(out["marks"], 1, "{out}");
    assert_eq!(out["marked"], 1, "{out}");
}

#[test]
fn a_runner_offline_for_a_week_is_hidden_with_a_count_until_the_box_is_ticked() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    let old = &mut v["runners"][0]["runners"][1];
    old["liveness"] = "offline".into();
    old["online"] = false.into();
    old["busy"] = false.into();
    old["silent_for_s"] = (8 * 86400).into();
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.before = $("tab-nodes").text();
  var box = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "show-old"; }})[0];
  out.box = !!box;
  box.checked = true;
  box.fire("change");
  out.after = $("tab-nodes").text();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_runner_offline_for_a_week",
    );
    let before = out["before"].as_str().unwrap();
    assert!(!before.contains("docker-1"), "{before}");
    assert!(before.contains("+1 long offline"), "{before}");
    assert!(
        before.contains("Show runners offline for more than 7 days (1 hidden)"),
        "{before}"
    );
    assert_eq!(out["box"], true, "{out}");
    let after = out["after"].as_str().unwrap();
    assert!(after.contains("docker-1"), "{after}");
    assert!(!after.contains("long offline)"), "{after}");
}

#[test]
fn a_machine_card_gives_the_os_and_the_free_disk_their_own_lines() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["runners"][0]["runners"][0]["caps"]["os"] = "Debian GNU/Linux 12 (bookworm)".into();
    v["runners"][0]["runners"][0]["caps"]["disk_mb"] = 112472.into();
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.lines = find($("tab-nodes"), function (n) {{ return n.className === "node-line"; }}).map(function (n) {{ return n.textContent; }});
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_machine_card_lines",
    );
    let lines: Vec<&str> = out["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        lines.contains(&"Debian GNU/Linux 12 (bookworm)"),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("disk free ")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .all(|l| !(l.contains("bookworm") && l.contains("disk free"))),
        "{lines:?}"
    );
}

#[test]
fn a_live_refresh_keeps_the_focus_and_the_caret_in_the_search_box_of_nodes() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    with_cards(&mut v);
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var box = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs.id === "node-search"; }})[0];
  box.focus();
  box.value = "dock";
  box.setSelectionRange(2, 3);
  box.fire("input");
  out.typed = {{ focused: document.activeElement === box, caret: [box.selectionStart, box.selectionEnd] }};
  sources[0].onopen(); await tick();
  out.refreshed = {{ focused: document.activeElement === box, caret: [box.selectionStart, box.selectionEnd] }};
  handlers["doc:keydown"]({{ key: "g", target: document.activeElement, preventDefault: function () {{}} }});
  handlers["doc:keydown"]({{ key: "q", target: document.activeElement, preventDefault: function () {{}} }});
  out.nodes = $("tab-nodes").hidden;
  box.value = "nothing";
  box.fire("input");
  out.none = $("tab-nodes").text();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_live_refresh_keeps_the_focus",
    );
    let kept = serde_json::json!({"focused": true, "caret": [2, 3]});
    assert_eq!(out["typed"], kept, "{out}");
    assert_eq!(out["refreshed"], kept, "{out}");
    assert_eq!(
        out["nodes"], false,
        "keys typed in the box are not shortcuts: {out}"
    );
    assert!(
        out["none"]
            .as_str()
            .unwrap()
            .contains("No runner or machine matches."),
        "{out}"
    );
}

const NEEDS_CARD: &str = r#"
  sources[0].onopen(); await tick();
  $("queue-body").children[0].fire("click"); await tick();
  out.cells = $("card-fields").children.map(function (c) { return [c.tagName, c.textContent]; });
"#;

#[test]
fn the_card_has_a_needs_block_and_an_older_snapshot_has_none() {
    let mut v: Value = serde_json::from_str(&running(
        StepState::Running,
        StepState::Queued,
        JobState::Running,
    ))
    .unwrap();
    let older = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        NEEDS_CARD,
        "no_needs",
    );
    v["jobs"][0]["needs"] = serde_json::json!([
        {"label": "mem_mb", "value": "8192", "tone": "plain"},
        {"label": "programs", "value": "cargo, git", "tone": "plain"}
    ]);
    let newer = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        NEEDS_CARD,
        "needs",
    );
    let texts = |o: &Value| -> Vec<String> {
        o["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c[1].as_str().unwrap().to_string())
            .collect()
    };
    assert!(!texts(&older).contains(&"Requested".to_string()), "{older}");
    let found = texts(&newer);
    let at = found
        .iter()
        .position(|t| t == "Requested")
        .unwrap_or_else(|| panic!("{newer}"));
    assert_eq!(
        found[at + 2..at + 6],
        ["mem_mb", "8192", "programs", "cargo, git"],
        "{newer}"
    );
}

fn cards_snapshot() -> String {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    let mut jobs = v["jobs"].as_array().unwrap().clone();
    for i in 0..7u64 {
        let mut d = v["jobs"][1].clone();
        d["list"] = "history".into();
        d["position"] = Value::Null;
        d["detail"]["wait_reason"] = Value::Null;
        let s = &mut d["detail"]["summary"];
        s["job"] = format!("j-done-{i}").into();
        s["state"] = "passed".into();
        s["runner"] = "box-1".into();
        s["started_at"] = 1_700_000_000_000u64.into();
        s["finished_at"] = (1_700_000_001_000u64 + i * 1000).into();
        jobs.push(d);
    }
    v["jobs"] = jobs.into();
    v["runner_cards"] = serde_json::json!([
        {"broker": "home", "runner": "box-1", "rows": [
            {"label": "name", "value": "box-1", "tone": "plain"},
            {"label": "jobs", "value": "the row of the model", "tone": "plain"},
            {"label": "machine", "value": "home-pc", "tone": "plain"},
            {"label": "zone", "value": "local", "tone": "plain"},
            {"label": "tag held", "value": "gradle by j-run (exclusive)", "tone": "plain"}
        ]}
    ]);
    v.to_string()
}

const NAV: &str = r##"
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  var lnk = function (root, text) { return find(root, function (n) { return n.className === "lnk" && n.textContent === text; })[0]; };
  routes["/api/explain/"] = { body: { fits: [
    { broker: "home", runner: "box-1", fits: true, state: "online" },
    { broker: "vps", runner: "mac-1", fits: false, reasons: ["android-emulator not found", "needs a timeout of 1800 s, the runner ceiling is 900 s"], state: "offline" }
  ] } };
  var explains = function () { return fetches.filter(function (u) { return u.indexOf("/api/explain/") === 0; }); };
  var tabOf = function () { return ["details", "runners", "log"].filter(function (t) { return !$("card-" + t).hidden; }).join(); };
  var view = function () {
    var job = !$("card").hidden, back = job ? $("card-back") : $("node-card-back");
    return { job: job, runner: !$("node-card").hidden, title: job ? $("card-title").textContent : $("node-card-title").textContent,
      back: back.hidden ? null : back.textContent, tab: job ? tabOf() : null };
  };
  var verdicts = function () {
    return find($("card-runners"), function (n) { return n.tagName === "TR" && n.attrs["data-runner"]; }).map(function (tr) {
      return [tr.children[0].children[0].textContent, tr.children[0].children[2].textContent, tr.children[1].textContent, tr.children[5].textContent, tr.children[5].className,
        tr.children[6].children.map(function (d) { return d.textContent; })];
    });
  };
  var graphRow = function (name) { return find($("tab-nodes"), function (n) { return n.attrs && n.attrs["data-runner"] === name; })[0]; };
  var toNodes = function () { location.hash = "#tab=nodes"; handlers.hashchange(); };
  var toQueue = function () { location.hash = "#tab=queue"; handlers.hashchange(); };
"##;

fn nav(scenario: &str, test: &str) -> Value {
    run_snapshot(
        "{ live: true, logs: {} }",
        &cards_snapshot(),
        &format!("{NAV}\n  sources[0].onopen(); await tick();\n{scenario}"),
        test,
    )
}

#[test]
fn the_runners_tab_lists_fits_and_does_not_fit_with_reasons_and_states() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  out.before = view();
  $("card-tab-runners").fire("click");
  out.asking = $("card-runners").text();
  await tick();
  out.after = view();
  out.note = $("card-runners").children[0].text();
  out.rows = verdicts();
  out.text = $("card-runners").text();
  out.url = explains();
"#,
        "the_runners_tab_lists",
    );
    assert_eq!(out["before"]["tab"], "details", "{out}");
    assert!(
        out["asking"]
            .as_str()
            .unwrap()
            .contains("Asking the broker"),
        "{out}"
    );
    assert_eq!(out["after"]["tab"], "runners", "{out}");
    assert_eq!(
        out["note"], "The runners of every broker, as they are now.",
        "{out}"
    );
    assert_eq!(
        out["rows"],
        serde_json::json!([
            ["box-1", "online", "local", "fits", "state-passed", []],
            [
                "mac-1",
                "offline",
                "",
                "does not fit",
                "state-failed",
                [
                    "android-emulator not found",
                    "needs a timeout of 1800 s, the runner ceiling is 900 s"
                ]
            ]
        ]),
        "{out}"
    );
    let text = out["text"].as_str().unwrap();
    for load in ["cores", "GB", "free", "busy", "queue"] {
        assert!(!text.contains(load), "no load figure {load}: {text}");
    }
    assert_eq!(out["url"], serde_json::json!(["/api/explain/j-run"]));
}

#[test]
fn the_tab_is_on_a_queued_a_running_and_a_finished_job() {
    let out = nav(
        r##"
  var open = async function (key, row) {
    row.fire("click"); await tick();
    var shownTab = !$("card-tab-runners").hidden;
    $("card-tab-runners").fire("click"); await tick();
    out[key] = { tab: shownTab, title: $("card-title").textContent, url: explains()[explains().length - 1], rows: verdicts().length };
  };
  await open("running", $("queue-body").children[0]);
  await open("queued", $("queue-body").children[1]);
  location.hash = "#tab=history"; handlers.hashchange();
  await open("finished", $("history-body").children[0]);
"##,
        "the_tab_is_on_every_job",
    );
    for (key, job, state) in [
        ("running", "j-run", "running"),
        ("queued", "j-queued", "queued"),
        ("finished", "j-done-6", "passed"),
    ] {
        assert_eq!(
            out[key],
            serde_json::json!({"tab": true, "title": format!("{job} · {state}"),
                "url": format!("/api/explain/{job}"), "rows": 2}),
            "{out}"
        );
    }
}

#[test]
fn the_runners_tab_leaves_out_unmanaged_runners() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    v["runners"][0]["runners"]
        .as_array_mut()
        .unwrap()
        .push(unmanaged_runner("gh-idle", "idle", true));
    let scenario = r##"
  var idle = { broker: "home", runner: "gh-idle", fits: false, reasons: ["busy"], state: "online" };
  routes["/api/explain/"] = { body: { fits: [
    { broker: "home", runner: "box-1", fits: true, state: "online" }, idle
  ] } };
  var open = async function (key, row) {
    row.fire("click"); await tick();
    $("card-tab-runners").fire("click"); await tick();
    out[key] = find($("card-runners"), function (n) { return n.tagName === "TR" && n.attrs["data-runner"]; }).map(function (n) { return n.attrs["data-runner"]; });
  };
  await open("queued", $("queue-body").children[1]);
  location.hash = "#tab=history"; handlers.hashchange();
  await open("finished", $("history-body").children[0]);
  routes["/api/explain/"] = { body: { fits: [idle] } };
  await open("only", $("history-body").children[1]);
  out.text = $("card-runners").text();
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!("{NAV}\n  sources[0].onopen(); await tick();\n{scenario}"),
        "the_runners_tab_leaves_out_unmanaged",
    );
    assert_eq!(out["queued"], serde_json::json!(["box-1"]), "{out}");
    assert_eq!(out["finished"], serde_json::json!(["box-1"]), "{out}");
    assert_eq!(out["only"], serde_json::json!([]), "{out}");
    assert!(
        out["text"]
            .as_str()
            .unwrap()
            .contains("The broker knows no runner."),
        "{out}"
    );
}

#[test]
fn another_job_opened_from_the_grid_keeps_the_selected_tab() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  out.first = view().tab;
  $("card-tab-runners").fire("click"); await tick();
  $("queue-body").children[1].fire("click"); await tick();
  out.second = view();
  $("card-tab-details").fire("click");
  $("queue-body").children[0].fire("click"); await tick();
  out.third = view().tab;
"#,
        "another_job_keeps_the_tab",
    );
    assert_eq!(out["first"], "details", "{out}");
    assert_eq!(out["second"]["tab"], "runners", "{out}");
    assert_eq!(out["second"]["title"], "j-queued · queued", "{out}");
    assert_eq!(out["third"], "details", "{out}");
}

#[test]
fn opening_the_tab_asks_for_one_job_only() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  out.opened = explains().length;
  $("card-tab-runners").fire("click"); await tick();
  out.tab = explains().length;
  sources[0].onopen(); await tick();
  sources[0].onopen(); await tick();
  out.snapshots = explains().length;
  $("card-tab-details").fire("click");
  $("card-tab-runners").fire("click"); await tick();
  out.again = explains().length;
  $("queue-body").children[1].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  out.urls = explains();
"#,
        "opening_the_tab_asks_for_one_job_only",
    );
    assert_eq!(
        out["opened"], 0,
        "a card asks nothing until its tab opens: {out}"
    );
    assert_eq!(out["tab"], 1, "{out}");
    assert_eq!(out["snapshots"], 1, "a snapshot asks for no verdict: {out}");
    assert_eq!(out["again"], 1, "the open card keeps its answer: {out}");
    assert_eq!(
        out["urls"],
        serde_json::json!(["/api/explain/j-run", "/api/explain/j-queued"]),
        "{out}"
    );
}

#[test]
fn an_older_broker_with_no_fits_keeps_the_tab_and_says_why() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    v["brokers"][0]["version"] = "0.16.0".into();
    let scenario = r#"
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  out.hidden = $("card-tab-runners").hidden;
  out.view = view();
  out.text = $("card-runners").text();
  out.rows = verdicts().length;
"#;
    for (answer, test) in [
        (
            "routes[\"/api/explain/\"] = { body: { job: \"j-run\" } };",
            "no_fits_field",
        ),
        (
            "routes[\"/api/explain/\"] = { body: { fits: null } };",
            "null_fits",
        ),
        (
            "routes[\"/api/explain/\"] = { ok: false, body: null };",
            "not_found",
        ),
    ] {
        let out = run_snapshot(
            "{ live: true, logs: {} }",
            &v.to_string(),
            &format!("{NAV}\n  sources[0].onopen(); await tick();\n{answer}\n{scenario}"),
            test,
        );
        assert_eq!(out["hidden"], false, "{test}: {out}");
        assert_eq!(out["view"]["tab"], "runners", "{test}: {out}");
        assert_eq!(out["rows"], 0, "{test}: {out}");
        assert_eq!(
            out["text"],
            "The broker home (version 0.16.0) gives no runner verdicts for this job: it may be older than this hub; upgrade it with `localrunner upgrade`.",
            "{test}: {out}"
        );
    }
    let saved = run_snapshot(
        "{ live: false, logs: {}, with_logs: false }",
        &cards_snapshot(),
        &format!(
            "{NAV}\n  $(\"queue-body\").children[0].fire(\"click\"); await tick();\n  out.hidden = $(\"card-tab-runners\").hidden;\n  out.asked = explains().length;"
        ),
        "saved_snapshot",
    );
    assert_eq!(
        saved,
        serde_json::json!({"hidden": true, "asked": 0}),
        "a saved page has nobody to ask"
    );
}

#[test]
fn back_returns_to_the_card_it_came_from_with_its_tab() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  lnk($("card-runners"), "box-1").fire("click");
  out.runner = view();
  $("node-card-back").fire("click");
  out.back = view();
  out.asked = explains().length;
  out.rows = verdicts().length;
"#,
        "back_returns_to_the_card",
    );
    assert_eq!(
        out["runner"],
        serde_json::json!({"job": false, "runner": true, "title": "box-1",
            "back": "← Back to job j-run", "tab": null}),
        "{out}"
    );
    assert_eq!(
        out["back"],
        serde_json::json!({"job": true, "runner": false, "title": "j-run · running",
            "back": null, "tab": "runners"}),
        "{out}"
    );
    assert_eq!(out["asked"], 1, "{out}");
    assert_eq!(out["rows"], 2, "{out}");
}

#[test]
fn a_card_opened_from_the_page_has_no_back_arrow() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  out.job = view();
  toNodes();
  graphRow("box-1").fire("click");
  out.runner = view();
  find($("tab-nodes"), function (n) { return n.attrs && n.attrs["data-node"] === "home"; })[0].fire("click");
  out.machine = view();
  toQueue();
  $("queue-body").children[1].fire("click"); await tick();
  out.queued = view();
"#,
        "a_card_opened_from_the_page",
    );
    for key in ["job", "runner", "machine", "queued"] {
        assert_eq!(out[key]["back"], Value::Null, "{key}: {out}");
    }
    assert_eq!(out["runner"]["title"], "box-1", "{out}");
    assert_eq!(out["machine"]["title"], "home", "{out}");
}

#[test]
fn close_clears_the_history() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  lnk($("card-fields"), "box-1").fire("click");
  out.before = view();
  $("node-card-close").fire("click");
  out.closed = { job: $("card").hidden, runner: $("node-card").hidden };
  toNodes();
  graphRow("box-1").fire("click");
  out.after = view();
  lnk($("node-card-fields"), "j-run").fire("click"); await tick();
  out.job = view();
  $("card-back").fire("click");
  out.home = view();
"#,
        "close_clears_the_history",
    );
    assert_eq!(out["before"]["back"], "← Back to job j-run", "{out}");
    assert_eq!(
        out["closed"],
        serde_json::json!({"job": true, "runner": true}),
        "{out}"
    );
    assert_eq!(out["after"]["back"], Value::Null, "{out}");
    assert_eq!(out["job"]["back"], "← Back to runner box-1", "{out}");
    assert_eq!(out["home"]["title"], "box-1", "{out}");
    assert_eq!(
        out["home"]["back"],
        Value::Null,
        "the job card of before Close is not in the history: {out}"
    );
}

#[test]
fn switching_a_tab_is_not_a_history_step() {
    let out = nav(
        r#"
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  $("card-tab-details").fire("click");
  $("card-tab-log").fire("click");
  out.log = view();
  lnk($("card-fields"), "box-1").fire("click");
  out.runner = view();
  $("node-card-back").fire("click");
  out.back = view();
"#,
        "switching_a_tab",
    );
    assert_eq!(out["log"]["tab"], "log", "{out}");
    assert_eq!(out["log"]["back"], Value::Null, "{out}");
    assert_eq!(out["runner"]["back"], "← Back to job j-run", "{out}");
    assert_eq!(out["back"]["tab"], "log", "{out}");
    assert_eq!(
        out["back"]["back"],
        Value::Null,
        "one step back reaches the card opened from the page: {out}"
    );
}

#[test]
fn the_job_card_runner_field_links_to_the_runner_card() {
    let out = nav(
        r#"
  $("queue-body").children[1].fire("click"); await tick();
  out.queued = find($("card-fields"), function (n) { return n.className === "lnk"; }).length;
  $("queue-body").children[0].fire("click"); await tick();
  out.field = find($("card-fields"), function (n) { return n.className === "lnk"; }).map(function (n) { return n.textContent; });
  lnk($("card-fields"), "box-1").fire("click");
  out.runner = view();
"#,
        "the_job_card_runner_field",
    );
    assert_eq!(out["queued"], 0, "a queued job has no runner: {out}");
    assert_eq!(out["field"], serde_json::json!(["box-1"]), "{out}");
    assert_eq!(
        out["runner"],
        serde_json::json!({"job": false, "runner": true, "title": "box-1",
            "back": "← Back to job j-run", "tab": null}),
        "{out}"
    );
}

#[test]
fn the_runner_card_links_its_jobs_and_the_holder_of_a_tag() {
    let out = nav(
        r#"
  toNodes();
  graphRow("box-1").fire("click");
  var cells = $("node-card-fields").children;
  out.labels = cells.filter(function (c) { return c.tagName === "DT"; }).map(function (c) { return c.textContent; });
  var jobs = cells.filter(function (c) { return c.className === "jobs"; })[0];
  out.jobs = jobs.children.map(function (d) { return d.text(); });
  var heldCell = cells[cells.map(function (c) { return c.textContent; }).indexOf("tag held") + 1];
  out.held = heldCell.text();
  out.heldLink = lnk(heldCell, "j-run") != null;
  out.model = $("node-card-fields").text().indexOf("the row of the model") >= 0;
  lnk(jobs, "j-run").fire("click"); await tick();
  out.job = view();
  $("card-back").fire("click");
  lnk(heldCell, "j-run").fire("click"); await tick();
  out.holder = view();
  toNodes();
  find($("tab-nodes"), function (n) { return n.attrs && n.attrs["data-node"] === "home"; })[0].fire("click");
  lnk($("node-card-fields"), "box-1").fire("click");
  out.fromMachine = view();
  $("node-card-back").fire("click");
  out.machine = view();
"#,
        "the_runner_card_links",
    );
    assert_eq!(
        out["labels"],
        serde_json::json!([
            "Description",
            "name",
            "machine",
            "job",
            "Provided capabilities",
            "tag held",
            "zone"
        ]),
        "{out}"
    );
    assert_eq!(
        out["jobs"],
        serde_json::json!(["j-run running (unit)"]),
        "only the active job, and it is the last field: {out}"
    );
    assert_eq!(out["model"], false, "{out}");
    assert_eq!(out["held"], "gradle by j-run (exclusive)", "{out}");
    assert_eq!(out["heldLink"], true, "{out}");
    assert_eq!(out["job"]["title"], "j-run · running", "{out}");
    assert_eq!(out["job"]["back"], "← Back to runner box-1", "{out}");
    assert_eq!(out["holder"]["title"], "j-run · running", "{out}");
    assert_eq!(out["holder"]["back"], "← Back to runner box-1", "{out}");
    assert_eq!(out["fromMachine"]["title"], "box-1", "{out}");
    assert_eq!(
        out["fromMachine"]["back"], "← Back to machine home",
        "{out}"
    );
    assert_eq!(out["machine"]["title"], "home", "{out}");
    assert_eq!(out["machine"]["back"], Value::Null, "{out}");
}

#[test]
fn a_runner_of_the_graph_opens_its_card_from_the_keyboard() {
    let out = nav(
        r#"
  toNodes();
  var row = graphRow("box-1");
  out.attrs = [row.attrs.tabindex, row.attrs.role];
  var press = function (key) { var stopped = false; row.listeners.keydown.forEach(function (f) { f({ key: key, stopPropagation: function () { stopped = true; }, preventDefault: function () {} }); }); return stopped; };
  out.other = { stopped: press("a"), open: !$("node-card").hidden };
  out.enter = { stopped: press("Enter"), view: view() };
  $("node-card-close").fire("click");
  out.space = { stopped: press(" "), view: view() };
"#,
        "a_runner_of_the_graph_from_the_keyboard",
    );
    assert_eq!(out["attrs"], serde_json::json!(["0", "button"]), "{out}");
    assert_eq!(
        out["other"],
        serde_json::json!({"stopped": false, "open": false}),
        "{out}"
    );
    for key in ["enter", "space"] {
        assert_eq!(
            out[key]["stopped"], true,
            "the machine card does not open too: {out}"
        );
        assert_eq!(out[key]["view"]["title"], "box-1", "{out}");
        assert_eq!(out[key]["view"]["runner"], true, "{out}");
        assert_eq!(out[key]["view"]["back"], Value::Null, "{out}");
    }
}

#[test]
fn the_selection_of_a_row_follows_the_job_that_was_clicked() {
    let mut without: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    without["jobs"].as_array_mut().unwrap().remove(0);
    let scenario = format!(
        r#"
  var marks = function () {{ return $("queue-body").children.map(function (tr) {{ return tr.classList.contains("sel"); }}); }};
  var first = $("queue-body").children[0], second = $("queue-body").children[1];
  out.start = marks();
  first.fire("click"); await tick();
  out.first = marks();
  second.fire("click"); await tick();
  out.second = marks();
  nextData = {without}; sources[0].onopen(); await tick();
  out.shifted = {{ marks: marks(), title: $("card-title").textContent }};
"#
    );
    let out = nav(&scenario, "the_selection_follows_the_job");
    assert_eq!(out["start"][0], false, "{out}");
    assert_eq!(out["first"][0], true, "{out}");
    assert_eq!(out["first"][1], false, "{out}");
    assert_eq!(
        out["second"][0], false,
        "the old row is not left marked: {out}"
    );
    assert_eq!(out["second"][1], true, "{out}");
    assert_eq!(
        out["shifted"]["marks"][0], true,
        "the mark moved with the job: {out}"
    );
    assert_eq!(out["shifted"]["title"], "j-queued · queued", "{out}");
}

#[test]
fn the_graph_shows_the_version_of_a_broker_and_of_its_runners() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["brokers"][0]["version"] = "0.18.0".into();
    v["runners"][0]["runners"][0]["caps"]["os"] = "Windows 11".into();
    v["runners"][0]["runners"][0]["caps"]["version"] = "0.17.0".into();
    let scenario = format!(
        r##"{WALK}
  location.hash = "#tab=nodes";
  handlers.hashchange();
  var texts = function (cls) {{ return find($("tab-nodes"), function (n) {{ return n.className === cls; }}).map(function (n) {{ return n.textContent; }}); }};
  out.lines = texts("node-line");
  out.caps = texts("rn-cap");
  find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-node"] === "home"; }})[0].fire("click");
  out.card = $("node-card-fields").text();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "the_graph_shows_the_version",
    );
    let lines = out["lines"].to_string();
    assert!(lines.contains("Windows 11 · localrunner 0.18.0"), "{out}");
    let caps = out["caps"].to_string();
    assert!(caps.contains("· 0.17.0"), "{out}");
    assert!(
        out["card"].as_str().unwrap().contains("Version0.18.0"),
        "{out}"
    );
}

#[test]
fn the_list_of_suitable_runners_names_a_runner_as_the_grid_does() {
    let out = nav(
        r#"
  routes["/api/explain/"] = { body: { fits: [
    { broker: "vps", runner: "local:light", fits: true, state: "online" }
  ] } };
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  out.rows = verdicts();
"#,
        "the_list_names_a_runner_as_the_grid",
    );
    assert_eq!(out["rows"][0][0], "vps:light", "{out}");
}

#[test]
fn a_runner_card_and_a_job_card_list_capabilities_and_requests_in_one_order() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    v["jobs"][0]["needs"] = serde_json::json!([
        {"label": "programs", "value": "cargo", "tone": "plain"},
        {"label": "cpu", "value": "2", "tone": "plain"},
        {"label": "mem_mb", "value": "8192", "tone": "plain"},
        {"label": "timeout_s", "value": "600", "tone": "plain"},
        {"label": "platform", "value": "linux", "tone": "plain"}
    ]);
    v["runner_cards"] = serde_json::json!([
        {"broker": "home", "runner": "box-1", "rows": [
            {"label": "programs", "value": "cargo", "tone": "plain"},
            {"label": "cpu", "value": "4", "tone": "plain"},
            {"label": "name", "value": "box-1", "tone": "plain"},
            {"label": "mem_mb", "value": "16384", "tone": "plain"},
            {"label": "max_job_timeout_s", "value": "3600", "tone": "plain"},
            {"label": "platforms", "value": "linux", "tone": "plain"}
        ]}
    ]);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!(
            r##"{NAV}
  sources[0].onopen(); await tick();
  var labels = function (id) {{
    return $(id).children.filter(function (c) {{ return c.tagName === "DT"; }}).map(function (c) {{ return c.textContent; }});
  }};
  $("queue-body").children[0].fire("click"); await tick();
  out.job = labels("card-fields");
  toNodes();
  graphRow("box-1").fire("click"); await tick();
  out.runner = labels("node-card-fields");
"##
        ),
        "cards_in_one_order",
    );
    let tail = |key: &str, head: &str| -> Vec<String> {
        let all: Vec<String> = out[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        let at = all
            .iter()
            .position(|l| l == head)
            .unwrap_or_else(|| panic!("{out}"));
        all[at + 1..].to_vec()
    };
    assert_eq!(
        tail("job", "Requested"),
        ["platform", "timeout_s", "mem_mb", "cpu", "programs"],
        "{out}"
    );
    assert_eq!(
        tail("runner", "Provided capabilities"),
        [
            "platforms",
            "max_job_timeout_s",
            "mem_mb",
            "cpu",
            "programs"
        ],
        "{out}"
    );
    assert_eq!(out["job"][0], "Description", "{out}");
    assert_eq!(out["runner"][0], "Description", "{out}");
}

#[test]
fn a_long_wait_stays_short_in_the_grid_and_whole_in_the_card() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    let reason = "no runner of any broker fits: the runner box-1 is busy with a job, the runner mac-1 is offline since yesterday";
    v["jobs"][1]["detail"]["wait_reason"] = reason.into();
    v["jobs"][1]["detail"]["summary"]["queued_at"] = 1_700_000_000_000u64.into();
    let id = v["jobs"][1]["detail"]["summary"]["job"]
        .as_str()
        .unwrap()
        .to_string();
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!(
            r##"{NAV}
  sources[0].onopen(); await tick();
  var tr = $("queue-body").children.filter(function (r) {{ return r.getAttribute("data-job") === "{id}"; }})[0];
  var td = tr.children.filter(function (c) {{ return c.getAttribute("data-col") === "wait"; }})[0];
  out.cell = td.textContent;
  out.title = td.title;
  tr.fire("click"); await tick();
  out.card = $("card-fields").text();
"##
        ),
        "a_long_wait",
    );
    let cell = out["cell"].as_str().unwrap();
    assert!(cell.len() < 60, "{cell}");
    assert!(cell.contains('…'), "{cell}");
    let age = cell.rsplit('(').next().unwrap();
    assert!(
        age.trim_end_matches(')')
            .chars()
            .all(|c| c.is_ascii_alphanumeric())
            && age.contains('d'),
        "a wait of years shows days and hours only: {cell}"
    );
    assert_eq!(out["title"], reason, "{out}");
    assert!(out["card"].as_str().unwrap().contains(reason), "{out}");
}

#[test]
fn a_held_slot_is_a_running_row_and_the_wait_cell_names_it() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    let mut slot = v["jobs"][0].clone();
    slot["list"] = "running".into();
    slot["last_lines"] = serde_json::json!([]);
    slot["detail"]["steps"] = serde_json::json!([]);
    let s = &mut slot["detail"]["summary"];
    s["job"] = "box-1 (slot)".into();
    s["state"] = "running".into();
    s["runner"] = "box-1".into();
    s["project"] = Value::Null;
    s["label"] = Value::Null;
    s["profile"] = Value::Null;
    s["started_at"] = 1_700_000_000_000u64.into();
    s["timeout_s"] = 21600u64.into();
    slot["slot"] = serde_json::json!({"runner": "box-1", "held_since": 1_700_000_000_000u64, "held_s": 360, "ttl_s": 21600});
    let reason = "waits for the slot of box-1 (held 6 min): needs 1024 MB, 0 free; up to 5 h 54 min by the slot TTL, a ceiling and not a forecast: the slot is released when the job of its runner ends, usually much sooner";
    v["jobs"][1]["detail"]["wait_reason"] = reason.into();
    let id = v["jobs"][1]["detail"]["summary"]["job"]
        .as_str()
        .unwrap()
        .to_string();
    v["jobs"].as_array_mut().unwrap().push(slot);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!(
            r##"{NAV}
  sources[0].onopen(); await tick();
  var rowOf = function (job) {{ return $("queue-body").children.filter(function (r) {{ return r.getAttribute("data-job") === job; }})[0]; }};
  var cell = function (tr, c) {{ return tr.children.filter(function (td) {{ return td.getAttribute("data-col") === c; }})[0].textContent; }};
  var slot = rowOf("box-1 (slot)");
  out.cls = slot.className;
  out.state = cell(slot, "state");
  out.runner = cell(slot, "runner");
  out.slotWait = cell(slot, "wait");
  out.wait = cell(rowOf("{id}"), "wait");
  slot.fire("click"); await tick();
  out.view = view();
"##
        ),
        "a_held_slot_row",
    );
    assert!(out["cls"].as_str().unwrap().contains("slot"), "{out}");
    assert_eq!(out["state"], "running", "{out}");
    assert_eq!(out["runner"], "box-1", "{out}");
    let slot_wait = out["slotWait"].as_str().unwrap();
    assert!(slot_wait.starts_with("slot held "), "{out}");
    assert!(slot_wait.ends_with(" · TTL 6h0m"), "{out}");
    let wait = out["wait"].as_str().unwrap();
    assert!(
        wait.starts_with("waits for the slot of box-1 (held 6 min) ("),
        "{out}"
    );
    assert_eq!(out["view"]["runner"], true, "{out}");
    assert_eq!(out["view"]["job"], false, "{out}");
}

#[test]
fn a_waiting_slot_is_a_waiting_row_after_the_queued_orders() {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    let mut slot = v["jobs"][1].clone();
    slot["list"] = "queued".into();
    slot["position"] = Value::Null;
    slot["last_lines"] = serde_json::json!([]);
    slot["detail"]["steps"] = serde_json::json!([]);
    let reason = "slot of the unmanaged runner waits: needs 16384 MB, 15872 free";
    slot["detail"]["wait_reason"] = reason.into();
    let s = &mut slot["detail"]["summary"];
    s["job"] = "box-1 (slot)".into();
    s["state"] = "queued".into();
    s["runner"] = "box-1".into();
    s["project"] = Value::Null;
    s["label"] = Value::Null;
    s["profile"] = Value::Null;
    s["started_at"] = Value::Null;
    s["queued_at"] = 1_700_000_000_000u64.into();
    slot["waiting_slot"] = serde_json::json!({"runner": "box-1", "waiting_since": 1_700_000_000_000u64, "waiting_s": 90, "wait_reason": "needs 16384 MB, 15872 free", "wait_code": "memory"});
    let id = v["jobs"][1]["detail"]["summary"]["job"]
        .as_str()
        .unwrap()
        .to_string();
    v["jobs"].as_array_mut().unwrap().insert(0, slot);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!(
            r##"{NAV}
  sources[0].onopen(); await tick();
  var rows = $("queue-body").children;
  var rowOf = function (job) {{ return rows.filter(function (r) {{ return r.getAttribute("data-job") === job; }})[0]; }};
  var cell = function (tr, c) {{ return tr.children.filter(function (td) {{ return td.getAttribute("data-col") === c; }})[0]; }};
  var slot = rowOf("box-1 (slot)");
  out.cls = slot.className;
  out.title = slot.title;
  out.state = cell(slot, "state").textContent;
  out.runner = cell(slot, "runner").textContent;
  out.wait = cell(slot, "wait").textContent;
  out.waitTitle = cell(slot, "wait").title;
  out.after = rows.indexOf(slot) > rows.indexOf(rowOf("{id}"));
  slot.fire("click"); await tick();
  out.view = view();
"##
        ),
        "a_waiting_slot_row",
    );
    assert!(out["cls"].as_str().unwrap().contains("slot"), "{out}");
    assert!(
        out["title"]
            .as_str()
            .unwrap()
            .contains("waits for the slot of the unmanaged runner box-1"),
        "{out}"
    );
    assert_eq!(out["state"], "waiting", "{out}");
    assert_eq!(out["runner"], "box-1", "{out}");
    let wait = out["wait"].as_str().unwrap();
    assert!(
        wait.starts_with("slot waits: needs 16384 MB, 15872 free ("),
        "{out}"
    );
    assert_eq!(out["waitTitle"], reason, "{out}");
    assert_eq!(out["after"], true, "{out}");
    assert_eq!(out["view"]["runner"], true, "{out}");
    assert_eq!(out["view"]["job"], false, "{out}");
}

#[test]
fn the_nodes_tab_shows_the_same_nodes_as_a_table_after_the_switch() {
    let scenario = r##"
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.graph = find($("tab-nodes"), function (n) { return n.attrs && n.attrs["data-node"]; }).length;
  out.tableBefore = find($("tab-nodes"), function (n) { return n.attrs && n.attrs.id === "node-table"; }).length;
  find($("tab-nodes"), function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; })[0].fire("click");
  out.tableAfter = find($("tab-nodes"), function (n) { return n.attrs && n.attrs.id === "node-table"; }).length;
  out.graphAfter = find($("tab-nodes"), function (n) { return n.attrs && n.attrs["data-node"]; }).length;
  out.header = find($("tab-nodes"), function (n) { return n.tagName === "TH"; }).map(function (n) { return n.textContent; });
  out.rows = find($("tab-nodes"), function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0; }).map(function (n) { return n.text(); });
  find($("tab-nodes"), function (n) { return n.tagName === "TH" && n.textContent === "Name"; })[0].fire("click");
  out.sorted = find($("tab-nodes"), function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0; }).map(function (n) { return n.text(); });
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &nodes_snapshot(),
        scenario,
        "the_nodes_tab_shows_the_same_nodes_as_a_table",
    );
    assert!(out["graph"].as_u64().unwrap() >= 1, "{out}");
    assert_eq!(out["tableBefore"], 0, "{out}");
    assert_eq!(out["tableAfter"], 1, "{out}");
    assert_eq!(out["graphAfter"], 0, "{out}");
    let header: Vec<&str> = out["header"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h.as_str().unwrap())
        .collect();
    assert_eq!(
        header,
        [
            "Name",
            "Kind",
            "Zone",
            "State",
            "Version",
            "Tags",
            "Free resources",
            "Queue"
        ]
    );
    let rows = out["rows"].as_array().unwrap();
    assert!(rows.len() >= 2, "{out}");
    assert!(
        rows.iter().any(|r| r.as_str().unwrap().contains("box-1")),
        "{out}"
    );
    let sorted = out["sorted"].as_array().unwrap();
    assert_eq!(sorted.len(), rows.len(), "{out}");
}

#[test]
fn node_filters_apply_to_graph_and_table_and_live_in_the_address() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    for (name, available, runner) in [("vps", true, "far-1"), ("off", false, "gone-1")] {
        v["brokers"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"name": name, "zone": "remote", "available": available}));
        let mut group = v["runners"][0].clone();
        group["broker"] = name.into();
        group["runners"].as_array_mut().unwrap().truncate(1);
        group["runners"][0]["name"] = runner.into();
        v["runners"].as_array_mut().unwrap().push(group);
    }
    let scenario = r##"
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  var tab = function (pred) { return find($("tab-nodes"), pred); };
  var nodes = function () { return tab(function (n) { return n.attrs && n.attrs["data-node"]; }).map(function (n) { return n.attrs["data-node"]; }); };
  var rows = function () { return tab(function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0; }).map(function (n) { return n.children[0].text(); }); };
  var boxes = function () { return tab(function (n) { return n.tagName === "INPUT" && n.attrs.type === "checkbox" && n.attrs["data-broker"]; }); };
  var select = function (label) { return tab(function (n) { return n.tagName === "SELECT" && n.attrs["aria-label"] === label; })[0]; };
  location.hash = "#tab=nodes&n_broker=vps";
  handlers.hashchange();
  out.graph = nodes();
  out.graphText = $("tab-nodes").text();
  out.boxes = boxes().map(function (b) { return [b.attrs["data-broker"], b.checked]; });
  tab(function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; })[0].fire("click");
  out.rows = rows();
  out.tableText = $("tab-nodes").text();
  var state = select("State");
  out.states = state.children.map(function (o) { return o.attrs.value; });
  state.value = "busy";
  state.fire("change");
  out.stateHash = location.hash;
  var zone = select("Zone");
  zone.value = "remote";
  zone.fire("change");
  var off = boxes()[2];
  off.checked = true;
  off.fire("change");
  out.allHash = location.hash;
  location.hash = "#tab=nodes";
  handlers.hashchange();
  out.reset = rows();
  var box = boxes()[0];
  box.checked = false;
  box.fire("change");
  out.uncheckedHash = location.hash;
"##;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        scenario,
        "node_filters_apply_to_graph_and_table",
    );
    assert_eq!(out["graph"], serde_json::json!(["home", "vps"]), "{out}");
    for key in ["graphText", "tableText"] {
        assert!(
            out[key].as_str().unwrap().contains("hidden by filter: 5"),
            "{out}"
        );
    }
    assert_eq!(
        out["boxes"],
        serde_json::json!([["home", false], ["vps", true], ["off", false]]),
        "{out}"
    );
    assert_eq!(out["rows"], serde_json::json!(["far-1", "vps"]), "{out}");
    for state in ["online", "offline", "busy"] {
        assert!(
            out["states"]
                .as_array()
                .unwrap()
                .contains(&Value::from(state)),
            "options come from the unfiltered rows: {out}"
        );
    }
    let hash = out["stateHash"].as_str().unwrap();
    assert!(hash.contains("n_state=busy"), "{out}");
    assert!(hash.contains("n_broker=vps"), "{out}");
    let all = out["allHash"].as_str().unwrap();
    assert!(all.contains("n_zone=remote"), "{out}");
    assert!(all.contains("n_broker=vps&n_broker=off"), "{out}");
    assert!(
        out["reset"].as_array().unwrap().len() > 5,
        "no filter left: {out}"
    );
    let unchecked = out["uncheckedHash"].as_str().unwrap();
    assert!(
        unchecked.contains("n_broker=vps&n_broker=off") && !unchecked.contains("n_broker=home"),
        "{out}"
    );
}

const CELLS: &str = r##"
  var labels = function (rows) { return rows.map(function (tr) { return tr.children.map(function (td) { return td.getAttribute("data-label"); }); }); };
  out.queue = labels($("queue-body").children);
  location.hash = "#tab=history";
  handlers.hashchange();
  out.history = labels($("history-body").children);
  toNodes();
  find($("tab-nodes"), function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; })[0].fire("click");
  out.nodes = labels(find($("tab-nodes"), function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0; }));
  toQueue();
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); await tick();
  out.fits = labels(find($("card-runners"), function (n) { return n.tagName === "TR" && n.attrs["data-runner"]; }));
"##;

#[test]
fn every_cell_names_its_column() {
    let out = nav(CELLS, "every_cell_names_its_column");
    for table in ["queue", "history", "nodes", "fits"] {
        let rows = out[table].as_array().unwrap();
        assert!(!rows.is_empty(), "{table}: {out}");
        for row in rows {
            let cells = row.as_array().unwrap();
            assert!(!cells.is_empty(), "{table}: {out}");
            for cell in cells {
                assert!(!cell.as_str().unwrap().is_empty(), "{table}: {out}");
            }
        }
    }
    assert_eq!(out["queue"][0][0], "#", "{out}");
    assert_eq!(out["queue"][0][1], "Job", "{out}");
    assert_eq!(out["history"][0][1], "Result", "{out}");
    assert_eq!(out["nodes"][0][0], "Name", "{out}");
    assert_eq!(
        out["fits"][0],
        serde_json::json!([
            "Runner",
            "Zone",
            "Speed",
            "timeout_s",
            "cpu",
            "Verdict",
            "Why not"
        ]),
        "{out}"
    );
}

#[test]
fn the_menu_button_counts_the_filters_and_opens() {
    let scenario = r##"
  var text = function () { return $("menu-toggle").textContent; };
  var open = function () { return document.body.className.split(" ").indexOf("menu-open") >= 0; };
  out.initial = text();
  $("f-project").value = "alpha"; $("f-project").fire("input");
  $("f-zone").value = "local"; $("f-zone").fire("input");
  out.two = text();
  $("menu-toggle").fire("click");
  out.opened = [open(), $("menu-toggle").getAttribute("aria-expanded")];
  $("menu-toggle").fire("click");
  out.closed = [open(), $("menu-toggle").getAttribute("aria-expanded")];
  location.hash = "#tab=nodes&n_zone=lan";
  handlers.hashchange();
  out.nodes = text();
  location.hash = "#tab=stats&ld_broker=home&ld_client=c-1";
  handlers.hashchange();
  out.stats = text();
"##;
    let out = nav(scenario, "the_menu_button_counts_the_filters_and_opens");
    assert_eq!(out["initial"], "Filters", "{out}");
    assert_eq!(out["two"], "Filters (2)", "{out}");
    assert_eq!(out["opened"], serde_json::json!([true, "true"]), "{out}");
    assert_eq!(out["closed"], serde_json::json!([false, "false"]), "{out}");
    assert_eq!(out["nodes"], "Filters (1)", "{out}");
    assert_eq!(out["stats"], "Filters (2)", "{out}");
}

#[test]
fn the_sort_menu_sorts_like_a_header() {
    let scenario = r##"
  var ids = function () { return $("queue-body").children.map(function (r) { return r.attrs["data-job"]; }); };
  var options = function () { return $("sort-col").children.map(function (o) { return o.attrs.value; }); };
  var head = document.querySelectorAll("th[data-sort]").filter(function (th) { return th.dataset.sort === "project"; })[0];
  head.fire("click");
  out.header = ids();
  out.headerHash = location.hash;
  toQueue();
  out.unsorted = { rows: ids(), col: $("sort-col").value, locked: $("sort-dir").disabled };
  out.queueOptions = options();
  $("sort-col").value = "project"; $("sort-col").fire("change");
  out.picked = { rows: ids(), hash: location.hash, col: $("sort-col").value, locked: $("sort-dir").disabled };
  $("sort-dir").fire("click");
  out.flipped = location.hash;
  location.hash = "#tab=history";
  handlers.hashchange();
  out.history = { col: $("sort-col").value, locked: $("sort-dir").disabled, options: options() };
  $("sort-dir").fire("click");
  out.historyFlipped = location.hash;
  location.hash = "#tab=stats";
  handlers.hashchange();
  out.statsHidden = $("sort-bar").hidden;
  toNodes();
  out.graphHidden = $("sort-bar").hidden;
  find($("tab-nodes"), function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; })[0].fire("click");
  var rows = function () { return find($("tab-nodes"), function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0; }).map(function (n) { return n.children[0].text(); }); };
  out.table = { hidden: $("sort-bar").hidden, col: $("sort-col").value, options: options(), rows: rows() };
  $("sort-dir").fire("click");
  out.tableDown = rows();
  $("sort-col").value = "kind"; $("sort-col").fire("change");
  out.byKind = find($("tab-nodes"), function (n) { return n.tagName === "TH" && n.className === "asc"; }).map(function (n) { return n.textContent; });
"##;
    let out = nav(scenario, "the_sort_menu_sorts_like_a_header");
    assert_eq!(out["picked"]["rows"], out["header"], "{out}");
    assert_eq!(out["picked"]["hash"], out["headerHash"], "{out}");
    assert_ne!(out["unsorted"]["rows"], out["header"], "{out}");
    assert_eq!(out["unsorted"]["col"], "", "{out}");
    assert_eq!(out["unsorted"]["locked"], true, "{out}");
    assert_eq!(out["picked"]["col"], "project", "{out}");
    assert_eq!(out["picked"]["locked"], false, "{out}");
    let hash = out["picked"]["hash"].as_str().unwrap();
    assert!(hash.contains("sort=project"), "{out}");
    let flipped = out["flipped"].as_str().unwrap();
    assert!(flipped.contains("sort=-project"), "{out}");
    assert_eq!(out["queueOptions"][0], "", "{out}");
    assert_eq!(out["queueOptions"][1], "position", "{out}");
    assert_eq!(out["history"]["col"], "finished", "{out}");
    assert_eq!(out["history"]["locked"], false, "{out}");
    assert_eq!(out["history"]["options"][1], "job", "{out}");
    let history = out["historyFlipped"].as_str().unwrap();
    assert!(
        history.contains("sort=finished") && !history.contains("sort=-finished"),
        "{out}"
    );
    assert_eq!(out["statsHidden"], true, "{out}");
    assert_eq!(out["graphHidden"], true, "{out}");
    assert_eq!(out["table"]["hidden"], false, "{out}");
    assert_eq!(out["table"]["col"], "name", "{out}");
    assert_eq!(out["table"]["options"][0], "name", "{out}");
    let up = out["table"]["rows"].as_array().unwrap();
    let mut down = out["tableDown"].as_array().unwrap().clone();
    down.reverse();
    assert_eq!(up, &down, "{out}");
    assert_eq!(out["byKind"], serde_json::json!(["Kind"]), "{out}");
}

const MENU: &str = r##"
  var body = function () { return document.body.className.split(" ").indexOf("menu-open") >= 0; };
  var open = function () { $("menu-toggle").fire("click"); };
  var filtersIn = function (id) { return find($(id), function (n) { return (n.className || "").indexOf("node-filters") >= 0; }).length; };
  var placed = function () { return { menu: filtersIn("menu-nodes"), tab: filtersIn("tab-nodes") }; };
"##;

#[test]
fn the_phone_menu_closes_on_its_button_outside_tap_and_escape() {
    let scenario = format!(
        r##"{MENU}
  open(); out.opened = body();
  $("menu").listeners.click[0]({{ target: $("filters") }});
  out.inside = body();
  $("menu").fire("click");
  out.outside = body();
  open(); $("menu-close").fire("click");
  out.button = body();
  open(); handlers["doc:keydown"]({{ key: "Escape", target: {{ tagName: "INPUT", blur: function () {{}} }} }});
  out.escape = body();
  open(); narrow.matches = false; narrow.listeners.forEach(function (f) {{ f(narrow); }});
  out.widened = body();
  handlers["doc:keydown"]({{ key: "/", target: {{ tagName: "BODY" }}, preventDefault: function () {{}} }});
  out.slashOnDesktop = body();
"##
    );
    let out = nav(&scenario, "the_phone_menu_closes");
    assert_eq!(out["opened"], true, "{out}");
    assert_eq!(out["inside"], true, "{out}");
    for closed in ["outside", "button", "escape", "widened", "slashOnDesktop"] {
        assert_eq!(out[closed], false, "{closed}: {out}");
    }
}

#[test]
fn the_controls_of_the_current_tab_are_in_the_phone_menu() {
    let scenario = format!(
        r##"{MENU}
  out.queue = $("ld-controls").hidden;
  toNodes();
  out.closed = placed();
  open();
  out.opened = placed();
  var select = find($("menu-nodes"), function (n) {{ return n.tagName === "SELECT" && n.attrs["aria-label"] === "State"; }})[0];
  select.value = "busy"; select.fire("change");
  out.changed = placed();
  $("menu-close").fire("click");
  out.shut = placed();
  open();
  toQueue();
  out.left = placed();
  location.hash = "#tab=stats"; handlers.hashchange();
  out.stats = $("ld-controls").hidden;
"##
    );
    let out = nav(&scenario, "the_controls_of_the_current_tab");
    let inline = serde_json::json!({"menu": 0, "tab": 1});
    let popped = serde_json::json!({"menu": 1, "tab": 0});
    assert_eq!(out["closed"], inline, "{out}");
    assert_eq!(out["opened"], popped, "{out}");
    assert_eq!(out["changed"], popped, "{out}");
    assert_eq!(out["shut"], inline, "{out}");
    assert_eq!(out["left"]["menu"], 0, "{out}");
    assert_eq!(out["queue"], true, "{out}");
    assert_eq!(out["stats"], false, "{out}");
}

fn moved_snapshot() -> Value {
    let mut v: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    let base = v["jobs"].as_array().unwrap().last().unwrap().clone();
    let run = |broker: &str, state: &str, reason: Option<&str>, finished: u64| {
        let mut j = base.clone();
        j["broker"] = broker.into();
        let s = &mut j["detail"]["summary"];
        s["job"] = "m1".into();
        s["state"] = state.into();
        s["reason"] = reason.map_or(Value::Null, Value::from);
        s["runner"] = Value::Null;
        s["finished_at"] = finished.into();
        j
    };
    let mut moved = run("home", "cancelled", Some("moved"), 1_700_000_100_000);
    moved["detail"]["cancelled_by"] = "broker".into();
    moved["ending"] = "moved: not cancelled".into();
    let mut gone = run("vps", "cancelled", Some("sender_gone"), 1_700_000_200_000);
    gone["detail"]["cancelled_by"] = "agent-1".into();
    gone["ending"] = "cancelled by the hub: the words of the model (sender_gone)".into();
    gone["moved_from"] = serde_json::json!(["home", "office"]);
    v["jobs"] = vec![moved, gone].into();
    v
}

const FIELDS: &str = r##"
  var fields = function () {
    var kids = $("card-fields").children, got = {};
    for (var i = 0; i + 1 < kids.length; i += 2) got[kids[i].textContent] = kids[i + 1].text();
    return got;
  };
  var toHistory = function () { location.hash = "#tab=history"; handlers.hashchange(); };
"##;

#[test]
fn a_click_opens_the_record_of_its_row_and_the_card_says_who_and_why_in_words() {
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &moved_snapshot().to_string(),
        &format!(
            r#"{NAV}{FIELDS}
  sources[0].onopen(); await tick();
  toHistory();
  var state = function (tr) {{ return tr.children.filter(function (c) {{ return c.attrs["data-col"] === "state"; }})[0]; }};
  out.states = $("history-body").children.map(function (tr) {{ return state(tr).textContent; }});
  out.classes = $("history-body").children.map(function (tr) {{ return state(tr).className; }});
  $("history-body").children[1].fire("click"); await tick();
  out.moved = {{ title: $("card-title").textContent, fields: fields() }};
  sources[0].onopen(); await tick();
  out.refreshed = $("card-title").textContent;
  $("history-body").children[0].fire("click"); await tick();
  out.gone = {{ title: $("card-title").textContent, fields: fields() }};
  out.marks = $("history-body").children.map(function (tr) {{ return tr.classList.contains("sel"); }});
"#
        ),
        "moved_card",
    );
    assert_eq!(out["states"], serde_json::json!(["cancelled", "moved"]));
    assert_eq!(out["classes"][1], "state-moved", "{out}");
    assert_eq!(out["moved"]["title"], "m1 · moved", "{out}");
    assert_eq!(out["refreshed"], "m1 · moved", "{out}");
    let moved = &out["moved"]["fields"];
    assert_eq!(moved["Broker"], "home", "{out}");
    assert_eq!(moved["Outcome"], "moved: not cancelled", "{out}");
    assert_eq!(moved["Moved"], "home → vps", "{out}");
    let gone = &out["gone"]["fields"];
    assert_eq!(out["gone"]["title"], "m1 · cancelled", "{out}");
    assert_eq!(
        gone["Outcome"],
        "cancelled by the hub: the words of the model (sender_gone)"
    );
    assert_eq!(gone["Moved"], "home → office → vps", "{out}");
    for card in [moved, gone] {
        assert!(card["Cancelled by"].is_null(), "{out}");
        assert!(card["Reason"].is_null(), "{out}");
    }
    assert_eq!(out["marks"], serde_json::json!([true, false]), "{out}");
}

#[test]
fn a_saved_page_does_not_filter_a_moved_order_as_cancelled() {
    let out = run_snapshot(
        "{ live: false, logs: {} }",
        &moved_snapshot().to_string(),
        r##"
  var by = function (result) { location.hash = "#tab=history&result=" + result; handlers.hashchange(); return $("history-body").children.length; };
  out.moved = by("moved");
  out.cancelled = by("cancelled");
  out.failed = by("failed");
"##,
        "moved_filter",
    );
    assert_eq!(
        out,
        serde_json::json!({"moved": 1, "cancelled": 1, "failed": 0})
    );
}

#[test]
fn the_card_asks_for_the_whole_way_of_the_order() {
    let mut first = moved_snapshot();
    first["jobs"][1]["moved_from"] = Value::Null;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &format!(
            r#"{NAV}{FIELDS}
  routes["/api/moves/"] = {{ body: {{ moved_from: ["office", "home"] }} }};
  sources[0].onopen(); await tick();
  toHistory();
  $("history-body").children[0].fire("click"); await tick();
  sources[0].onopen(); await tick();
  out.path = fields().Moved;
  out.asked = fetches.filter(function (u) {{ return u.indexOf("/api/moves/") === 0; }});
"#
        ),
        "moves_asked",
    );
    assert_eq!(out["path"], "office → home → vps", "{out}");
    assert_eq!(
        out["asked"],
        serde_json::json!(["/api/moves/m1?client=alex%40laptop"]),
        "a refresh does not ask again: {out}"
    );
}

#[test]
fn an_open_card_of_a_waiting_order_follows_it_to_the_broker_it_moved_to() {
    let first: Value = serde_json::from_str(&cards_snapshot()).unwrap();
    let mut next = first.clone();
    let mut moved = first["jobs"].as_array().unwrap().last().unwrap().clone();
    moved["broker"] = "home".into();
    let s = &mut moved["detail"]["summary"];
    s["job"] = "j-queued".into();
    s["state"] = "cancelled".into();
    s["reason"] = "moved".into();
    let mut live = first["jobs"][1].clone();
    live["broker"] = "vps".into();
    let jobs = next["jobs"].as_array_mut().unwrap();
    jobs.remove(1);
    jobs.insert(0, moved);
    jobs.push(live);
    let out = nav(
        &format!(
            r#"{FIELDS}
  var row = $("queue-body").children.filter(function (r) {{ return r.attrs["data-job"] === "j-queued"; }})[0];
  row.fire("click"); await tick();
  out.before = fields().Broker;
  nextData = {next}; sources[0].onopen(); await tick();
  out.after = fields().Broker;
  out.title = $("card-title").textContent;
  out.follow = !$("log-follow").disabled;
"#
        ),
        "follows_the_move",
    );
    assert_eq!(out["before"], "home", "{out}");
    assert_eq!(out["after"], "vps", "{out}");
    assert_eq!(out["title"], "j-queued · queued", "{out}");
    assert_eq!(out["follow"], true, "{out}");
}

#[test]
fn history_names_the_brokers_that_did_not_answer() {
    let mut with = moved_snapshot();
    with["history_silent"] = serde_json::json!([{"broker": "office", "note": "no answer in 3 s"}]);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &with.to_string(),
        &format!(
            r#"{FIELDS}
  toHistory();
  var note = function () {{ return {{ text: $("f-wait").textContent, title: $("f-wait").title }}; }};
  out.silent = note();
  nextData = {}; sources[0].onopen(); await tick();
  out.all = note();
"#,
            moved_snapshot()
        ),
        "silent_brokers",
    );
    assert_eq!(out["silent"]["text"], "no answer: office", "{out}");
    let text = out["silent"]["title"].as_str().unwrap();
    assert!(
        text.contains("office") && text.contains("no answer in 3 s"),
        "{text}"
    );
    assert_eq!(out["all"], serde_json::json!({"text": "", "title": ""}));
}

#[test]
fn a_page_beyond_the_end_steps_back_to_the_last_one() {
    let mut first = moved_snapshot();
    first["history_page"] = serde_json::json!({"offset": 0, "limit": 20, "total": 41});
    let mut beyond = first.clone();
    beyond["jobs"] = Value::Array(Vec::new());
    beyond["history_page"] = serde_json::json!({"offset": 40, "limit": 20, "total": 39});
    let scenario = format!(
        r##"{ONLY_ASKED_REFRESHES}
  location.hash = "#tab=history"; handlers.hashchange();
  sources[0].onopen(); await tick();
  $("hp-next").fire("click"); await tick();
  nextData = {beyond};
  $("hp-next").fire("click"); await tick();
  out.pages = urls.filter(function (u) {{ return u.indexOf("/api/snapshot") === 0; }}).slice(-2);
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &scenario,
        "beyond_the_end",
    );
    assert_eq!(
        out["pages"],
        serde_json::json!([
            "/api/snapshot?history_offset=40&history_limit=20",
            "/api/snapshot?history_offset=20&history_limit=20"
        ]),
        "{out}"
    );
}

const ONLY_ASKED_REFRESHES: &str = r##"
  var later = globalThis.setTimeout;
  globalThis.setTimeout = function (f, ms) { return ms >= 300 ? 0 : later(f, ms); };
"##;

#[test]
fn a_failed_request_for_the_way_of_an_order_is_made_again() {
    let mut first = moved_snapshot();
    first["jobs"][1]["moved_from"] = Value::Null;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &format!(
            r#"{NAV}{FIELDS}{ONLY_ASKED_REFRESHES}
  var asked = function () {{ return fetches.filter(function (u) {{ return u.indexOf("/api/moves/") === 0; }}).length; }};
  routes["/api/moves/"] = {{ ok: false, body: null }};
  sources[0].onopen(); await tick();
  toHistory();
  $("history-body").children[0].fire("click"); await tick();
  out.failed = {{ asked: asked(), path: fields().Moved || null }};
  routes["/api/moves/"] = {{ body: {{ moved_from: ["office", "home"] }} }};
  sources[0].onopen(); await tick();
  out.again = {{ asked: asked(), path: fields().Moved }};
  sources[0].onopen(); await tick();
  out.settled = asked();
"#
        ),
        "moves_retried",
    );
    assert_eq!(
        out["failed"],
        serde_json::json!({"asked": 1, "path": null}),
        "{out}"
    );
    assert_eq!(
        out["again"],
        serde_json::json!({"asked": 2, "path": "office → home → vps"}),
        "{out}"
    );
    assert_eq!(out["settled"], 2, "{out}");
}

#[test]
fn the_way_of_an_order_is_asked_again_when_its_moves_change() {
    let mut first = moved_snapshot();
    first["jobs"][1]["moved_from"] = serde_json::json!(["home"]);
    let mut next = first.clone();
    next["jobs"][1]["moved_from"] = serde_json::json!(["home", "office"]);
    let mut silent = next.clone();
    silent["history_silent"] = serde_json::json!([{"broker": "lab", "note": "no connection"}]);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &format!(
            r#"{NAV}{FIELDS}{ONLY_ASKED_REFRESHES}
  var asked = function () {{ return fetches.filter(function (u) {{ return u.indexOf("/api/moves/") === 0; }}).length; }};
  routes["/api/moves/"] = {{ body: {{ moved_from: ["home"] }} }};
  sources[0].onopen(); await tick();
  toHistory();
  $("history-body").children[0].fire("click"); await tick();
  out.first = [asked(), fields().Moved];
  routes["/api/moves/"] = {{ body: {{ moved_from: ["lab", "home", "office"] }} }};
  nextData = {next}; sources[0].onopen(); await tick();
  out.moved = [asked(), fields().Moved];
  nextData = {silent}; sources[0].onopen(); await tick();
  out.silent = asked();
"#
        ),
        "moves_refreshed",
    );
    assert_eq!(out["first"], serde_json::json!([1, "home → vps"]), "{out}");
    assert_eq!(
        out["moved"],
        serde_json::json!([2, "lab → home → office → vps"]),
        "{out}"
    );
    assert_eq!(
        out["silent"], 3,
        "a broker that stops or starts answering: {out}"
    );
}

#[test]
fn an_approximate_total_is_shown_as_an_upper_bound() {
    let mut v = moved_snapshot();
    v["history_page"] =
        serde_json::json!({"offset": 0, "limit": 20, "total": 41, "approximate": true});
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        r##"
  location.hash = "#tab=history"; handlers.hashchange();
  out.text = $("hp-text").textContent;
"##,
        "approximate_total",
    );
    assert_eq!(
        out["text"], "shown 2 of at most 41 runs, page 1 of at most 3",
        "{out}"
    );
}

#[test]
fn a_partial_way_of_an_order_is_shown_and_asked_again() {
    let mut first = moved_snapshot();
    first["jobs"][1]["moved_from"] = Value::Null;
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &format!(
            r#"{NAV}{FIELDS}{ONLY_ASKED_REFRESHES}
  var asked = function () {{ return fetches.filter(function (u) {{ return u.indexOf("/api/moves/") === 0; }}).length; }};
  routes["/api/moves/"] = {{ body: {{ moved_from: ["home"], partial: true }} }};
  sources[0].onopen(); await tick();
  toHistory();
  $("history-body").children[0].fire("click"); await tick(); await tick();
  out.partial = [asked(), fields().Moved];
  routes["/api/moves/"] = {{ body: {{ moved_from: [], partial: true }} }};
  sources[0].onopen(); await tick();
  out.worse = [asked(), fields().Moved];
  routes["/api/moves/"] = {{ body: {{ moved_from: ["office", "home"] }} }};
  sources[0].onopen(); await tick();
  out.whole = [asked(), fields().Moved];
  sources[0].onopen(); await tick();
  out.settled = asked();
"#
        ),
        "moves_partial",
    );
    assert_eq!(
        out["partial"],
        serde_json::json!([1, "home → vps"]),
        "asked once per refresh: {out}"
    );
    assert_eq!(
        out["worse"],
        serde_json::json!([2, "home → vps"]),
        "a known move is not lost: {out}"
    );
    assert_eq!(
        out["whole"],
        serde_json::json!([3, "office → home → vps"]),
        "{out}"
    );
    assert_eq!(out["settled"], 3, "{out}");
}

fn searched_history(ids: &[(&str, &str)], total: u64) -> Value {
    let mut v = moved_snapshot();
    let base = v["jobs"][1].clone();
    let rows = ids.iter().map(|(id, project)| {
        let mut j = base.clone();
        j["detail"]["summary"]["job"] = (*id).into();
        j["detail"]["summary"]["project"] = (*project).into();
        j
    });
    v["jobs"] = rows.collect::<Vec<Value>>().into();
    v["history_page"] = serde_json::json!({"offset": 0, "limit": 20, "total": total});
    v
}

const ASKED: &str = r##"
  var asked = [];
  globalThis.fetch = function (u) {
    return new Promise(function (done, fail) {
      if (String(u).indexOf("/api/snapshot") === 0) asked.push({ url: String(u), fail: fail, answer: function (d) { done({ ok: true, json: function () { return Promise.resolve(d); } }); } });
    });
  };
  var pager = function () { return { text: $("hp-text").textContent, prev: $("hp-prev").disabled, next: $("hp-next").disabled, rows: jobs("history-body") }; };
"##;

#[test]
fn a_history_search_hides_other_rows_at_once_and_shows_that_it_runs() {
    let first = searched_history(&[("a1", "alpha"), ("b1", "beta")], 250);
    let found = searched_history(&[("a1", "alpha"), ("a9", "alpha")], 2);
    let scenario = format!(
        r##"{LATER}{ASKED}{FIELDS}
  toHistory(); later = [];
  sources[0].onopen(); asked[0].answer({first}); await tick();
  out.all = pager();
  set("f-project", "alpha");
  out.typed = pager();
  await run_later();
  out.sent = pager();
  asked[1].answer({found}); await tick();
  out.found = pager();
  set("f-project", "beta"); await run_later();
  asked[2].fail(new Error("gone")); await tick();
  out.failed = pager();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &scenario,
        "a_history_search_shows_that_it_runs",
    );
    assert_eq!(out["all"]["text"], "shown 2 of 250 runs, page 1 of 13");
    assert_eq!(out["all"]["next"], false, "{out}");
    for step in ["typed", "sent"] {
        assert_eq!(out[step]["rows"], serde_json::json!(["a1"]), "{out}");
        let text = out[step]["text"].as_str().unwrap();
        assert!(text.starts_with("searching…"), "{text}");
        assert_eq!(out[step]["next"], true, "no paging of the old list: {out}");
    }
    assert_eq!(out["found"]["rows"], serde_json::json!(["a9", "a1"]));
    assert_eq!(out["found"]["text"], "shown 2 of 2 runs, page 1 of 1");
    let failed = out["failed"]["text"].as_str().unwrap();
    assert!(
        failed.contains("failed") && !failed.contains("searching"),
        "{failed}"
    );
    assert_eq!(out["failed"]["rows"], serde_json::json!([]), "{out}");
}

#[test]
fn the_page_tells_a_broker_it_waits_for_from_one_that_gave_no_answer() {
    let mut v = moved_snapshot();
    v["history_page"] = serde_json::json!({"offset": 0, "limit": 20, "total": 1, "partial": true});
    v["queue_count"] = serde_json::json!({"shown": 3, "total": 9});
    let silent = serde_json::json!([
        {"broker": "office", "note": "still waiting for its answer", "pending": true},
        {"broker": "vps", "note": "broker vps did not answer"}
    ]);
    v["history_silent"] = silent.clone();
    v["queue_silent"] = silent;
    let mut beyond = v.clone();
    beyond["history_page"] =
        serde_json::json!({"offset": 40, "limit": 20, "total": 1, "partial": true});
    let scenario = format!(
        r##"{NAV}{FIELDS}{ONLY_ASKED_REFRESHES}
  var mark = function () {{ return ["f-wait", "head-wait"].map(function (id) {{ return [$(id).textContent, $(id).title]; }}); }};
  out.cut = $("queue-note").textContent;
  out.queue = mark();
  toHistory();
  out.history = mark();
  out.pager = $("hp-text").textContent;
  nextData = {beyond};
  sources[0].onopen(); await tick();
  out.asked = urls.filter(function (u) {{ return u.indexOf("/api/snapshot") === 0; }}).length;
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_broker_waited_for_and_one_without_an_answer",
    );
    for (tab, what) in [("queue", "orders"), ("history", "runs")] {
        for mark in out[tab].as_array().unwrap() {
            assert_eq!(mark[0], "waiting: office · no answer: vps", "{out}");
            assert_eq!(
                mark[1],
                format!(
                    "still waiting for the answer of office; its {what} are added when it comes \
                     · {what} may be missing or out of date, no answer from: vps (broker vps did \
                     not answer)"
                ),
                "{out}"
            );
        }
    }
    assert_eq!(out["cut"], cut(9), "{out}");
    assert_eq!(
        out["pager"], "shown 2 of 1 runs, page 1 of 1 (incomplete: not every broker answered)",
        "{out}"
    );
    assert_eq!(
        out["asked"], 1,
        "a list that is not complete yet does not step back: {out}"
    );
}

#[test]
fn several_awaited_brokers_are_named_in_the_plural_and_the_mark_goes_with_the_last_one() {
    let mut v = moved_snapshot();
    let answered = v.clone();
    v["queue_silent"] = serde_json::json!([
        {"broker": "vps", "note": "still waiting for its answer", "pending": true},
        {"broker": "vps2", "note": "still waiting for its answer", "pending": true}
    ]);
    let scenario = format!(
        r##"{NAV}{ONLY_ASKED_REFRESHES}
  var mark = function () {{ return [$("f-wait").textContent, $("f-wait").title, $("f-wait").hidden, $("head-wait").textContent]; }};
  out.both = mark();
  toNodes();
  out.nodes = $("head-wait").textContent;
  location.hash = "#tab=queue"; handlers.hashchange();
  nextData = {answered};
  sources[0].onopen(); await tick();
  out.none = mark();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "several_awaited_brokers",
    );
    assert_eq!(
        out["both"],
        serde_json::json!([
            "waiting: vps, vps2",
            "still waiting for the answers of vps, vps2; their orders are added when they come",
            false,
            "waiting: vps, vps2"
        ])
    );
    assert_eq!(out["nodes"], "", "the machines carry notes of their own");
    assert_eq!(out["none"], serde_json::json!(["", "", false, ""]));
}

#[test]
fn a_tap_on_the_mark_opens_its_whole_text_over_the_page_and_another_closes_it() {
    let mut v = moved_snapshot();
    let answered = v.clone();
    v["queue_silent"] = serde_json::json!([
        {"broker": "vps", "note": "still waiting for its answer", "pending": true},
        {"broker": "vps2", "note": "still waiting for its answer", "pending": true}
    ]);
    let scenario = format!(
        r##"{ONLY_ASKED_REFRESHES}
  var open = function () {{ return ["head-wait", "f-wait"].map(function (id) {{ return $(id).classList.contains("open"); }}); }};
  var key = function (k) {{ ($("head-wait").listeners.keydown || []).forEach(function (f) {{ f({{ key: k, preventDefault: function () {{}} }}); }}); }};
  out.start = open();
  out.reach = $("head-wait").tabIndex;
  $("head-wait").fire("click");
  out.tapped = open();
  sources[0].onopen(); await tick();
  out.refreshed = open();
  $("head-wait").fire("click");
  out.again = open();
  key("Enter");
  out.enter = open();
  nextData = {answered};
  sources[0].onopen(); await tick();
  out.gone = open();
  out.unreach = $("head-wait").tabIndex;
  $("head-wait").fire("click");
  out.empty = open();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_tap_on_the_mark",
    );
    let both = |head: bool| serde_json::json!([head, false]);
    assert_eq!(out["start"], both(false), "{out}");
    assert_eq!(out["reach"], 0, "{out}");
    assert_eq!(out["tapped"], both(true), "{out}");
    assert_eq!(out["refreshed"], both(true), "{out}");
    assert_eq!(out["again"], both(false), "{out}");
    assert_eq!(out["enter"], both(true), "{out}");
    assert_eq!(out["gone"], both(false), "{out}");
    assert_eq!(out["unreach"], -1, "{out}");
    assert_eq!(out["empty"], both(false), "{out}");
    let css = include_str!("../src/page.css");
    let whole = css.lines().find(|l| l.starts_with(".await.open::after"));
    let whole = whole.expect("a rule for the open mark");
    for part in [
        "content: attr(title)",
        "position: fixed",
        "white-space: normal",
    ] {
        assert!(whole.contains(part), "{whole}");
    }
}

#[test]
fn nothing_that_comes_and_goes_stands_above_a_grid_and_old_rows_are_only_grey() {
    let html = include_str!("../src/page.html");
    for tab in ["queue", "history"] {
        let section = html
            .split_once(&format!("<section id=\"tab-{tab}\""))
            .and_then(|(_, rest)| rest.split_once("<table"))
            .unwrap()
            .0;
        assert!(!section.contains("class=\"note\""), "{section}");
        assert!(!section.contains(" hidden></p>"), "{section}");
    }
    let filters = html
        .split_once("<section class=\"filters")
        .and_then(|(_, rest)| rest.split_once("</section>"))
        .unwrap()
        .0;
    let last = filters.trim_end().lines().last().unwrap();
    assert!(last.contains("id=\"f-wait\" class=\"await\""), "{last}");
    let css = include_str!("../src/page.css");
    let rule = |of: &str| {
        let found = css.lines().find(|l| l.trim_start().starts_with(of));
        found.unwrap_or_else(|| panic!("no rule {of}"))
    };
    assert!(rule(".await {").contains("flex: 1 1 12em; min-width: 0"));
    let stale = rule("tr.stale");
    assert!(stale.contains("opacity"), "{stale}");
    let italic = css.lines().filter(|l| l.contains("italic"));
    for line in italic {
        assert!(line.starts_with("tr.slot:not(.stale)"), "{line}");
    }
}

#[test]
fn a_machine_whose_answer_is_awaited_is_not_drawn_as_unreachable() {
    let mut v: Value = serde_json::from_str(&nodes_snapshot()).unwrap();
    v["brokers"] = serde_json::json!([
        {"name": "home", "zone": "local", "available": true, "outbox": 0},
        {"name": "vps", "zone": "remote", "available": true, "outbox": 0}
    ]);
    v["runners"][0]["stale"] = true.into();
    v["runners"][0]["pending"] = true.into();
    v["runners"][0]["note"] = "still waiting for its answer".into();
    v["runners"].as_array_mut().unwrap().push(serde_json::json!({
        "broker": "vps", "stale": true, "pending": true, "note": "still waiting for its answer",
        "pool": {"used_mem_mb": 0, "total_mem_mb": 0, "used_cpu": 0, "total_cpu": 0}, "runners": []
    }));
    v["jobs"][0]["stale"] = true.into();
    let scenario = format!(
        r##"{NAV}
  out.row = $("queue-body").children[0].title;
  toNodes();
  var machine = function (name) {{
    var n = find($("tab-nodes"), function (n) {{ return n.attrs && n.attrs["data-node"] === name; }})[0];
    return {{ cls: n.className, text: n.text() }};
  }};
  out.home = machine("home");
  out.vps = machine("vps");
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &scenario,
        "a_machine_whose_answer_is_awaited",
    );
    let row = out["row"].as_str().unwrap();
    assert!(row.contains("has not answered yet"), "{row}");
    assert!(!row.contains("unreachable"), "{row}");
    for name in ["home", "vps"] {
        assert_eq!(out[name]["cls"], "node", "{out}");
        let text = out[name]["text"].as_str().unwrap();
        assert!(text.contains("still waiting for its answer"), "{text}");
    }
    let vps = out["vps"]["text"].as_str().unwrap();
    assert!(vps.contains("pool unknown"), "{vps}");
    assert!(vps.contains("queue unknown"), "{vps}");
}

#[test]
fn reset_clears_the_filters_of_queue_and_history_together_and_keeps_the_sorting() {
    let first = searched_history(&[("a1", "alpha"), ("b1", "beta")], 2);
    let scenario = format!(
        r##"{LATER}{FIELDS}
  var kept = {{}};
  globalThis.localStorage.setItem = function (k, v) {{ kept[k] = v; }};
  var state = function () {{ return {{ off: $("f-reset").disabled, menu: $("menu-toggle").textContent, hash: location.hash }}; }};
  toHistory(); later = [];
  out.start = state();
  document.querySelectorAll("th[data-sort]")[0].fire("click");
  set("f-text", "a"); set("f-period", "3600"); set("f-result", "failed"); set("f-broker", "home");
  await run_later();
  $("hp-next").fire("click"); await tick();
  out.filtered = state();
  $("f-reset").fire("click"); await tick();
  out.reset = state();
  out.fields = ["text", "period", "result", "broker"].map(function (k) {{ return $("f-" + k).value; }}).join("");
  out.asked = urls[urls.length - 1];
  out.kept = JSON.parse(kept["lr.filters"]);
  location.hash = "#tab=queue"; handlers.hashchange();
  set("f-label", "x");
  out.queue = $("f-reset").disabled;
  $("f-reset").fire("click");
  out.queueReset = state();
"##
    );
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &first.to_string(),
        &scenario,
        "reset_of_queue_and_history",
    );
    assert_eq!(out["start"]["off"], true, "nothing is filtered: {out}");
    assert_eq!(out["filtered"]["off"], false, "{out}");
    assert_eq!(out["filtered"]["menu"], "Filters (4)", "{out}");
    assert_eq!(out["reset"]["off"], true, "{out}");
    assert_eq!(out["reset"]["menu"], "Filters", "{out}");
    assert_eq!(out["reset"]["hash"], "#tab=history&sort=project", "{out}");
    assert_eq!(out["fields"], "", "{out}");
    assert_eq!(
        out["asked"], "/api/snapshot?history_offset=0&history_limit=20",
        "{out}"
    );
    assert!(
        out["kept"].as_object().unwrap().values().all(|v| v == ""),
        "{out}"
    );
    assert_eq!(out["queue"], false, "{out}");
    assert_eq!(out["queueReset"]["off"], true, "{out}");
}

#[test]
fn a_result_filter_of_the_history_can_be_reset_from_the_queue() {
    let scenario = r##"
  location.hash = "#tab=queue&result=failed"; handlers.hashchange();
  out.filtered = [$("f-reset").disabled, $("menu-toggle").textContent];
  $("f-reset").fire("click");
  out.reset = [$("f-reset").disabled, $("menu-toggle").textContent, $("f-result").value];
"##;
    let out = nav(scenario, "a_result_filter_reset_from_the_queue");
    assert_eq!(out["filtered"], serde_json::json!([false, "Filters (1)"]));
    assert_eq!(out["reset"], serde_json::json!([true, "Filters", ""]));
}

#[test]
fn older_rows_of_a_silent_broker_are_told_apart_from_the_counted_ones() {
    let mut v = searched_history(&[("a1", "alpha"), ("b1", "beta"), ("c1", "beta")], 2);
    v["jobs"][2]["stale"] = true.into();
    v["history_page"]["partial"] = true.into();
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        &format!("{FIELDS}\n  toHistory();\n  out.pager = $(\"hp-text\").textContent;"),
        "older_rows_are_told_apart",
    );
    assert_eq!(
        out["pager"],
        "shown 2 of 2 runs, page 1 of 1, and 1 from an older answer (incomplete: not every broker answered)",
        "{out}"
    );
}

const VERDICTS_LATER: &str = r##"
  var update = function (broker) { sources[0].listeners.update({ data: JSON.stringify({ broker: broker, event: { type: "unknown" } }) }); };
  var home = { broker: "home", runner: "box-1", fits: true, state: "online" }, office = { broker: "office", runner: "mac-1", fits: false, reasons: ["busy"], state: "online" };
  var told = function (body) { routes["/api/explain/"] = { body: body }; };
  var shown = function () { return { text: $("card-runners").text(), mark: (find($("card-runners"), function (n) { return n.className === "await"; })[0] || { title: $("card-runners").text() }).title, rows: verdicts().length, asks: explains().length }; };
  var open = async function (i) { $("queue-body").children[i].fire("click"); await tick(); $("card-tab-runners").fire("click"); await tick(); };
"##;

#[test]
fn the_verdicts_of_an_awaited_broker_are_added_when_it_answers() {
    let scenario = format!(
        r##"{ONLY_ASKED_REFRESHES}{VERDICTS_LATER}
  told({{ fits: [home], pending: ["office"] }});
  await open(0);
  out.waiting = shown();
  update("home"); await tick();
  out.other = shown();
  told({{ fits: null }}); routes["/api/explain/"].ok = false;
  update("office"); await tick();
  out.failed = shown();
  told({{ fits: [home, office] }});
  update("office"); await tick();
  out.full = shown();
  update("office"); await tick();
  out.settled = shown();
"##
    );
    let out = nav(&scenario, "the_verdicts_of_an_awaited_broker");
    let waits = "still waiting for the answer of office";
    for (step, rows, asks, awaited) in [
        ("waiting", 1, 1, true),
        ("other", 1, 1, true),
        ("failed", 1, 2, true),
        ("full", 2, 3, false),
        ("settled", 2, 3, false),
    ] {
        let got = &out[step];
        assert_eq!(got["rows"], rows, "{step}: {out}");
        assert_eq!(got["asks"], asks, "{step}: {out}");
        let mark = got["mark"].as_str().unwrap();
        assert_eq!(mark.contains(waits), awaited, "{step}: {mark}");
        let text = got["text"].as_str().unwrap();
        assert!(!text.contains(waits), "no line above the verdicts: {text}");
    }
}

#[test]
fn verdicts_that_come_while_they_are_asked_for_or_another_card_is_open_are_not_missed() {
    let scenario = format!(
        r##"{ONLY_ASKED_REFRESHES}{VERDICTS_LATER}
  told({{ fits: null, pending: ["office"] }});
  $("queue-body").children[0].fire("click"); await tick();
  $("card-tab-runners").fire("click"); update("office"); await tick(); await tick();
  out.during = shown();
  $("card-tab-details").fire("click");
  told({{ fits: [home, office], unanswered: ["vps"] }});
  update("office"); await tick();
  out.hidden = explains().length;
  $("card-tab-runners").fire("click"); await tick();
  out.back = shown();
"##
    );
    let out = nav(&scenario, "verdicts_that_come_while_asked");
    assert_eq!(out["during"]["asks"], 2, "{out}");
    let during = out["during"]["text"].as_str().unwrap();
    assert!(
        during.contains("still waiting for the answer of office"),
        "{during}"
    );
    assert!(!during.contains("gives no runner verdicts"), "{during}");
    assert_eq!(out["hidden"], 2, "a hidden tab asks nothing: {out}");
    assert_eq!(out["back"]["asks"], 3, "{out}");
    assert_eq!(out["back"]["rows"], 2, "{out}");
    let back = out["back"]["mark"].as_str().unwrap();
    assert!(back.contains("no answer from: vps"), "{back}");
}

#[test]
fn reset_clears_the_filters_and_the_search_of_the_nodes_tab_also_in_the_menu() {
    let scenario = r##"
  var reset = function () { return find(document.body.className.indexOf("menu-open") >= 0 ? $("menu-nodes") : $("tab-nodes"), function (n) { return n.id === "node-reset" || n.attrs && n.attrs.id === "node-reset"; })[0]; };
  var search = function () { return find($("tab-nodes"), function (n) { return n.attrs && n.attrs.id === "node-search"; })[0]; };
  var off = function () { return !!reset().disabled; };
  location.hash = "#tab=nodes&n_zone=lan&n_state=online&n_broker=home";
  handlers.hashchange();
  out.filtered = [off(), $("menu-toggle").textContent];
  reset().fire("click");
  out.reset = [off(), $("menu-toggle").textContent, location.hash];
  search().value = "box"; search().fire("input");
  out.searched = off();
  $("menu-toggle").fire("click");
  out.menu = off();
  reset().fire("click");
  out.cleared = [off(), search().value];
"##;
    let out = nav(scenario, "reset_of_the_nodes_tab");
    let shown = |key: &str| out[key].clone();
    assert_eq!(shown("filtered"), serde_json::json!([false, "Filters (3)"]));
    assert_eq!(
        shown("reset"),
        serde_json::json!([true, "Filters", "#tab=nodes"])
    );
    assert_eq!(shown("searched"), false, "{out}");
    assert_eq!(shown("menu"), false, "the button is in the menu: {out}");
    assert_eq!(shown("cleared"), serde_json::json!([true, ""]));
}

#[test]
fn the_reset_buttons_are_inside_the_filter_menu_of_a_phone() {
    let page = include_str!("../src/page.html");
    let menu = page.find("id=\"menu\"").unwrap()..page.find("<main>").unwrap();
    for id in ["f-reset", "ld-reset"] {
        let at = page.find(&format!("id=\"{id}\"")).unwrap();
        assert!(menu.contains(&at), "{id}");
    }
}

const PROFILES: &str = r#"
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  var cell = function (value, repo, hub) { return { value: value, repo: repo, hub: hub }; };
  var profiles = function (name) {
    return {
      projects: [{ project: "o/r", root: "/r" }], project: "o/r", root: "/r", file: "r.toml", orphans: [], error: null,
      caption: "Profiles are read from the main folder: /r (worktrees are not shown)",
      forget: "Remove project o/r from the list of the hub?",
      rows: [{ name: name, runs: "3 steps", timeout_s: cell(600, 600, false), mem_mb: cell(8000, 4000, true),
        cpu: cell(2, 2, false), disk_mb: cell(null, null, false), zones: ["local", "lan"], tags: ["cargo"], error: null,
        args: [{ name: "ref", required: true, used: "always", default: null, pattern: "[0-9a-f]+", one_of: null, many: false },
          { name: "mode", required: false, used: "always", default: "debug", pattern: null, one_of: ["debug", "release"], many: true }],
        description: [{ label: "Project", value: "o/r", tone: "plain" }],
        requested: [{ label: "timeout_s", value: "600 (repository)", tone: "plain" }, { label: "mem_mb", value: "8000 (hub; repository: 4000)", tone: "plain" }],
        commands: [
          { variant: "common", zones: ["local"], platforms: [], platforms_except: [], conditions: [], steps: [{ name: "ref", command: "git fetch" }, { name: "build", command: long }] },
          { variant: "zone lan", zones: ["lan"], platforms: [], platforms_except: ["windows"], conditions: [], steps: [{ name: "build", command: "make" }] },
          { variant: "variant win", zones: ["lan"], platforms: ["windows"], platforms_except: [], conditions: ["tags gpu"], steps: [{ name: "build", command: "nmake" }] },
          { variant: "variant gone", zones: [], platforms: [], platforms_except: [], conditions: [], steps: [{ name: "build", command: "never" }] }
        ] }]
    };
  };
  var long = "cargo build " + new Array(60).join("--flag ");
  routes["/api/profiles/fits"] = { body: { fits: [
    { broker: "home", runner: "local:box-1", fits: true, state: "online" },
    { broker: "home", runner: "local:box-2", fits: false, reasons: ["needs 8000 MB, the runner has 4096"], state: "offline" }] } };
  var fitUrls = function () { return urls.filter(function (u) { return u.indexOf("/api/profiles/fits") === 0; }); };
  var row = function (name, more) { return Object.assign(profiles(name).rows[0], more); };
  var names = function () { return $("pf-body").children.map(function (tr) { return tr.children[0].text(); }); };
  var filter = function (key, value) { $("pf-f-" + key).value = value; $("pf-f-" + key).fire("input"); };
  var openCard = function () { cells()[0].children[0].fire("click"); };
  var press = function (key) { handlers["doc:keydown"]({ key: key, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  var open = async function (name) {
    routes["/api/profiles"] = { body: profiles(name) };
    sources[0].onopen(); await tick();
    press("g"); press("p"); await tick();
  };
  var cells = function () { return $("pf-body").children[0].children; };
  var type = function (column, value, key) {
    cells()[column].fire("click");
    var input = cells()[column].children[0];
    input.value = value;
    input.fire("keydown", { key: key });
    return input.tagName;
  };
"#;

fn profiles(test: &str, scenario: &str) -> Value {
    run(&format!("{PROFILES}{scenario}"), test)
}

#[test]
fn profiles_tab_renders_hub_and_repo_values() {
    let out = profiles(
        "profiles_tab_renders_hub_and_repo_values",
        r#"
  await open("build");
  out.head = $("pf-head").children.map(function (th) { return th.textContent; });
  out.row = cells().map(function (td) { return td.text(); });
  out.asked = fitUrls().length;
"#,
    );
    assert_eq!(
        out["head"],
        serde_json::json!([
            "Profile",
            "mem_mb",
            "cpu",
            "timeout_s",
            "disk_mb",
            "Zones",
            "Tags"
        ])
    );
    assert_eq!(
        out["row"],
        serde_json::json!([
            "build",
            "8000 hub (4000) ×",
            "2",
            "600",
            "-",
            "local, lan",
            "cargo"
        ])
    );
    assert_eq!(out["asked"], 0, "the table asks no broker: {out}");
}

#[test]
fn a_broken_profile_says_why_in_the_table_and_in_the_card() {
    let out = profiles(
        "a_broken_profile_says_why_in_the_table_and_in_the_card",
        r#"
  routes["/api/profiles"] = { body: Object.assign(profiles("x"), { rows: [row("bad", { error: "timeout_s: required", zones: [], tags: [], args: [], description: [], requested: [], commands: [] })] }) };
  sources[0].onopen(); await tick();
  press("g"); press("p"); await tick();
  out.row = cells().map(function (td) { return td.text(); });
  openCard();
  out.card = $("profile-fields").text();
  $("profile-tab-runners").fire("click"); await tick();
  out.runners = $("profile-runners").text();
  out.asked = fitUrls().length;
"#,
    );
    assert_eq!(out["row"][1], "timeout_s: required", "{out}");
    let card = out["card"].as_str().unwrap();
    assert!(card.contains("timeout_s: required"), "{card}");
    let runners = out["runners"].as_str().unwrap();
    assert!(runners.contains("timeout_s: required"), "{runners}");
    assert_eq!(out["asked"], 0, "{out}");
}

#[test]
fn the_details_of_a_profile_have_the_sections_of_the_job_card() {
    let out = profiles(
        "the_details_of_a_profile_have_the_sections_of_the_job_card",
        r#"
  await open("build");
  openCard();
  out.hidden = [$("profile-card").hidden, $("node-card").hidden, $("profile-details").hidden, $("profile-commands").hidden];
  out.title = $("profile-card-title").textContent;
  out.fields = $("profile-fields").children.map(function (n) { return n.textContent; });
  press("Escape");
  out.closed = $("profile-card").hidden;
"#,
    );
    assert_eq!(
        out["hidden"],
        serde_json::json!([false, true, false, true]),
        "{out}"
    );
    assert_eq!(out["title"], "build");
    assert_eq!(
        out["fields"],
        serde_json::json!([
            "Description",
            "",
            "Project",
            "o/r",
            "Requested",
            "",
            "timeout_s",
            "600 (repository)",
            "mem_mb",
            "8000 (hub; repository: 4000)"
        ])
    );
    assert_eq!(out["closed"], true);
}

#[test]
fn the_commands_of_a_profile_are_its_arguments_then_a_row_per_block() {
    let out = profiles(
        "the_commands_of_a_profile_are_its_arguments_then_a_row_per_block",
        r#"
  await open("build");
  openCard();
  $("profile-tab-commands").fire("click");
  out.shown = [$("profile-details").hidden, $("profile-commands").hidden];
  var tables = find($("profile-commands"), function (n) { return n.tagName === "TABLE"; });
  var body = function (t) { return find(t, function (n) { return n.tagName === "TBODY"; })[0].children; };
  out.args = body(tables[0]).map(function (tr) { return tr.children.map(function (td) { return td.text(); }); });
  out.head = find(tables[1], function (n) { return n.tagName === "TH"; }).map(function (th) { return th.textContent; });
  out.rows = body(tables[1]).map(function (tr) { return tr.children.slice(0, 4).map(function (td) { return td.text(); }); });
  var steps = body(tables[1])[0].children[4].children;
  out.steps = steps.map(function (s) { return [s.tagName, find(s, function (n) { return n.tagName === "PRE"; })[0].textContent === long]; });
"#,
    );
    assert_eq!(out["shown"], serde_json::json!([true, false]), "{out}");
    assert_eq!(
        out["args"],
        serde_json::json!([
            ["ref", "yes", "-", "pattern [0-9a-f]+"],
            [
                "mode",
                "no",
                "debug",
                "one of debug, release; may be repeated"
            ]
        ])
    );
    assert_eq!(
        out["head"],
        serde_json::json!(["Variant", "Zones", "Platforms", "Other conditions", "Steps"])
    );
    assert_eq!(
        out["rows"],
        serde_json::json!([
            ["common", "local", "any", "-"],
            ["zone lan", "lan", "any except windows", "-"],
            ["variant win", "lan", "windows", "tags gpu"],
            ["variant gone", "none", "any", "-"]
        ])
    );
    assert_eq!(
        out["steps"],
        serde_json::json!([["DIV", false], ["DETAILS", true]]),
        "a long command is folded: {out}"
    );
}

#[test]
fn the_runners_of_a_profile_are_asked_for_the_open_card_only() {
    let out = profiles(
        "the_runners_of_a_profile_are_asked_for_the_open_card_only",
        r#"
  await open("build");
  openCard(); await tick();
  out.before = fitUrls().length;
  $("profile-tab-runners").fire("click");
  out.asking = $("profile-runners").text();
  await tick();
  out.urls = fitUrls();
  out.rows = $("profile-runners").text();
"#,
    );
    assert_eq!(out["before"], 0, "{out}");
    let asking = out["asking"].as_str().unwrap();
    assert!(asking.contains("Asking the brokers"), "{asking}");
    assert_eq!(
        out["urls"],
        serde_json::json!(["/api/profiles/fits?project=o%2Fr&profile=build"])
    );
    let rows = out["rows"].as_str().unwrap();
    for want in [
        "home:box-1",
        "fits",
        "does not fit",
        "needs 8000 MB, the runner has 4096",
    ] {
        assert!(rows.contains(want), "{want}: {rows}");
    }
}

#[test]
fn a_late_broker_is_named_on_the_runners_of_a_profile_and_added_when_it_answers() {
    let out = profiles(
        "a_late_broker_is_named_on_the_runners_of_a_profile_and_added_when_it_answers",
        r#"
  var early = routes["/api/profiles/fits"].body.fits;
  routes["/api/profiles/fits"].body = { fits: null, pending: ["office"], note: "The run brings --mem." };
  await open("build");
  openCard();
  $("profile-tab-runners").fire("click"); await tick();
  out.waiting = $("profile-runners").text();
  routes["/api/profiles/fits"].body = { fits: early, note: "The run brings --mem." };
  sources[0].listeners.update({ data: JSON.stringify({ broker: "home" }) }); await tick();
  out.other = fitUrls().length;
  sources[0].listeners.update({ data: JSON.stringify({ broker: "office" }) }); await tick();
  out.after = $("profile-runners").text();
"#,
    );
    let waiting = out["waiting"].as_str().unwrap();
    assert!(waiting.contains("office"), "{waiting}");
    assert!(!waiting.contains("not checked"), "{waiting}");
    assert_eq!(out["other"], 1, "{out}");
    let after = out["after"].as_str().unwrap();
    assert!(
        after.contains("home:box-1") && after.contains("The run brings --mem."),
        "{after}"
    );
}

#[test]
fn a_changed_value_refreshes_the_open_card_of_the_profile() {
    let out = profiles(
        "a_changed_value_refreshes_the_open_card_of_the_profile",
        r#"
  await open("build");
  openCard();
  $("profile-tab-runners").fire("click"); await tick();
  routes["/api/profiles"].body.rows[0].requested = [{ label: "cpu", value: "4 (hub; repository: 2)", tone: "plain" }];
  type(2, "4", "Enter"); await tick();
  out.asked = fitUrls().length;
  $("profile-tab-details").fire("click");
  out.fields = $("profile-fields").text();
  $("pf-project").value = "o/other";
  $("pf-project").fire("change");
  out.closed = $("profile-card").hidden;
"#,
    );
    assert_eq!(out["asked"], 2, "{out}");
    let fields = out["fields"].as_str().unwrap();
    assert!(fields.contains("4 (hub; repository: 2)"), "{fields}");
    assert_eq!(out["closed"], true, "{out}");
}

#[test]
fn a_runner_opened_from_a_profile_leads_back_to_it() {
    let out = profiles(
        "a_runner_opened_from_a_profile_leads_back_to_it",
        r#"
  await open("build");
  openCard();
  $("profile-tab-runners").fire("click"); await tick();
  find($("profile-runners"), function (n) { return n.tagName === "BUTTON" && n.textContent === "home:box-1"; })[0].fire("click");
  out.runner = [$("profile-card").hidden, $("node-card").hidden, $("node-card-back").textContent];
  $("node-card-back").fire("click");
  out.back = [$("profile-card").hidden, $("node-card").hidden, $("profile-runners").hidden];
"#,
    );
    assert_eq!(
        out["runner"],
        serde_json::json!([true, false, "← Back to profile build"]),
        "{out}"
    );
    assert_eq!(out["back"], serde_json::json!([false, true, false]));
}

const RUNS: &str = r#"
  var run = function (id, more) {
    var j = JSON.parse(JSON.stringify(nextData.jobs[0]));
    j.list = "history"; j.broker = "home"; j.detail.steps = [];
    Object.assign(j.detail.summary, { job: id, state: "passed", project: "o/r", profile: "build", started_at: 1700000000000, finished_at: 1700000060000 }, more);
    return j;
  };
  var runs = function (jobs, page, silent) { routes["/api/profiles/runs"] = { body: { jobs: jobs, brokers: [], history_page: page, history_silent: silent || [] } }; };
  var runUrls = function () { return urls.filter(function (u) { return u.indexOf("/api/profiles/runs") === 0; }); };
  var listed = function () { return $("pr-body").children.map(function (tr) { return tr.children[0].text(); }); };
  var openRuns = async function () { await open("build"); openCard(); $("profile-tab-history").fire("click"); await tick(); };
"#;

fn profile_runs(test: &str, scenario: &str) -> Value {
    profiles(test, &format!("{LATER}{RUNS}{scenario}"))
}

#[test]
fn the_history_of_a_profile_lists_its_runs_without_project_and_profile() {
    let out = profile_runs(
        "the_history_of_a_profile_lists_its_runs_without_project_and_profile",
        r#"
  runs([run("j-1"), run("j-3", { finished_at: 1700000090000, state: "failed" }), run("j-2", { finished_at: 1700000070000 })], { offset: 0, limit: 20, total: 3 });
  await open("build");
  openCard();
  out.before = runUrls().length;
  $("profile-tab-history").fire("click");
  out.asking = $("pr-text").textContent;
  await tick();
  out.urls = runUrls();
  out.shown = [$("profile-details").hidden, $("profile-history").hidden, $("pr-empty").hidden];
  out.head = $("pr-head").children.map(function (th) { return th.textContent; });
  out.rows = listed();
  out.state = $("pr-body").children[0].children[1].textContent;
  out.text = $("pr-text").textContent;
  out.note = $("pr-note").textContent;
  $("pr-head").children[0].fire("click");
  out.sorted = listed();
  $("pr-body").children[0].fire("click"); await tick();
  out.job = [$("card").hidden, $("profile-card").hidden, $("card-title").textContent, $("card-back").textContent];
  $("card-back").fire("click");
  out.back = [$("card").hidden, $("profile-card").hidden, $("profile-history").hidden];
  out.kept = listed();
"#,
    );
    assert_eq!(out["before"], 0, "{out}");
    assert_eq!(out["asking"], "Asking the brokers…");
    assert_eq!(
        out["urls"],
        serde_json::json!(["/api/profiles/runs?project=o%2Fr&profile=build&offset=0&limit=20"])
    );
    assert_eq!(out["shown"], serde_json::json!([true, false, true]));
    assert_eq!(
        out["head"],
        serde_json::json!([
            "Job",
            "Result",
            "Source",
            "Client label",
            "Directory",
            "Runner",
            "Zone",
            "Priority",
            "Broker",
            "Queued",
            "Finished",
            "Duration"
        ])
    );
    assert_eq!(out["rows"], serde_json::json!(["j-3", "j-2", "j-1"]));
    assert_eq!(out["state"], "failed");
    assert_eq!(out["text"], "shown 3 of 3 runs, page 1 of 1");
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("only your own runs"), "{note}");
    assert!(!note.contains("no origin"), "{note}");
    assert_eq!(out["sorted"], serde_json::json!(["j-1", "j-2", "j-3"]));
    assert_eq!(
        out["job"],
        serde_json::json!([false, true, "j-1 · passed", "← Back to profile build"])
    );
    assert_eq!(out["back"], serde_json::json!([true, false, false]));
    assert_eq!(out["kept"], out["sorted"]);
}

#[test]
fn the_history_of_a_profile_is_paged_by_the_server() {
    let out = profile_runs(
        "the_history_of_a_profile_is_paged_by_the_server",
        r#"
  runs([run("j-1")], { offset: 0, limit: 20, total: 41 });
  await openRuns();
  out.first = [$("pr-prev").disabled, $("pr-next").disabled, $("pr-text").textContent];
  runs([run("j-2")], { offset: 20, limit: 20, total: 41 });
  $("pr-next").fire("click");
  out.loading = $("pr-text").textContent;
  await tick();
  out.second = [$("pr-prev").disabled, $("pr-next").disabled, $("pr-text").textContent, listed()];
  runs([], { offset: 40, limit: 20, total: 5 });
  $("pr-next").fire("click"); await tick();
  out.stepped = runUrls().slice(-1)[0];
  $("pr-size").value = "50";
  $("pr-size").fire("change"); await tick();
  out.size = runUrls().slice(-1)[0];
"#,
    );
    assert_eq!(
        out["first"],
        serde_json::json!([true, false, "shown 1 of 41 runs, page 1 of 3"]),
        "{out}"
    );
    assert_eq!(out["loading"], "loading the page…");
    assert_eq!(
        out["second"],
        serde_json::json!([false, false, "shown 1 of 41 runs, page 2 of 3", ["j-2"]])
    );
    assert_eq!(
        out["stepped"], "/api/profiles/runs?project=o%2Fr&profile=build&offset=0&limit=20",
        "a page past the end leads to the last one: {out}"
    );
    assert_eq!(
        out["size"],
        "/api/profiles/runs?project=o%2Fr&profile=build&offset=0&limit=50"
    );
}

#[test]
fn the_history_of_a_profile_lists_no_rows_of_another_page_while_loading_or_after_a_failure() {
    let out = profile_runs(
        "the_history_of_a_profile_lists_no_rows_of_another_page",
        r#"
  var shown = function () { return [listed(), $("pr-table").hidden, $("pr-empty").hidden]; };
  runs([run("j-1")], { offset: 0, limit: 20, total: 41 });
  await openRuns();
  runs([run("j-2")], { offset: 20, limit: 20, total: 41 });
  $("pr-next").fire("click");
  out.loading = shown();
  await tick();
  out.loaded = shown();
  routes["/api/profiles/runs"] = { ok: false, body: "the hub is gone" };
  $("pr-next").fire("click"); await tick();
  out.failed = shown();
  out.text = $("pr-text").textContent;
  runs([run("j-2")], { offset: 20, limit: 20, total: 41 });
  $("pr-prev").fire("click"); await tick();
  routes["/api/profiles/runs"] = { ok: false, body: "the hub is gone" };
  sources[0].listeners.update({ data: JSON.stringify({ broker: "home" }) });
  await run_later();
  out.same = shown();
"#,
    );
    let none = serde_json::json!([[], true, true]);
    let second = serde_json::json!([["j-2"], false, true]);
    assert_eq!(out["loading"], none, "{out}");
    assert_eq!(out["loaded"], second, "{out}");
    assert_eq!(out["failed"], none, "{out}");
    let text = out["text"].as_str().unwrap();
    assert!(text.contains("the hub is gone"), "{text}");
    assert_eq!(out["same"], second, "a failed update keeps the page: {out}");
}

#[test]
fn an_older_answer_does_not_hide_the_failure_of_a_newer_request_for_the_runs() {
    let out = profile_runs(
        "an_older_answer_does_not_hide_the_failure_of_a_newer_request_for_the_runs",
        r#"
  runs([run("j-1")], { offset: 0, limit: 20, total: 1 });
  await openRuns();
  var held = [], plainRuns = globalThis.fetch;
  globalThis.fetch = function (u) {
    if (String(u).indexOf("/api/profiles/runs") !== 0) return plainRuns(u);
    return new Promise(function (resolve) { held.push(resolve); });
  };
  var update = async function () { sources[0].listeners.update({ data: JSON.stringify({ broker: "home" }) }); await run_later(); };
  await update();
  await update();
  out.held = held.length;
  held[1]({ ok: false, status: 502, text: function () { return Promise.resolve("the hub is gone"); } }); await tick();
  out.failed = $("pr-text").textContent;
  held[0]({ ok: true, json: function () { return Promise.resolve({ jobs: [run("j-old")], brokers: [], history_page: { offset: 0, limit: 20, total: 1 }, history_silent: [] }); } }); await tick();
  out.text = $("pr-text").textContent;
  out.rows = listed();
"#,
    );
    assert_eq!(out["held"], 2, "{out}");
    let failed = out["failed"].as_str().unwrap();
    assert!(failed.contains("the hub is gone"), "{failed}");
    assert_eq!(out["text"], out["failed"], "{out}");
    assert_eq!(out["rows"], serde_json::json!(["j-1"]), "{out}");
}

#[test]
fn the_runs_are_shown_while_newer_requests_wait_and_never_go_back_to_an_older_answer() {
    let out = profile_runs(
        "the_runs_are_shown_while_newer_requests_wait",
        r#"
  runs([run("j-0")], { offset: 0, limit: 20, total: 1 });
  await openRuns();
  var held = [], plainRuns = globalThis.fetch;
  globalThis.fetch = function (u) {
    if (String(u).indexOf("/api/profiles/runs") !== 0) return plainRuns(u);
    return new Promise(function (resolve) { held.push(resolve); });
  };
  var update = async function () { sources[0].listeners.update({ data: JSON.stringify({ broker: "home" }) }); await run_later(); };
  var answer = async function (i, id) {
    held[i]({ ok: true, json: function () { return Promise.resolve({ jobs: [run(id)], brokers: [], history_page: { offset: 0, limit: 20, total: 1 }, history_silent: [] }); } });
    await tick();
    return listed();
  };
  var fail = async function (i) {
    held[i]({ ok: false, status: 502, text: function () { return Promise.resolve("the hub is gone"); } });
    await tick();
    return $("pr-text").textContent;
  };
  await update(); await update();
  out.first = await answer(0, "j-1");
  await update(); await update();
  out.second = await answer(2, "j-3");
  out.late = await answer(1, "j-2");
  await update();
  out.failed = await fail(3);
  out.recovered = [await answer(4, "j-5"), $("pr-text").textContent];
  out.held = held.length;
"#,
    );
    assert_eq!(out["held"], 5, "{out}");
    assert_eq!(out["first"], serde_json::json!(["j-1"]), "{out}");
    assert_eq!(out["second"], serde_json::json!(["j-3"]), "{out}");
    assert_eq!(out["late"], serde_json::json!(["j-3"]), "{out}");
    let failed = out["failed"].as_str().unwrap();
    assert!(failed.contains("the hub is gone"), "{failed}");
    assert_eq!(
        out["recovered"],
        serde_json::json!([["j-5"], "shown 1 of 1 runs, page 1 of 1"]),
        "{out}"
    );
}

#[test]
fn an_empty_history_of_a_profile_says_so_and_names_the_brokers_not_heard() {
    let out = profile_runs(
        "an_empty_history_of_a_profile_says_so_and_names_the_brokers_not_heard",
        r#"
  runs([], { offset: 0, limit: 20, total: 0 });
  await openRuns();
  out.empty = [$("pr-empty").hidden, $("pr-empty").textContent];
  runs([], { offset: 0, limit: 20, total: 0, partial: true }, [{ broker: "office", note: "still waiting", pending: true }, { broker: "vps", note: "no connection" }]);
  sources[0].listeners.update({ data: JSON.stringify({ broker: "office" }) });
  await run_later();
  out.partial = $("pr-empty").textContent;
  out.mark = $("pr-wait").textContent;
  routes["/api/profiles/runs"] = { ok: false, body: "the hub is gone" };
  sources[0].listeners.update({ data: JSON.stringify({ broker: "office" }) });
  await run_later();
  out.failed = $("pr-text").textContent;
"#,
    );
    assert_eq!(
        out["empty"],
        serde_json::json!([false, "No finished runs of this profile."]),
        "{out}"
    );
    let partial = out["partial"].as_str().unwrap();
    assert!(
        partial.contains("office") && partial.contains("vps (no connection)"),
        "{partial}"
    );
    assert!(!partial.contains("of this profile"), "{partial}");
    assert_eq!(out["mark"], "waiting: office · no answer: vps");
    let failed = out["failed"].as_str().unwrap();
    assert!(failed.contains("the hub is gone"), "{failed}");
}

#[test]
fn the_history_of_a_profile_follows_the_live_updates_while_it_is_open() {
    let out = profile_runs(
        "the_history_of_a_profile_follows_the_live_updates_while_it_is_open",
        r#"
  var update = async function () { sources[0].listeners.update({ data: JSON.stringify({ broker: "home" }) }); await run_later(); };
  runs([run("j-1")], { offset: 0, limit: 20, total: 1 });
  await openRuns();
  runs([run("j-1"), run("j-2", { finished_at: 1700000070000 })], { offset: 0, limit: 20, total: 2 });
  await update();
  out.added = listed();
  $("profile-tab-details").fire("click");
  var asked = runUrls().length;
  await update();
  out.hidden = runUrls().length - asked;
  $("profile-tab-history").fire("click"); await tick();
  out.reopened = runUrls().length - asked;
  $("profile-tab-history").fire("click"); await tick();
  out.again = runUrls().length - asked;
"#,
    );
    assert_eq!(out["added"], serde_json::json!(["j-2", "j-1"]), "{out}");
    assert_eq!(out["hidden"], 0, "{out}");
    assert_eq!(out["reopened"], 1, "{out}");
    assert_eq!(out["again"], 1, "{out}");
}

#[test]
fn the_history_of_a_project_without_origin_names_the_folder_its_runs_are_found_by() {
    let out = profile_runs(
        "the_history_of_a_project_without_origin_names_the_folder_its_runs_are_found_by",
        r#"
  runs([], { offset: 0, limit: 20, total: 0 });
  var page = profiles("build");
  page.project = "D:\\work\\tool";
  routes["/api/profiles"] = { body: page };
  sources[0].onopen(); await tick();
  press("g"); press("p"); await tick();
  openCard(); $("profile-tab-history").fire("click"); await tick();
  out.note = $("pr-note").textContent;
"#,
    );
    let note = out["note"].as_str().unwrap();
    assert!(
        note.contains("no origin") && note.contains("folder tool"),
        "{note}"
    );
}

#[test]
fn the_filters_of_the_profiles_combine_and_are_cleared_at_once() {
    let out = profiles(
        "the_filters_of_the_profiles_combine_and_are_cleared_at_once",
        r##"
  var page = profiles("x");
  page.rows = [
    row("unit", { mem_mb: cell(4096, 4096, false), disk_mb: cell(2048, 2048, false), zones: ["local"], tags: ["cargo"] }),
    row("unit-lan", { mem_mb: cell(1024, 1024, false), zones: ["lan"], tags: ["cargo"] }),
    row("docs", { mem_mb: cell(null, null, false), zones: ["lan"], tags: ["python"] }),
    row("bad", { error: "broken", zones: [], tags: [] })
  ];
  routes["/api/profiles"] = { body: page };
  sources[0].onopen(); await tick();
  press("g"); press("p"); await tick();
  out.shown = [$("pf-filters").hidden, $("filters").hidden, $("menu-toggle").hidden, $("pf-reset").disabled];
  filter("name", "UNIT"); out.name = names();
  filter("zones", "lan"); out.zone = names();
  out.count = $("menu-toggle").textContent;
  out.hash = location.hash;
  $("pf-head").children[0].fire("click"); out.sorted = names();
  $("pf-reset").fire("click"); out.reset = [names().length, $("pf-f-name").value, $("menu-toggle").textContent];
  filter("mem_mb", "1024..2048"); out.range = names();
  filter("mem_mb", "2048.."); out.from = names();
  filter("mem_mb", "..1024"); out.to = names();
  filter("mem_mb", "4096"); out.exact = names();
  filter("mem_mb", "-"); out.unset = names();
  filter("mem_mb", "much"); out.wrong = [names().length, $("pf-note").textContent];
  filter("mem_mb", "4096..1024"); out.backwards = [names().length, $("pf-note").textContent];
  filter("mem_mb", "1024..1024"); out.single = names();
  filter("mem_mb", "1g.."); out.unit_from = names();
  filter("mem_mb", "2G..4g"); out.unit_range = names();
  filter("mem_mb", "1024m"); out.unit_exact = names();
  filter("mem_mb", "4g..1g"); out.unit_backwards = [names().length, $("pf-note").textContent];
  filter("mem_mb", "1t"); out.unit_wrong = [names().length, $("pf-note").textContent];
  filter("mem_mb", "");
  filter("disk_mb", "1g.."); out.disk = names();
  filter("disk_mb", "");
  filter("cpu", "1g"); out.cpu_unit = $("pf-note").textContent;
  filter("cpu", "");
  filter("tags", "pyt"); out.tag = names();
  filter("cpu", "7"); out.none = [names().length, $("pf-empty").hidden, $("pf-empty").text()];
  find($("pf-empty"), function (n) { return n.tagName === "BUTTON"; })[0].fire("click");
  out.cleared = [names().length, $("pf-empty").hidden];
  location.hash = "#tab=profiles&pf_timeout_s=600&pf_name=docs";
  handlers.hashchange(); await tick();
  out.restored = [names(), $("pf-f-timeout_s").value];
"##,
    );
    assert_eq!(
        out["shown"],
        serde_json::json!([false, true, false, true]),
        "{out}"
    );
    assert_eq!(out["name"], serde_json::json!(["unit", "unit-lan"]));
    assert_eq!(out["zone"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["count"], "Filters (2)");
    assert_eq!(out["hash"], "#tab=profiles&pf_name=UNIT&pf_zones=lan");
    assert_eq!(out["sorted"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["reset"], serde_json::json!([4, "", "Filters"]));
    assert_eq!(out["range"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["from"], serde_json::json!(["unit"]));
    assert_eq!(out["to"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["exact"], serde_json::json!(["unit"]));
    assert_eq!(out["unset"], serde_json::json!(["docs"]));
    assert_eq!(out["wrong"][0], 4, "{out}");
    assert!(
        out["wrong"][1]
            .as_str()
            .unwrap()
            .contains("mem_mb: much is not"),
        "{out}"
    );
    assert_eq!(out["backwards"][0], 4, "{out}");
    assert!(
        out["backwards"][1]
            .as_str()
            .unwrap()
            .contains("mem_mb: 4096..1024 is not"),
        "{out}"
    );
    assert_eq!(out["single"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["unit_from"], serde_json::json!(["unit-lan", "unit"]));
    assert_eq!(out["unit_range"], serde_json::json!(["unit"]));
    assert_eq!(out["unit_exact"], serde_json::json!(["unit-lan"]));
    assert_eq!(out["unit_backwards"][0], 4, "{out}");
    assert!(
        out["unit_backwards"][1]
            .as_str()
            .unwrap()
            .contains("mem_mb: 4g..1g is not"),
        "{out}"
    );
    assert_eq!(out["unit_wrong"][0], 4, "{out}");
    assert!(
        out["unit_wrong"][1]
            .as_str()
            .unwrap()
            .contains("mem_mb: 1t is not"),
        "{out}"
    );
    assert_eq!(out["disk"], serde_json::json!(["unit"]));
    assert!(
        out["cpu_unit"].as_str().unwrap().contains("cpu: 1g is not"),
        "{out}"
    );
    assert_eq!(out["tag"], serde_json::json!(["docs"]));
    assert_eq!(out["none"][0], 0);
    assert_eq!(out["none"][1], false);
    assert!(
        out["none"][2]
            .as_str()
            .unwrap()
            .contains("No profile matches the filters"),
        "{out}"
    );
    assert_eq!(out["cleared"], serde_json::json!([4, true]));
    assert_eq!(out["restored"], serde_json::json!([["docs"], "600"]));
}

#[test]
fn the_profiles_tab_says_which_folder_the_profiles_are_read_from() {
    let out = profiles(
        "the_profiles_tab_says_which_folder_the_profiles_are_read_from",
        r#"
  await open("build");
  out.caption = $("pf-root").textContent;
"#,
    );
    assert_eq!(
        out["caption"],
        "Profiles are read from the main folder: /r (worktrees are not shown)"
    );
}

#[test]
fn a_project_is_removed_only_after_the_confirmation_that_names_it() {
    let out = profiles(
        "a_project_is_removed_only_after_the_confirmation_that_names_it",
        r#"
  $("forget-dialog").showModal = function () { this.open = true; };
  $("forget-dialog").close = function () { this.open = false; };
  await open("build");
  out.offered = !$("pf-forget").hidden;
  $("pf-forget").fire("click");
  out.asked = { open: $("forget-dialog").open, text: $("forget-text").textContent };
  $("forget-no").fire("click"); await tick();
  out.kept = { open: $("forget-dialog").open, posts: posts.length };
  $("pf-forget").fire("click");
  routes["/api/profiles"] = { body: { projects: [], project: null, forget: null, rows: [], orphans: [] } };
  $("forget-yes").fire("click"); await tick();
  out.posts = posts;
  out.after = { open: $("forget-dialog").open, hidden: $("pf-forget").hidden, rows: $("pf-body").children.length };
"#,
    );
    assert_eq!(out["offered"], true, "{out}");
    assert_eq!(
        out["asked"],
        serde_json::json!({"open": true, "text": "Remove project o/r from the list of the hub?"})
    );
    assert_eq!(out["kept"], serde_json::json!({"open": false, "posts": 0}));
    assert_eq!(
        out["posts"],
        serde_json::json!([{"url": "/api/forget-project", "body": {"project": "o/r"}}])
    );
    assert_eq!(
        out["after"],
        serde_json::json!({"open": false, "hidden": true, "rows": 0})
    );
}

#[test]
fn a_refused_removal_says_why_in_the_dialog_and_keeps_the_table() {
    let out = profiles(
        "a_refused_removal_says_why_in_the_dialog_and_keeps_the_table",
        r#"
  $("forget-dialog").showModal = function () { this.open = true; };
  $("forget-dialog").close = function () { this.open = false; };
  await open("build");
  $("pf-forget").fire("click");
  routes["/api/forget-project"] = { ok: false, body: "restart the hub" };
  $("forget-yes").fire("click"); await tick();
  out.dialog = { open: $("forget-dialog").open, error: $("forget-error").textContent };
  out.rows = $("pf-body").children.length;
"#,
    );
    assert_eq!(out["dialog"]["open"], true, "{out}");
    let error = out["dialog"]["error"].as_str().unwrap();
    assert!(error.contains("restart the hub"), "{error}");
    assert_eq!(out["rows"], 1);
}

#[test]
fn enter_posts_the_value_and_reset_posts_null() {
    let out = profiles(
        "enter_posts_the_value_and_reset_posts_null",
        r#"
  await open("build");
  out.tag = type(2, "4", "Enter"); await tick();
  cells()[1].children[cells()[1].children.length - 1].fire("click"); await tick();
  out.posts = posts;
"#,
    );
    assert_eq!(out["tag"], "INPUT", "{out}");
    assert_eq!(
        out["posts"],
        serde_json::json!([
            {"url": "/api/profiles", "body": {"project": "o/r", "profile": "build", "key": "cpu", "value": "4"}},
            {"url": "/api/profiles", "body": {"project": "o/r", "profile": "build", "key": "mem_mb", "value": null}},
        ])
    );
}

#[test]
fn esc_posts_nothing() {
    let out = profiles(
        "esc_posts_nothing",
        r#"
  await open("build");
  type(2, "4", "Escape"); await tick();
  out.after = cells()[2].text();
  out.posts = posts.length;
"#,
    );
    assert_eq!(out["after"], "2", "{out}");
    assert_eq!(out["posts"], 0);
}

#[test]
fn profile_name_with_markup_is_text() {
    let out = profiles(
        "profile_name_with_markup_is_text",
        r#"
  await open("<img src=x>");
  var button = cells()[0].children[0];
  out.name = { text: button.textContent, children: button.children.length };
"#,
    );
    assert_eq!(out["name"]["text"], "<img src=x>", "{out}");
    assert_eq!(out["name"]["children"], 0);
}

#[test]
fn job_card_names_hub_values() {
    let mut snap: Value = serde_json::from_str(&running(
        StepState::Running,
        StepState::Queued,
        JobState::Running,
    ))
    .unwrap();
    snap["jobs"][0]["needs"] =
        serde_json::json!([{"label": "hub values", "value": "mem_mb", "tone": "plain"}]);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &snap.to_string(),
        r#"
  sources[0].onopen(); await tick();
  $("queue-body").children[0].fire("click"); await tick();
  out.card = $("card-fields").text();
"#,
        "job_card_names_hub_values",
    );
    let card = out["card"].as_str().unwrap();
    assert!(card.contains("hub valuesmem_mb"), "{card}");
}

#[test]
fn a_change_of_project_drops_the_rows_of_the_previous_one() {
    let out = profiles(
        "a_change_of_project_drops_the_rows_of_the_previous_one",
        r#"
  await open("build");
  $("pf-project").value = "o/other";
  $("pf-project").fire("change");
  out.rows = $("pf-body").children.length;
  $("pf-head").children[0].fire("click");
  out.sorted = $("pf-body").children.length;
"#,
    );
    assert_eq!(out["rows"], 0, "{out}");
    assert_eq!(out["sorted"], 0, "{out}");
}

#[test]
fn a_resource_looks_editable() {
    let out = profiles(
        "a_resource_looks_editable",
        r#"
  await open("build");
  out.marks = [1, 2].map(function (i) { var b = cells()[i].children[0]; return b ? [b.tagName, b.className, b.getAttribute("aria-label")] : null; });
"#,
    );
    assert_eq!(
        out["marks"],
        serde_json::json!([
            ["BUTTON", "val", "Change mem_mb of build"],
            ["BUTTON", "val", "Change cpu of build"],
        ])
    );
}

#[test]
fn the_cancel_button_leaves_the_value_and_the_cell_can_be_edited_again() {
    let out = profiles(
        "the_cancel_button_leaves_the_value_and_the_cell_can_be_edited_again",
        r#"
  await open("build");
  cells()[2].fire("click");
  out.buttons = cells()[2].children.slice(1).map(function (b) { return [b.textContent, b.getAttribute("title")]; });
  cells()[2].children[2].fire("click"); await tick();
  out.after = cells()[2].text();
  cells()[2].fire("click");
  out.again = cells()[2].children[0].tagName;
  out.posts = posts.length;
"#,
    );
    assert_eq!(
        out["buttons"],
        serde_json::json!([["✓", "Save (Enter)"], ["✕", "Cancel (Esc)"]])
    );
    assert_eq!(out["after"], "2", "{out}");
    assert_eq!(out["again"], "INPUT");
    assert_eq!(out["posts"], 0);
}

#[test]
fn the_save_button_posts_the_value() {
    let out = profiles(
        "the_save_button_posts_the_value",
        r#"
  await open("build");
  cells()[2].fire("click");
  cells()[2].children[0].value = "4";
  cells()[2].children[1].fire("click"); await tick();
  out.posts = posts.map(function (p) { return p.body.value; });
"#,
    );
    assert_eq!(out["posts"], serde_json::json!(["4"]), "{out}");
}

#[test]
fn focus_leaving_the_cell_cancels_the_edit() {
    let out = profiles(
        "focus_leaving_the_cell_cancels_the_edit",
        r#"
  await open("build");
  cells()[2].fire("click");
  var td = cells()[2];
  td.fire("focusout", { relatedTarget: td.children[1] });
  out.inside = cells()[2].children[0].tagName;
  document.activeElement = document.body;
  td.fire("focusout", { relatedTarget: null });
  out.outside = cells()[2].text();
  out.posts = posts.length;
"#,
    );
    assert_eq!(out["inside"], "INPUT", "{out}");
    assert_eq!(out["outside"], "2");
    assert_eq!(out["posts"], 0);
}

#[test]
fn cancelling_keeps_the_other_cells_so_a_click_on_them_is_not_lost() {
    let out = profiles(
        "cancelling_keeps_the_other_cells_so_a_click_on_them_is_not_lost",
        r#"
  await open("build");
  var row = $("pf-body").children[0], other = cells()[1];
  cells()[2].fire("click");
  document.activeElement = document.body;
  cells()[2].fire("focusout", { relatedTarget: null });
  out.kept = $("pf-body").children[0] === row;
  other.fire("click");
  out.next = cells()[1].children[0].tagName;
"#,
    );
    assert_eq!(out["kept"], true, "{out}");
    assert_eq!(out["next"], "INPUT");
}

#[test]
fn a_click_on_a_focused_value_opens_the_input_and_keeps_it() {
    let out = profiles(
        "a_click_on_a_focused_value_opens_the_input_and_keeps_it",
        r#"
  await open("build");
  cells()[2].children[0].focus();
  cells()[2].fire("click");
  out.tag = cells()[2].children[0].tagName;
  document.activeElement = document.body;
  cells()[2].fire("focusout", { relatedTarget: null });
  out.left = cells()[2].text();
"#,
    );
    assert_eq!(out["tag"], "INPUT", "{out}");
    assert_eq!(out["left"], "2", "the edit was still open: {out}");
}

#[test]
fn profile_runners_show_speed_and_values() {
    let out = profiles(
        "profile_runners_show_speed_and_values",
        r#"
  routes["/api/profiles/fits"] = { body: { fits: [
    { broker: "home", runner: "local:box-1", fits: true, state: "online", speed_milli: 500, timeout_s: 1000, cpu: 4 },
    { broker: "home", runner: "local:box-2", fits: true, state: "online" },
    { broker: "home", runner: "local:box-3", fits: true, state: "online", speed_milli: 125 },
    { broker: "home", runner: "local:box-4", fits: true, state: "online", speed_milli: 1000 }] } };
  await open("build");
  openCard();
  $("profile-tab-runners").fire("click"); await tick();
  out.rows = find($("profile-runners"), function (n) { return n.tagName === "TR" && n.attrs["data-runner"]; }).map(function (tr) {
    return tr.children.slice(2, 5).map(function (td) { return td.text(); });
  });
"#,
    );
    assert_eq!(
        out["rows"],
        serde_json::json!([
            ["0.5", "1000", "4"],
            ["-", "-", "-"],
            ["0.125", "-", "-"],
            ["1.0", "-", "-"]
        ]),
        "{out}"
    );
}

#[test]
fn a_formula_is_shown_and_a_cell_accepts_one() {
    let out = profiles(
        "a_formula_is_shown_and_a_cell_accepts_one",
        r#"
  var formula = function (name) {
    var page = profiles(name);
    page.rows[0].timeout_s = { value: 600, repo: 600, hub: true, formula: "200 + 400 / speed" };
    return page;
  };
  routes["/api/profiles"] = { body: formula("build") };
  sources[0].onopen(); await tick();
  press("g"); press("p"); await tick();
  var at = cells().findIndex(function (td) { return td.text().indexOf("speed") >= 0; });
  out.shown = cells()[at].text();
  cells()[at].fire("click");
  out.edited = cells()[at].children[0].value;
  var input = cells()[at].children[0];
  input.value = "300 / speed";
  input.fire("keydown", { key: "Enter" }); await tick();
  out.posts = posts;
"#,
    );
    let shown = out["shown"].as_str().unwrap();
    assert!(shown.contains("200 + 400 / speed = 600"), "{out}");
    assert_eq!(out["edited"], "200 + 400 / speed", "{out}");
    assert_eq!(out["posts"][0]["body"]["value"], "300 / speed", "{out}");
}

#[test]
fn a_refused_value_keeps_the_editor_open_with_the_typed_text() {
    let out = profiles(
        "a_refused_value_keeps_the_editor_open_with_the_typed_text",
        r#"
  await open("build");
  var td = cells()[2];
  td.fire("click");
  var input = td.children[0];
  input.value = "3 /";
  routes["/api/profiles"] = { ok: false, body: "not a formula" };
  input.fire("keydown", { key: "Enter" }); await tick();
  out.kept = cells()[2] === td && td.children[0] === input;
  out.value = input.value;
  out.note = $("pf-note").text();
  out.hidden = $("pf-note").hidden;
  td.children[2].fire("click"); await tick();
  out.after = cells()[2].text();
  out.cleared = $("pf-note").hidden;
"#,
    );
    assert_eq!(out["kept"], true, "{out}");
    assert_eq!(out["value"], "3 /", "{out}");
    assert!(
        out["note"].as_str().unwrap().contains("not a formula"),
        "{out}"
    );
    assert_eq!(out["hidden"], false, "{out}");
    assert_eq!(out["after"], "2", "{out}");
    assert_eq!(out["cleared"], true, "{out}");
}

#[test]
fn the_nodes_table_shows_the_speeds_measures_and_takes_an_own_value() {
    let out = run(
        r#"
  var table = function (speed) { return { warnings: [], rows: [
    { runner: "home:box-1", measured: speed, own: null, speed: speed, fixed: false }] }; };
  routes["/api/speeds/measure"] = { body: table("0.80") };
  routes["/api/speeds"] = { body: table("-") };
  sources[0].onopen(); await tick();
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  press("g"); press("n"); await tick();
  var one = function (pred) { return find($("tab-nodes"), pred)[0]; };
  one(function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; }).fire("click"); await tick();
  var line = function () { return one(function (n) { return n.attrs && n.attrs["data-speed"] === "home:box-1"; }); };
  var cells = function () { return line().children.slice(-2).map(function (td) { return td.text(); }); };
  out.before = cells();
  one(function (n) { return n.attrs && n.attrs.id === "speed-measure"; }).fire("click"); await tick();
  out.after = cells();
  var own = line().children[line().children.length - 1];
  own.fire("click");
  var input = own.children[0];
  input.value = "1.1";
  input.fire("keydown", { key: "Enter" }); await tick();
  out.posts = posts;
"#,
        "the_nodes_table_shows_the_speeds",
    );
    assert_eq!(out["before"], serde_json::json!(["-", "-"]), "{out}");
    assert_eq!(out["after"], serde_json::json!(["0.80", "-"]), "{out}");
    assert_eq!(out["posts"][0]["url"], "/api/speeds/measure", "{out}");
    assert_eq!(
        out["posts"][1]["body"],
        serde_json::json!({"runner": "home:box-1", "value": "1.1"}),
        "{out}"
    );
}

#[test]
fn the_nodes_table_asks_again_while_a_speed_is_waiting() {
    let out = run(
        r#"
  var table = function (speed, warnings) { return { warnings: warnings, rows: [
    { runner: "home:box-1", measured: speed, own: null, speed: "1.0", fixed: false }] }; };
  routes["/api/speeds/measure"] = { body: table("0.9, waiting", ["warning: broker far does not answer"]) };
  routes["/api/speeds"] = { body: table("-", []) };
  sources[0].onopen(); await tick();
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  press("g"); press("n"); await tick();
  var one = function (pred) { return find($("tab-nodes"), pred)[0]; };
  one(function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; }).fire("click"); await tick();
  var line = function () { return one(function (n) { return n.attrs && n.attrs["data-speed"] === "home:box-1"; }); };
  var measured = function () { return line().children.slice(-2)[0].text(); };
  one(function (n) { return n.attrs && n.attrs.id === "speed-measure"; }).fire("click"); await tick();
  out.queued = measured();
  routes["/api/speeds"] = { body: table("0.80", []) };
  sources[0].onopen(); await tick(); await tick();
  out.after = measured();
  out.text = $("tab-nodes").text();
"#,
        "the_nodes_table_asks_again_while_a_speed_is_waiting",
    );
    assert_eq!(out["queued"], "0.9, waiting", "{out}");
    assert_eq!(out["after"], "0.80", "{out}");
    assert!(
        out["text"]
            .as_str()
            .unwrap()
            .contains("broker far does not answer"),
        "{out}"
    );
}

#[test]
fn the_nodes_table_names_the_broker_of_runners_that_share_a_name() {
    let first = running(StepState::Running, StepState::Queued, JobState::Running);
    let mut v: Value = serde_json::from_str(&first).unwrap();
    let mut far = v["brokers"][0].clone();
    far["name"] = "far".into();
    v["brokers"].as_array_mut().unwrap().push(far);
    let mut listed = v["runners"][0].clone();
    listed["broker"] = "far".into();
    let mut alone = listed["runners"][0].clone();
    alone["name"] = "box-2".into();
    listed["runners"].as_array_mut().unwrap().push(alone);
    v["runners"].as_array_mut().unwrap().push(listed);
    let out = run_snapshot(
        "{ live: true, logs: {} }",
        &v.to_string(),
        r#"
  sources[0].onopen(); await tick();
  var press = function (k) { handlers["doc:keydown"]({ key: k, target: { tagName: "BODY" }, preventDefault: function () {} }); };
  var find = function (root, pred, out) { out = out || []; if (pred(root)) out.push(root); (root.children || []).forEach(function (c) { find(c, pred, out); }); return out; };
  press("g"); press("n"); await tick();
  find($("tab-nodes"), function (n) { return n.tagName === "BUTTON" && n.textContent === "Table"; })[0].fire("click"); await tick();
  out.names = find($("tab-nodes"), function (n) { return n.tagName === "TR" && n.className.indexOf("node-row") >= 0 && n.children[1].text() === "runner"; }).map(function (n) { return n.children[0].text(); }).sort();
"#,
        "the_nodes_table_names_the_broker",
    );
    assert_eq!(
        out["names"],
        serde_json::json!(["box-2", "far:box-1", "home:box-1"]),
        "{out}"
    );
}

mod common;

use serde_json::Value;

const GRAPH: &str = include_str!("../src/page_graph.js");
const PRELUDE: &str = r#"function runner(name, o) {
  o = o || {};
  var r = { name: name, online: o.online !== false, last_seen: null, free_mem_mb: 0, free_cpu: 0,
    held_tags: [], services: [], unmet: [], caps: { mem_mb: o.mem || 16384, cpu: o.cpu || 8, disk_mb: o.disk } };
  if (!o.noPlatforms) r.caps.platforms = o.platforms || ["linux"];
  if (o.liveness !== null) r.liveness = o.liveness || (r.online ? "online" : "offline");
  if (o.busy !== undefined) r.busy = o.busy;
  if (o.silent !== undefined) r.silent_for_s = o.silent;
  if (o.env) r.caps.environment = o.env;
  if (o.os) r.caps.os = o.os;
  if (o.kind) r.kind = o.kind;
  return r;
}
function pool(freeCpu, totalCpu, freeMemGb, totalMemGb) {
  return { used_cpu: totalCpu - freeCpu, total_cpu: totalCpu, used_mem_mb: (totalMemGb - freeMemGb) * 1024, total_mem_mb: totalMemGb * 1024 };
}
function data(machines, jobs) {
  return {
    brokers: machines.map(function (m) { return { name: m.name, zone: m.zone === undefined ? "remote" : m.zone, available: m.available !== false, outbox: m.outbox === undefined ? 0 : m.outbox }; }),
    runners: machines.map(function (m) { return { broker: m.name, stale: !!m.stale, pool: m.pool || pool(8, 8, 16, 16), runners: m.runners || [] }; }),
    jobs: jobs || []
  };
}
function names(list) { return list.map(function (r) { return r.name; }); }
function bad(value, path, out) {
  out = out || [];
  if (value === undefined || (typeof value === "number" && isNaN(value))) { out.push(path); return out; }
  if (value && typeof value === "object") { Object.keys(value).forEach(function (k) { bad(value[k], path + "." + k, out); }); }
  return out;
}
function overlap(a, b) { return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h; }
"#;

fn run(test: &str, body: &str) -> Value {
    common::node::run(&format!("{GRAPH}\n{PRELUDE}\n{body}"), test)
}

#[test]
fn a_broker_is_one_machine_and_its_runners_split_into_host_and_container_columns() {
    let v = run(
        "columns",
        r#"var g = buildGraph(data([{ name: "home", zone: "local", runners: [
            runner("a"), runner("b", { env: "container" }), runner("c", { env: "host" })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ n: g.machines.length, broker: m.broker, host: names(m.host), container: names(m.container) }));"#,
    );
    assert_eq!(v["n"], 1, "{v}");
    assert_eq!(v["broker"], "home", "{v}");
    assert_eq!(v["host"], serde_json::json!(["a", "c"]), "{v}");
    assert_eq!(v["container"], serde_json::json!(["b"]), "{v}");
}

#[test]
fn the_broker_in_the_local_zone_is_the_centre() {
    let v = run(
        "centre",
        r#"var g = buildGraph(data([{ name: "far", zone: "remote" }, { name: "home", zone: "local" }]));
        console.log(JSON.stringify({ centre: g.centre, roles: g.machines.map(function (m) { return [m.broker, m.roles]; }) }));"#,
    );
    assert_eq!(v["centre"], "home", "{v}");
    assert_eq!(
        v["roles"],
        serde_json::json!([["far", ["broker"]], ["home", ["broker", "hub"]]]),
        "{v}"
    );
}

#[test]
fn no_local_broker_means_no_centre_and_every_machine_keeps_its_zone() {
    let v = run(
        "no-centre",
        r#"var g = buildGraph(data([{ name: "a", zone: "lan" }, { name: "b", zone: "remote" }]));
        var l = layoutGraph(g);
        console.log(JSON.stringify({ centre: g.centre, zones: g.machines.map(function (m) { return m.zone; }),
          boxes: Object.keys(l.boxes), roles: g.machines.map(function (m) { return m.roles; }) }));"#,
    );
    assert_eq!(v["centre"], Value::Null, "{v}");
    assert_eq!(v["zones"], serde_json::json!(["lan", "remote"]), "{v}");
    assert_eq!(v["boxes"], serde_json::json!(["a", "b"]), "{v}");
    assert_eq!(
        v["roles"],
        serde_json::json!([["broker"], ["broker"]]),
        "{v}"
    );
}

#[test]
fn a_null_or_unknown_zone_is_the_remote_ring() {
    let v = run(
        "zones",
        r#"var d = data([{ name: "a", zone: null }, { name: "b", zone: "moon" }, { name: "c", zone: "shared" }]);
        d.runners.push({ broker: "orphan", stale: false, pool: pool(1, 1, 1, 1), runners: [] });
        var g = buildGraph(d);
        console.log(JSON.stringify(g.machines.map(function (m) { return [m.broker, m.zone]; })));"#,
    );
    assert_eq!(
        v,
        serde_json::json!([
            ["a", "remote"],
            ["b", "remote"],
            ["c", "shared"],
            ["orphan", "remote"]
        ]),
        "{v}"
    );
}

#[test]
fn a_runner_without_environment_counts_as_on_the_machine() {
    let v = run(
        "environment",
        r#"var g = buildGraph(data([{ name: "home", zone: "local", runners: [
            runner("old"), runner("vm", { env: "vm" }), runner("box", { env: "container" })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ host: names(m.host), container: names(m.container) }));"#,
    );
    assert_eq!(v["host"], serde_json::json!(["old", "vm"]), "{v}");
    assert_eq!(v["container"], serde_json::json!(["box"]), "{v}");
}

#[test]
fn runner_state_is_offline_stale_busy_or_online() {
    let v = run(
        "states",
        r#"var g = buildGraph(data([
          { name: "up", zone: "local", runners: [
            runner("off", { liveness: "offline" }), runner("stale", { liveness: "stale" }),
            runner("busy", { busy: true }), runner("idle", { busy: false }), runner("stale-busy", { liveness: "stale", busy: true }),
            runner("plain", { liveness: null }), runner("gone", { liveness: null, online: false })] },
          { name: "down", zone: "remote", available: false, runners: [runner("was-busy", { busy: true })] }]));
        var out = {};
        g.machines.forEach(function (m) { m.host.forEach(function (r) { out[r.name] = [r.state, r.working]; }); });
        console.log(JSON.stringify(out));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({
            "off": ["offline", false], "stale": ["stale", false], "busy": ["busy", true],
            "idle": ["online", false], "plain": ["online", false], "gone": ["offline", false],
            "was-busy": ["offline", false], "stale-busy": ["stale", false]
        }),
        "{v}"
    );
}

#[test]
fn an_unreachable_broker_is_offline_keeps_its_last_values_and_leaves_the_totals() {
    let v = run(
        "unreachable",
        r#"var g = buildGraph(data([
          { name: "up", zone: "local", pool: pool(6, 8, 12, 16), runners: [runner("a")] },
          { name: "down", zone: "lan", available: false, pool: pool(3, 4, 4, 8), runners: [runner("b")] }]));
        var down = g.machines[1];
        console.log(JSON.stringify({ state: down.state, pool: down.pool, t: g.totals }));"#,
    );
    assert_eq!(v["state"], "offline", "{v}");
    assert_eq!(
        v["pool"],
        serde_json::json!({"freeCpu": 3, "totalCpu": 4, "freeMemMb": 4096, "totalMemMb": 8192}),
        "{v}"
    );
    let t = &v["t"];
    assert_eq!(t["machinesOnline"], 1, "{v}");
    assert_eq!(t["machinesAll"], 2, "{v}");
    assert_eq!(t["runnersOnline"], 1, "{v}");
    assert_eq!(t["runnersAll"], 2, "{v}");
    assert_eq!(t["cpuFree"], 6, "{v}");
    assert_eq!(t["cpuTotal"], 8, "{v}");
}

#[test]
fn totals_sum_the_pools_not_the_runners() {
    let v = run(
        "pools",
        r#"var g = buildGraph(data([
          { name: "a", zone: "local", pool: pool(6, 8, 12, 16), runners: [runner("a1"), runner("a2")] },
          { name: "b", zone: "lan", pool: pool(2, 4, 4, 8), runners: [runner("b1")] }]));
        console.log(JSON.stringify(g.totals));"#,
    );
    assert_eq!(v["cpuFree"], 8, "{v}");
    assert_eq!(v["cpuTotal"], 12, "{v}");
    assert_eq!(v["memFreeMb"], 16384, "{v}");
    assert_eq!(v["memTotalMb"], 24576, "{v}");
}

#[test]
fn working_runners_and_waiting_orders_are_counted_in_the_totals() {
    let v = run(
        "working",
        r#"var g = buildGraph(data([
          { name: "a", zone: "local", runners: [runner("a1", { busy: true }), runner("a2", { busy: false })] },
          { name: "b", zone: "lan", available: false, runners: [runner("b1", { busy: true })] }],
          [{ list: "queued" }, { list: "queued" }, { list: "running" }, { list: "history" }]));
        console.log(JSON.stringify({ working: g.totals.working, waiting: g.totals.waiting }));"#,
    );
    assert_eq!(v, serde_json::json!({"working": 1, "waiting": 2}), "{v}");
}

#[test]
fn machine_disk_is_the_largest_free_disk_of_its_host_runners_else_of_its_containers() {
    let v = run(
        "disk",
        r#"var g = buildGraph(data([
          { name: "a", zone: "local", runners: [runner("h1", { disk: 100 }), runner("h2", { disk: 300 }),
            runner("c1", { disk: 900, env: "container" })] },
          { name: "b", zone: "lan", runners: [runner("h3"), runner("c2", { disk: 50, env: "container" })] }]));
        console.log(JSON.stringify({ a: g.machines[0].diskFreeMb, b: g.machines[1].diskFreeMb, t: g.totals.diskFreeMb }));"#,
    );
    assert_eq!(v, serde_json::json!({"a": 300, "b": 50, "t": 350}), "{v}");
}

#[test]
fn a_broker_without_runners_is_a_machine_without_columns() {
    let v = run(
        "empty",
        r#"var g = buildGraph(data([{ name: "home", zone: "local", runners: [] }]));
        var l = layoutGraph(g);
        var m = g.machines[0];
        console.log(JSON.stringify({ host: m.host, container: m.container, os: m.os, disk: m.diskFreeMb,
          w: l.boxes.home.w > 0, h: l.boxes.home.h > 0 }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"host": [], "container": [], "os": null, "disk": null, "w": true, "h": true}),
        "{v}"
    );
}

#[test]
fn older_runners_without_new_fields_give_no_undefined_or_nan() {
    let v = run(
        "older",
        r#"var d = data([{ name: "home", zone: "local", runners: [runner("old", { liveness: null, noPlatforms: true })] }]);
        d.runners[0].pool = null;
        var g = buildGraph(d);
        var l = layoutGraph(g);
        console.log(JSON.stringify({ model: bad(g, "g"), layout: bad(l, "l"), os: g.machines[0].os, pool: g.machines[0].pool }));"#,
    );
    assert_eq!(v["model"], serde_json::json!([]), "{v}");
    assert_eq!(v["layout"], serde_json::json!([]), "{v}");
    assert_eq!(v["os"], Value::Null, "{v}");
    assert_eq!(v["pool"], Value::Null, "{v}");
}

#[test]
fn layout_orders_the_rings_by_zone_and_no_two_boxes_overlap_for_twelve_machines_of_ten_runners() {
    let v = run(
        "layout",
        r#"var zones = ["local", "shared", "lan", "remote"], machines = [];
        for (var i = 0; i < 12; i++) {
          var rs = [];
          for (var j = 0; j < 10; j++) { rs.push(runner("r" + i + "-" + j, { env: j % 2 ? "container" : undefined })); }
          machines.push({ name: "m" + i, zone: i === 0 ? "local" : zones[1 + (i % 3)], runners: rs });
        }
        var g = buildGraph(data(machines));
        var l = layoutGraph(g);
        var ids = Object.keys(l.boxes), clashes = [];
        for (var a = 0; a < ids.length; a++) { for (var b = a + 1; b < ids.length; b++) {
          if (overlap(l.boxes[ids[a]], l.boxes[ids[b]])) { clashes.push([ids[a], ids[b]]); } } }
        var rx = {}; l.rings.forEach(function (r) { rx[r.zone] = r.rx; });
        console.log(JSON.stringify({ n: ids.length, clashes: clashes, rx: rx, inside: ids.every(function (k) {
          var b = l.boxes[k]; return b.x >= 0 && b.y >= 0 && b.x + b.w <= l.width && b.y + b.h <= l.height; }) }));"#,
    );
    assert_eq!(v["n"], 12, "{v}");
    assert_eq!(v["clashes"], serde_json::json!([]), "{v}");
    assert_eq!(v["inside"], true, "{v}");
    let rx = |zone: &str| {
        v["rx"][zone]
            .as_f64()
            .unwrap_or_else(|| panic!("ring {zone} in {v}"))
    };
    assert!(rx("shared") < rx("lan") && rx("lan") < rx("remote"), "{v}");
}

#[test]
fn a_runner_keeps_what_its_card_shows_and_a_container_column_names_its_os() {
    let v = run(
        "card",
        r#"var r1 = runner("a", { env: "container", platforms: ["linux"] });
        r1.caps.version = "0.15.0"; r1.caps.tags = ["gradle"]; r1.caps.max_job_timeout_s = 3600; r1.last_seen = 1700000000000;
        var g = buildGraph(data([{ name: "home", zone: "local", runners: [r1] }]));
        var m = g.machines[0], c = m.container[0];
        console.log(JSON.stringify({ version: c.version, tags: c.tags, timeout: c.maxJobTimeoutS, seen: c.lastSeen, os: m.containerOs }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"version": "0.15.0", "tags": ["gradle"], "timeout": 3600, "seen": 1700000000000u64, "os": "linux"}),
        "{v}"
    );
}

#[test]
fn a_runner_names_its_os_itself_before_the_platforms_it_declares() {
    let v = run(
        "own-os",
        r#"var g = buildGraph(data([
          { name: "a", zone: "local", runners: [runner("h1", { os: "Debian GNU/Linux 12 (bookworm)", platforms: ["ci"] }),
            runner("c1", { env: "container", os: "Alpine Linux v3.20", platforms: [] })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ host: m.host[0].os, box: m.container[0].os, m: m.os, c: m.containerOs }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"host": "Debian GNU/Linux 12 (bookworm)", "box": "Alpine Linux v3.20",
            "m": "Debian GNU/Linux 12 (bookworm)", "c": "Alpine Linux v3.20"}),
        "{v}"
    );
}

#[test]
fn a_machine_of_containers_only_shows_the_os_and_the_disk_of_its_containers() {
    let v = run(
        "box-only",
        r#"var g = buildGraph(data([
          { name: "a", zone: "lan", runners: [runner("c1", { env: "container", os: "Alpine Linux v3.20", disk: 500, platforms: [] })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ os: m.os, disk: m.diskFreeMb, total: g.totals.diskFreeMb }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"os": "Alpine Linux v3.20", "disk": 500, "total": 500}),
        "{v}"
    );
}

#[test]
fn a_machine_takes_its_os_from_the_first_runner_that_reports_one() {
    let v = run(
        "mixed-os",
        r#"var g = buildGraph(data([
          { name: "a", zone: "local", runners: [runner("old1", { noPlatforms: true }), runner("new1", { os: "Debian GNU/Linux 12 (bookworm)" }),
            runner("oldc", { env: "container", noPlatforms: true }), runner("newc", { env: "container", os: "Alpine Linux v3.20" })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ os: m.os, box: m.containerOs }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"os": "Debian GNU/Linux 12 (bookworm)", "box": "Alpine Linux v3.20"}),
        "{v}"
    );
}

#[test]
fn a_runner_shows_its_tags_cut_after_four_with_the_rest_counted() {
    let v = run(
        "tags",
        r#"var few = runner("a"); few.caps.tags = ["node", "cargo"];
        var many = runner("b"); many.caps.tags = ["z", "y", "x", "w", "v", "u"];
        var none = runner("c");
        var g = buildGraph(data([{ name: "home", zone: "local", runners: [few, many, none] }]));
        var h = g.machines[0].host;
        console.log(JSON.stringify({ few: h[0].tagsText, many: h[1].tagsText, manyAll: h[1].tags.length, none: h[2].tagsText }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"few": "cargo, node", "many": "u, v, w, x +2", "manyAll": 6, "none": "no tags"}),
        "{v}"
    );
}

#[test]
fn a_runner_lists_its_secrets_by_name_with_their_source_and_state_and_its_job_env_names() {
    let v = run(
        "secrets",
        r#"var r1 = runner("a");
        r1.caps.secrets = { signing: { source: "file", set: true }, registry: { source: "env", set: false, checked_at: 1700000000000 }, vault: { source: "keychain", set: false } };
        r1.caps.job_env = ["JAVA_HOME", "ANDROID_HOME"];
        var old = runner("b");
        var g = buildGraph(data([{ name: "home", zone: "local", runners: [r1, old] }]));
        var h = g.machines[0].host;
        console.log(JSON.stringify({ secrets: h[0].secrets, env: h[0].jobEnv, oldSecrets: h[1].secrets, oldEnv: h[1].jobEnv }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"secrets": ["registry (env, not set, checked 22:13:20Z)", "signing (file, set)", "vault (keychain, not checked)"], "env": ["ANDROID_HOME", "JAVA_HOME"], "oldSecrets": [], "oldEnv": []}),
        "{v}"
    );
}

#[test]
fn a_runner_offline_for_seven_days_is_hidden_and_counted_until_all_are_asked_for() {
    let v = run(
        "long-offline",
        r#"var day = 86400;
        var m = [{ name: "home", zone: "local", runners: [
          runner("up"), runner("recent", { online: false, silent: 6 * day }),
          runner("edge", { online: false, silent: 7 * day }), runner("gone", { online: false, silent: 30 * day }),
          runner("stale", { liveness: "stale", silent: 30 * day }), runner("unknown", { online: false })] }];
        var hidden = buildGraph(data(m)), all = buildGraph(data(m), { showAll: true });
        console.log(JSON.stringify({ shown: names(hidden.machines[0].host), hiddenCount: hidden.totals.hiddenOffline,
          runnersAll: hidden.totals.runnersAll, machineHidden: hidden.machines[0].hidden,
          all: names(all.machines[0].host), allHidden: all.totals.hiddenOffline, allRunners: all.totals.runnersAll }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({
            "shown": ["up", "recent", "stale", "unknown"], "hiddenCount": 2, "runnersAll": 4, "machineHidden": 2,
            "all": ["up", "recent", "edge", "gone", "stale", "unknown"], "allHidden": 0, "allRunners": 6
        }),
        "{v}"
    );
}

#[test]
fn the_last_known_runners_of_an_unreachable_machine_are_never_hidden_as_long_offline() {
    let v = run(
        "long-offline-down",
        r#"var g = buildGraph(data([{ name: "far", zone: "remote", available: false,
          runners: [runner("old", { online: false, silent: 30 * 86400 })] }]));
        console.log(JSON.stringify({ shown: names(g.machines[0].host), hidden: g.totals.hiddenOffline }));"#,
    );
    assert_eq!(v, serde_json::json!({"shown": ["old"], "hidden": 0}), "{v}");
}

#[test]
fn a_broker_counts_the_orders_queued_on_it() {
    let v = run(
        "queue",
        r#"var jobs = [{ list: "queued", broker: "home" }, { list: "queued", broker: "home" }, { list: "queued", broker: "far" },
          { list: "running", broker: "home" }, { list: "history", broker: "home" }];
        var g = buildGraph(data([{ name: "home", zone: "local" }, { name: "far", zone: "remote" }, { name: "idle", zone: "lan" }], jobs));
        console.log(JSON.stringify(g.machines.map(function (m) { return [m.broker, m.queue]; })));"#,
    );
    assert_eq!(
        v,
        serde_json::json!([["home", 2], ["far", 1], ["idle", 0]]),
        "{v}"
    );
}

#[test]
fn the_machine_has_its_outbox() {
    let v = run(
        "outbox",
        r#"var d = data([{ name: "home", zone: "local", outbox: 3 }, { name: "far", zone: "remote" }]);
        d.runners.push({ broker: "orphan", stale: false, pool: pool(1, 1, 1, 1), runners: [] });
        var g = buildGraph(d);
        console.log(JSON.stringify(g.machines.map(function (m) { return [m.broker, m.outbox]; })));"#,
    );
    assert_eq!(
        v,
        serde_json::json!([["home", 3], ["far", 0], ["orphan", null]]),
        "{v}"
    );
}

#[test]
fn a_runner_with_programs_not_found_has_a_warning_and_one_without_tags_says_no_tags() {
    let v = run(
        "warn",
        r#"var missing = runner("missing"); missing.caps.programs_missing = ["adb"];
        var unmet = runner("unmet"); unmet.unmet = ["free disk 1 GB is below min_free_disk_mb 10240"];
        var fine = runner("fine"); fine.caps.tags = ["gradle"]; fine.caps.programs_missing = [];
        var old = runner("old");
        var g = buildGraph(data([{ name: "home", zone: "local", runners: [missing, unmet, fine, old] }]));
        var out = {};
        g.machines[0].host.forEach(function (r) { out[r.name] = [r.warn, r.tagsText]; });
        console.log(JSON.stringify(out));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({
            "missing": [true, "no tags"], "unmet": [true, "no tags"],
            "fine": [false, "gradle"], "old": [false, "no tags"]
        }),
        "{v}"
    );
}

#[test]
fn a_name_filter_hides_machines_and_runners_that_do_not_match() {
    let v = run(
        "filter",
        r#"var m = [
          { name: "home", zone: "local", runners: [runner("a-build"), runner("b-test", { env: "container" })] },
          { name: "far", zone: "remote", runners: [runner("x-BUILD"), runner("x-test")] },
          { name: "lan1", zone: "lan", runners: [runner("y")] }];
        var shown = function (g) { return g.machines.map(function (x) { return [x.broker, names(x.host.concat(x.container))]; }); };
        var all = buildGraph(data(m));
        var build = buildGraph(data(m), { query: "Build" });
        var machine = buildGraph(data(m), { query: "lan1" });
        var none = buildGraph(data(m), { query: "nothing" });
        console.log(JSON.stringify({ all: shown(all), build: shown(build), machine: shown(machine), none: shown(none),
          centre: build.centre, totals: build.totals.runnersAll === all.totals.runnersAll,
          layout: Object.keys(layoutGraph(build).boxes) }));"#,
    );
    assert_eq!(
        v["build"],
        serde_json::json!([["home", ["a-build"]], ["far", ["x-BUILD"]]]),
        "{v}"
    );
    assert_eq!(
        v["machine"],
        serde_json::json!([["home", []], ["lan1", ["y"]]]),
        "the hub stays in the centre: {v}"
    );
    assert_eq!(v["none"], serde_json::json!([["home", []]]), "{v}");
    assert_eq!(v["centre"], "home", "{v}");
    assert_eq!(v["totals"], true, "the tiles count every runner: {v}");
    assert_eq!(v["layout"], serde_json::json!(["home", "far"]), "{v}");
    assert_eq!(v["all"].as_array().unwrap().len(), 3, "{v}");
}

#[test]
fn filters_narrow_the_machines_and_keep_the_centre() {
    let v = run(
        "filters",
        r#"var make = function () { return data([
            { name: "home", zone: "local", runners: [runner("a")] },
            { name: "vps", runners: [runner("b", { busy: true }), runner("c")] },
            { name: "off", available: false, runners: [runner("d")] }]); };
        var see = function (o) {
          var g = buildGraph(make(), o);
          return { hidden: g.hidden, machines: g.machines.map(function (m) { return [m.broker, m.matched, names(m.host)]; }), runners: g.totals.runnersAll };
        };
        console.log(JSON.stringify({ all: see({ brokers: [], zone: "", state: "" }), vps: see({ brokers: ["vps"] }),
          busy: see({ state: "busy" }), off: see({ zone: "remote", brokers: ["off"] }) }));"#,
    );
    assert_eq!(v["all"]["hidden"], 0, "{v}");
    assert_eq!(
        v["vps"]["machines"],
        serde_json::json!([["home", false, []], ["vps", true, ["b", "c"]]]),
        "{v}"
    );
    assert_eq!(v["vps"]["hidden"], 4, "{v}");
    assert_eq!(v["vps"]["runners"], 4, "totals stay unfiltered: {v}");
    assert_eq!(
        v["busy"]["machines"],
        serde_json::json!([["home", false, []], ["vps", false, ["b"]]]),
        "{v}"
    );
    assert_eq!(v["busy"]["hidden"], 6, "{v}");
    assert_eq!(
        v["off"]["machines"],
        serde_json::json!([["home", false, []], ["off", true, ["d"]]]),
        "{v}"
    );
}

const FLEET: &str = r#"function fleet(extra) {
  var three = function (p) { return [runner(p + "1"), runner(p + "2"), runner(p + "3")]; };
  var vps3 = three("c");
  for (var i = 0; i < extra; i++) vps3.push(runner("gh" + i, { kind: "unmanaged" }));
  return buildGraph(data([{ name: "hub", zone: "local", runners: three("a") }, { name: "Honor8x", zone: "lan", runners: [runner("h")] },
    { name: "vps2", zone: "remote", runners: three("b") }, { name: "vps3", zone: "remote", runners: vps3 }]));
}
"#;

#[test]
fn every_ring_hugs_its_cards() {
    let v = run(
        "hug",
        &format!(
            r#"{FLEET}
        var g = fleet(9), l = layoutGraph(g), keys = Object.keys(l.boxes), clashes = [], far = [];
        var gap = function (a, b) {{ return Math.max(a.x - (b.x + b.w), b.x - (a.x + a.w), a.y - (b.y + b.h), b.y - (a.y + a.h)); }};
        keys.forEach(function (a, i) {{ keys.slice(i + 1).forEach(function (b) {{ if (overlap(l.boxes[a], l.boxes[b])) clashes.push([a, b]); }}); }});
        l.rings.forEach(function (r) {{
          var own = g.machines.filter(function (m) {{ return m.broker !== g.centre && m.zone === r.zone; }});
          var best = Math.min.apply(null, own.map(function (m) {{
            return Math.min.apply(null, keys.filter(function (k) {{ return k !== m.broker; }}).map(function (k) {{ return gap(l.boxes[m.broker], l.boxes[k]); }}));
          }}));
          if (!(best <= 24)) far.push([r.zone, best]);
        }});
        var covered = l.rings.filter(function (r) {{
          var at = {{ x: r.lx, y: r.ly - 6, w: 1, h: 1 }};
          return !(r.lx >= 0 && r.ly >= 0) || keys.some(function (k) {{ return overlap(at, l.boxes[k]); }});
        }}).map(function (r) {{ return r.zone; }});
        console.log(JSON.stringify({{ rings: l.rings.length, clashes: clashes, far: far, covered: covered, width: l.width, height: l.height }}));"#
        ),
    );
    assert_eq!(v["rings"], 2, "{v}");
    assert_eq!(v["clashes"], serde_json::json!([]), "{v}");
    assert_eq!(v["far"], serde_json::json!([]), "{v}");
    assert_eq!(
        v["covered"],
        serde_json::json!([]),
        "a ring label is under a card: {v}"
    );
    assert!(v["width"].as_f64().unwrap() <= 1400.0, "{v}");
    assert!(v["height"].as_f64().unwrap() <= 1100.0, "{v}");
}

#[test]
fn neighbouring_zone_rings_are_clearly_apart() {
    let v = run(
        "ring-gap",
        &format!(
            r#"{FLEET}
        var one = function (name, zone) {{ return {{ name: name, zone: zone, runners: [runner(name + "-r")] }}; }};
        var five = buildGraph(data([one("hub", "local"), one("macmini", "lan"), one("Honor8x", "lan"), one("vps", "remote"), one("vps2", "remote")]));
        var three = buildGraph(data([one("hub", "local"), one("docker", "shared"), one("macmini", "lan"), one("vps", "remote")]));
        var gaps = [fleet(9), five, three].map(function (g) {{
          var r = layoutGraph(g).rings;
          return r.slice(1).map(function (ring, i) {{ return [ring.rx - r[i].rx, ring.ry - r[i].ry]; }});
        }});
        console.log(JSON.stringify(gaps));"#
        ),
    );
    let gaps: Vec<(f64, f64)> = v
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| serde_json::from_value::<Vec<(f64, f64)>>(g.clone()).unwrap())
        .collect();
    assert_eq!(gaps.len(), 4, "{v}");
    assert!(
        gaps.iter().all(|&(rx, ry)| rx >= 40.0 && ry >= 24.0 - 1e-9),
        "{v}"
    );
}

#[test]
fn unmanaged_runners_take_one_line_until_opened() {
    let v = run(
        "unmanaged-height",
        &format!(
            r#"{FLEET}
        var h = function (extra, open) {{ return layoutGraph(fleet(extra), open).boxes.vps3.h; }};
        console.log(JSON.stringify({{ plain: h(0), closed: h(9), opened: h(9, {{ vps3: true }}) }}));"#
        ),
    );
    let at = |k: &str| v[k].as_f64().unwrap();
    assert_eq!(at("closed"), at("plain") + 24.0, "{v}");
    assert_eq!(at("opened"), at("closed") + 9.0 * 60.0, "{v}");
}

#[test]
fn the_view_fits_zooms_and_pans() {
    let v = run(
        "view",
        r#"console.log(JSON.stringify({ big: graphFit(2000, 1000, 1000, 800), small: graphFit(400, 300, 1000, 800),
          zoom: graphZoom({ k: 0.5, x: 0, y: 150 }, 2, 500, 400), top: graphZoom({ k: 2, x: 0, y: 0 }, 10, 0, 0).k,
          bottom: graphZoom({ k: 0.1, x: 0, y: 0 }, 0.1, 0, 0).k, pan: graphPan({ k: 1, x: 5, y: 5 }, 10, -5) }));"#,
    );
    let view = |name: &str| {
        let at = |key: &str| v[name][key].as_f64().unwrap();
        (at("k"), at("x"), at("y"))
    };
    assert_eq!(view("big"), (0.5, 0.0, 150.0), "{v}");
    assert_eq!(view("small"), (1.0, 300.0, 250.0), "{v}");
    assert_eq!(view("zoom"), (1.0, -500.0, -100.0), "{v}");
    assert_eq!(view("pan"), (1.0, 15.0, 0.0), "{v}");
    assert_eq!(v["top"].as_f64(), Some(3.0), "{v}");
    assert_eq!(v["bottom"].as_f64(), Some(0.05), "{v}");
}

#[test]
fn a_machine_takes_its_os_and_disk_from_managed_runners_only() {
    let v = run(
        "unmanaged-host",
        r#"var held = runner("gh", { kind: "unmanaged", noPlatforms: true, disk: 0 });
        var g = buildGraph(data([{ name: "home", zone: "local", runners: [
          held, runner("a", { env: "container", os: "Debian GNU/Linux 12 (bookworm)", disk: 4096 })] }]));
        var m = g.machines[0];
        console.log(JSON.stringify({ os: m.os, disk: m.diskFreeMb }));"#,
    );
    assert_eq!(
        v,
        serde_json::json!({"os": "Debian GNU/Linux 12 (bookworm)", "disk": 4096}),
        "{v}"
    );
}

#[test]
fn ring_labels_do_not_lie_on_each_other() {
    let v = run(
        "ring-labels",
        r#"var box = [runner("a", { env: "container" }), runner("b", { env: "container" })];
        var g = buildGraph(data([{ name: "local", zone: "local", runners: box },
          { name: "vps1", zone: "lan", runners: box.slice() }, { name: "vps2", zone: "remote", runners: box.slice() }]));
        var r = layoutGraph(g).rings;
        console.log(JSON.stringify({ n: r.length, dx: Math.abs(r[0].lx - r[1].lx), dy: Math.abs(r[0].ly - r[1].ly) }));"#,
    );
    assert_eq!(v["n"], 2, "{v}");
    assert!(
        v["dx"].as_f64().unwrap() >= 50.0 || v["dy"].as_f64().unwrap() >= 14.0,
        "{v}"
    );
}

var GRAPH_ZONES = ["shared", "lan", "remote"];
var GRAPH_TAGS_SHOWN = 4;
var GRAPH_LONG_OFFLINE_S = 7 * 24 * 3600;
var GRAPH_RING = { shared: 260, lan: 340, remote: 420 };
var GRAPH_ANGLE = { shared: -62, lan: 18, remote: -138 };
var GRAPH_CARD = { runnerW: 200, runnerH: 52, head: 94, section: 18, pad: 10, gap: 8, minW: 260, margin: 12 };

function graphZone(zone) {
  return zone === "local" || zone === "shared" || zone === "lan" ? zone : "remote";
}

function graphState(r, reachable) {
  if (!reachable) return "offline";
  if (r.liveness === "stale") return "stale";
  var heard = r.liveness === "online" || (r.liveness !== "offline" && r.online);
  if (!heard) return "offline";
  return r.busy === true ? "busy" : "online";
}

function graphLongOffline(r) {
  var gone = r.liveness === "offline" || (r.liveness !== "online" && r.liveness !== "stale" && !r.online);
  return gone && typeof r.silent_for_s === "number" && r.silent_for_s >= GRAPH_LONG_OFFLINE_S;
}

function graphPool(p) {
  if (!p) return null;
  return {
    freeCpu: p.total_cpu - p.used_cpu,
    totalCpu: p.total_cpu,
    freeMemMb: p.total_mem_mb - p.used_mem_mb,
    totalMemMb: p.total_mem_mb
  };
}

function graphTags(tags, shown) {
  var cut = tags.slice(0, shown), more = tags.length - cut.length;
  return cut.join(", ") + (more > 0 ? " +" + more : "");
}

function graphSecrets(map) {
  return Object.keys(map || {}).sort().map(function (name) {
    var s = map[name] || {};
    var state = s.source === "keychain" ? "not checked" : (s.set ? "set" : "not set");
    var at = s.checked_at && s.source !== "keychain" ? ", checked " + new Date(s.checked_at).toISOString().slice(11, 19) + "Z" : "";
    return name + " (" + (s.source || "?") + ", " + state + at + ")";
  });
}

function graphRunner(r, reachable) {
  var caps = r.caps || {};
  var platforms = (caps.platforms || []).join("/");
  var state = graphState(r, reachable);
  return {
    name: r.name,
    state: state,
    working: state === "busy",
    version: caps.version || null,
    tags: (caps.tags || []).slice().sort(),
    tagsText: r.kind === "unmanaged" ? "" : (caps.tags || []).length ? graphTags((caps.tags || []).slice().sort(), GRAPH_TAGS_SHOWN) : "no tags",
    warn: (caps.programs_missing || []).length > 0 || (r.unmet || []).length > 0,
    secrets: graphSecrets(caps.secrets),
    jobEnv: (caps.job_env || []).slice().sort(),
    maxJobTimeoutS: typeof caps.max_job_timeout_s === "number" ? caps.max_job_timeout_s : null,
    lastSeen: r.last_seen || null,
    cpu: typeof caps.cpu === "number" ? caps.cpu : null,
    memMb: typeof caps.mem_mb === "number" ? caps.mem_mb : null,
    diskMb: typeof caps.disk_mb === "number" ? caps.disk_mb : null,
    os: caps.os || platforms || null,
    caps_os: caps.os || null,
    zone: r.zone || null,
    kind: r.kind || null,
    unmanaged: r.kind === "unmanaged" && r.unmanaged ? { state: r.unmanaged.state, seen: !!r.unmanaged.hooks_seen_at } : null,
    longOffline: reachable && graphLongOffline(r)
  };
}

function graphMachine(name, entry, jobs, showAll) {
  var status = entry.status, group = entry.group;
  var reachable = (status ? status.available !== false : true) && !(group && group.stale);
  var m = {
    broker: name,
    zone: graphZone(status && status.zone),
    state: reachable ? "online" : "offline",
    note: group && group.note ? group.note : null,
    pool: graphPool(group && group.pool),
    queue: jobs.filter(function (j) { return j.list === "queued" && j.broker === name; }).length,
    outbox: status && typeof status.outbox === "number" ? status.outbox : null,
    version: status && status.version ? status.version : null,
    diskFreeMb: null,
    os: null,
    containerOs: null,
    roles: ["broker"],
    hidden: 0,
    matched: true,
    host: [],
    container: []
  };
  ((group && group.runners) || []).forEach(function (r) {
    var run = graphRunner(r, reachable);
    if (run.longOffline && !showAll) { m.hidden += 1; return; }
    var inBox = r.caps && r.caps.environment === "container";
    (inBox ? m.container : m.host).push(run);
  });
  var firstOs = function (runners) {
    for (var i = 0; i < runners.length; i++) { if (runners[i].caps_os) return runners[i].caps_os; }
    return runners.length ? runners[0].os : null;
  };
  m.containerOs = m.container.length ? firstOs(m.container) : null;
  m.os = m.host.length ? firstOs(m.host) : m.containerOs;
  [m.host, m.container].forEach(function (runners) {
    if (m.diskFreeMb !== null) return;
    runners.forEach(function (r) {
      if (r.diskMb !== null && (m.diskFreeMb === null || r.diskMb > m.diskFreeMb)) m.diskFreeMb = r.diskMb;
    });
  });
  return m;
}

function graphTotals(machines, jobs) {
  var t = { runnersOnline: 0, runnersAll: 0, machinesOnline: 0, machinesAll: machines.length,
    cpuFree: 0, cpuTotal: 0, memFreeMb: 0, memTotalMb: 0, diskFreeMb: 0, working: 0, hiddenOffline: 0,
    waiting: jobs.filter(function (j) { return j.list === "queued"; }).length };
  machines.forEach(function (m) {
    var runners = m.host.concat(m.container);
    t.runnersAll += runners.length;
    t.hiddenOffline += m.hidden;
    if (m.state !== "online") return;
    t.machinesOnline += 1;
    if (m.pool) {
      t.cpuFree += m.pool.freeCpu; t.cpuTotal += m.pool.totalCpu;
      t.memFreeMb += m.pool.freeMemMb; t.memTotalMb += m.pool.totalMemMb;
    }
    if (m.diskFreeMb !== null) t.diskFreeMb += m.diskFreeMb;
    runners.forEach(function (r) {
      if (r.state === "online" || r.state === "busy") t.runnersOnline += 1;
      if (r.working) t.working += 1;
    });
  });
  return t;
}

function buildGraph(data, opts) {
  var showAll = !!(opts && opts.showAll);
  var byName = {}, order = [];
  (data.brokers || []).forEach(function (b) { byName[b.name] = { status: b, group: null }; order.push(b.name); });
  (data.runners || []).forEach(function (g) {
    if (!byName[g.broker]) { byName[g.broker] = { status: null, group: g }; order.push(g.broker); } else { byName[g.broker].group = g; }
  });
  var machines = order.map(function (name) { return graphMachine(name, byName[name], data.jobs || [], showAll); });
  var centre = null;
  machines.forEach(function (m) { if (centre === null && m.zone === "local") centre = m.broker; });
  machines.forEach(function (m) { if (m.broker === centre) m.roles.push("hub"); });
  var totals = graphTotals(machines, data.jobs || []);
  var narrowed = graphNarrow(machines, centre, opts || {});
  return { centre: centre, machines: graphFilter(narrowed.machines, centre, opts && opts.query), totals: totals, hidden: narrowed.hidden };
}

function graphNarrow(machines, centre, opts) {
  var brokers = opts.brokers || [], zone = opts.zone || "", state = opts.state || "", hidden = 0;
  var kept = machines.filter(function (m) {
    var chosen = !brokers.length || brokers.indexOf(m.broker) >= 0;
    var keep = function (r) {
      var passes = chosen && (!zone || (r.zone || m.zone) === zone) && (!state || r.state === state);
      if (!passes) hidden += 1;
      return passes;
    };
    m.matched = chosen && (!zone || m.zone === zone) && (!state || m.state === state);
    if (!m.matched) hidden += 1;
    m.host = m.host.filter(keep);
    m.container = m.container.filter(keep);
    return m.matched || m.broker === centre || m.host.length + m.container.length > 0;
  });
  return { machines: kept, hidden: hidden };
}

function graphFilter(machines, centre, query) {
  var q = (query || "").toLowerCase();
  if (!q) return machines;
  var has = function (name) { return name.toLowerCase().indexOf(q) >= 0; };
  var keep = function (r) { return has(r.name); };
  return machines.filter(function (m) {
    if (has(m.broker)) return true;
    m.host = m.host.filter(keep);
    m.container = m.container.filter(keep);
    return m.broker === centre || m.host.length + m.container.length > 0;
  });
}

function graphSize(m) {
  var c = GRAPH_CARD, cols = (m.host.length ? 1 : 0) + (m.container.length ? 1 : 0);
  var rows = Math.max(m.host.length, m.container.length);
  return {
    w: Math.max(c.minW, cols * (c.runnerW + c.gap) - c.gap + 2 * c.pad),
    h: c.head + (rows ? c.section + rows * (c.runnerH + c.gap) - c.gap : 0) + c.pad
  };
}

function graphClash(a, b) {
  var g = GRAPH_CARD.margin;
  return a.x < b.x + b.w + g && b.x < a.x + a.w + g && a.y < b.y + b.h + g && b.y < a.y + a.h + g;
}

function graphPlace(list, sizes, zone, scale) {
  var rx = GRAPH_RING[zone] * 1.45 * scale, ry = GRAPH_RING[zone] * 0.85 * scale;
  return list.map(function (m, i) {
    var a = (GRAPH_ANGLE[zone] + i * 360 / list.length) * Math.PI / 180, s = sizes[m.broker];
    return { broker: m.broker, x: Math.cos(a) * rx - s.w / 2, y: Math.sin(a) * ry - s.h / 2, w: s.w, h: s.h };
  });
}

function layoutGraph(model) {
  var sizes = {}, boxes = {}, placed = [], rings = [], reach = 0;
  model.machines.forEach(function (m) { sizes[m.broker] = graphSize(m); });
  if (model.centre !== null) {
    var s = sizes[model.centre], c = { broker: model.centre, x: -s.w / 2, y: -s.h / 2, w: s.w, h: s.h };
    boxes[c.broker] = c; placed.push(c);
  }
  GRAPH_ZONES.forEach(function (zone) {
    var list = model.machines.filter(function (m) {
      return m.broker !== model.centre && (m.zone === zone || (zone === "shared" && m.zone === "local"));
    });
    if (!list.length) return;
    var scale = Math.max(1, reach * 1.12 / (GRAPH_RING[zone] * 1.45)), tries = 0, put;
    do {
      put = graphPlace(list, sizes, zone, scale);
      var clash = put.some(function (b, i) {
        return placed.some(function (p) { return graphClash(b, p); }) ||
          put.some(function (o, j) { return j > i && graphClash(b, o); });
      });
      if (clash) scale *= 1.12;
      tries += 1;
    } while (clash && tries < 80);
    put.forEach(function (b) { boxes[b.broker] = b; placed.push(b); });
    reach = GRAPH_RING[zone] * 1.45 * scale;
    rings.push({ zone: zone, cx: 0, cy: 0, rx: reach, ry: GRAPH_RING[zone] * 0.85 * scale });
  });
  var lo = { x: 0, y: 0 }, hi = { x: 0, y: 0 };
  placed.forEach(function (b) {
    lo.x = Math.min(lo.x, b.x); lo.y = Math.min(lo.y, b.y);
    hi.x = Math.max(hi.x, b.x + b.w); hi.y = Math.max(hi.y, b.y + b.h);
  });
  rings.forEach(function (r) {
    lo.x = Math.min(lo.x, -r.rx); lo.y = Math.min(lo.y, -r.ry);
    hi.x = Math.max(hi.x, r.rx); hi.y = Math.max(hi.y, r.ry);
  });
  var pad = 24, dx = pad - lo.x, dy = pad - lo.y, out = {};
  Object.keys(boxes).forEach(function (k) {
    var b = boxes[k]; out[k] = { x: b.x + dx, y: b.y + dy, w: b.w, h: b.h };
  });
  return {
    width: hi.x - lo.x + 2 * pad,
    height: hi.y - lo.y + 2 * pad,
    centre: { x: dx, y: dy },
    rings: rings.map(function (r) { return { zone: r.zone, cx: dx, cy: dy, rx: r.rx, ry: r.ry }; }),
    boxes: out
  };
}

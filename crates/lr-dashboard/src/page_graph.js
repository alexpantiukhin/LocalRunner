var GRAPH_ZONES = ["shared", "lan", "remote"];
var GRAPH_TAGS_SHOWN = 4;
var GRAPH_LONG_OFFLINE_S = 7 * 24 * 3600;
var GRAPH_CARD = { runnerW: 200, runnerH: 52, head: 94, section: 18, more: 24, ringStep: 4, ringGap: 40, pad: 10, gap: 8, minW: 260, margin: 12 };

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
    unmanaged: r.kind === "unmanaged" && r.unmanaged ? { state: r.unmanaged.state, seen: !!r.unmanaged.hooks_seen_at, frozen: r.unmanaged.freeze === "frozen" || r.unmanaged.freeze === "left_frozen" } : null,
    longOffline: reachable && graphLongOffline(r)
  };
}

function graphMachine(name, entry, jobs, showAll) {
  var status = entry.status, group = entry.group;
  var reachable = (status ? status.available !== false : true) && !(group && group.stale && !group.pending);
  var m = {
    broker: name,
    zone: graphZone(status && status.zone),
    state: reachable ? "online" : "offline",
    note: group && group.note ? group.note : null,
    pool: graphPool(group && !(group.pending && !group.runners.length) && group.pool),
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
  var host = m.host.filter(graphManaged), container = m.container.filter(graphManaged);
  m.containerOs = container.length ? firstOs(container) : null;
  m.os = host.length ? firstOs(host) : m.containerOs;
  [host, container].forEach(function (runners) {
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

function graphUnmanaged(r) {
  return r.kind === "unmanaged";
}

function graphManaged(r) {
  return r.kind !== "unmanaged";
}

function graphSize(m, open) {
  var c = GRAPH_CARD, host = m.host.filter(graphManaged), container = m.container.filter(graphManaged);
  var cols = (host.length ? 1 : 0) + (container.length ? 1 : 0), rows = Math.max(host.length, container.length);
  var other = m.host.length + m.container.length - host.length - container.length;
  return {
    w: Math.max(c.minW, cols * (c.runnerW + c.gap) - c.gap + 2 * c.pad),
    h: c.head + (rows ? c.section + rows * (c.runnerH + c.gap) - c.gap : 0) +
      (other ? c.more + (open ? other * (c.runnerH + c.gap) : 0) : 0) + c.pad
  };
}

function graphClash(a, b) {
  var g = GRAPH_CARD.margin;
  return a.x < b.x + b.w + g && b.x < a.x + a.w + g && a.y < b.y + b.h + g && b.y < a.y + a.h + g;
}

function graphPlace(list, sizes, angles, rx) {
  return list.map(function (m) {
    var a = angles[m.broker], s = sizes[m.broker];
    return { broker: m.broker, x: Math.cos(a) * rx - s.w / 2, y: Math.sin(a) * rx * 0.6 - s.h / 2, w: s.w, h: s.h };
  });
}

function graphFit(w, h, vw, vh) {
  var k = Math.min(1, vw / w, vh / h);
  return { k: k, x: (vw - w * k) / 2, y: (vh - h * k) / 2 };
}

function graphZoom(view, factor, cx, cy) {
  var k = Math.min(3, Math.max(0.05, view.k * factor)), r = k / view.k;
  return { k: k, x: cx - (cx - view.x) * r, y: cy - (cy - view.y) * r };
}

function graphPan(view, dx, dy) {
  return { k: view.k, x: view.x + dx, y: view.y + dy };
}

function layoutGraph(model, open) {
  var sizes = {}, boxes = {}, placed = [], rings = [], angles = {}, rx = 0;
  model.machines.forEach(function (m) { sizes[m.broker] = graphSize(m, !!(open && open[m.broker])); });
  if (model.centre !== null) {
    var s = sizes[model.centre], c = { broker: model.centre, x: -s.w / 2, y: -s.h / 2, w: s.w, h: s.h };
    boxes[c.broker] = c; placed.push(c);
  }
  var lists = GRAPH_ZONES.map(function (zone) {
    return {
      zone: zone,
      list: model.machines.filter(function (m) {
        return m.broker !== model.centre && (m.zone === zone || (zone === "shared" && m.zone === "local"));
      })
    };
  }).filter(function (ring) { return ring.list.length; });
  var around = lists.reduce(function (all, ring) { return all.concat(ring.list); }, []);
  around.forEach(function (m, i) { angles[m.broker] = i * 2 * Math.PI / around.length; });
  lists.forEach(function (ring) {
    var put, clash;
    if (rings.length) rx += GRAPH_CARD.ringGap - GRAPH_CARD.ringStep;
    do {
      rx += GRAPH_CARD.ringStep;
      put = graphPlace(ring.list, sizes, angles, rx);
      clash = put.some(function (b, i) {
        return placed.some(function (p) { return graphClash(b, p); }) ||
          put.some(function (o, j) { return j > i && graphClash(b, o); });
      });
    } while (clash);
    put.forEach(function (b) { boxes[b.broker] = b; placed.push(b); });
    rings.push({ zone: ring.zone, cx: 0, cy: 0, rx: rx, ry: rx * 0.6 });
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
  var spots = [0, -90, 90, 180, -45, 45, -135, 135, -67, 67, -112, 112, -22, 22, -157, 157];
  var taken = [];
  var label = function (r) {
    var at = spots.map(function (deg) {
      var a = deg * Math.PI / 180;
      return { x: dx + r.rx * Math.cos(a), y: dy + r.ry * Math.sin(a) - 6 };
    });
    var free = at.filter(function (p) {
      var text = { x: p.x - 25, y: p.y - 14, w: 50, h: 18 };
      return !Object.keys(out).some(function (k) { return graphClash(text, out[k]); }) &&
        !taken.some(function (o) { return Math.abs(o.x - p.x) < 50 && Math.abs(o.y - p.y) < 18; });
    });
    var put = free[0] || at[0];
    taken.push(put);
    return put;
  };
  return {
    width: hi.x - lo.x + 2 * pad,
    height: hi.y - lo.y + 2 * pad,
    centre: { x: dx, y: dy },
    rings: rings.map(function (r) {
      var p = label(r);
      return { zone: r.zone, cx: dx, cy: dy, rx: r.rx, ry: r.ry, lx: p.x, ly: p.y };
    }),
    boxes: out
  };
}

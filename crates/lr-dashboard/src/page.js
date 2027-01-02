(function () {
  "use strict";
  var $ = function (id) { return document.getElementById(id); };
  var config = JSON.parse($("lr-config").textContent);
  var csrf = document.querySelector('meta[name="lr-csrf"]').getAttribute("content");
  var params = new URLSearchParams(location.search);
  var S = {
    data: JSON.parse($("lr-data").textContent), tab: "queue", sort: { col: "", dir: 1 },
    sel: -1, hp: { offset: 0, limit: 20 }, snapN: 0, shownN: 0, shownQuery: "", shownFilters: "", failedQuery: "", brokerKey: "", open: null, nodeQuery: "", nodeBrokers: [], nodeZone: "", nodeState: "", openUnmanaged: {}, closedInSearch: {}, toggles: {}, awaiting: [], view: null, full: false, graph: null, log: "", logGen: 0, stick: false, pf: { page: null, project: "", error: "", editing: false, editedPage: null, swapping: false, n: 0, sort: { col: "name", dir: 1 }, filters: {} }, step: "", stepAuto: true, as: params.get("as") || "", showOld: false,
    speed: { table: null, asked: false, busy: false, editing: "", typed: "", error: "" },
    load: { report: null, error: "", asking: false, again: [], n: 0, v: 1, drawn: 0, open: {}, seen: { broker: [], runner: [], client: [] } }
  };
  var FILTERS = ["text", "project", "source", "label", "runner", "zone", "broker", "period", "result"];
  var FINAL = ["passed", "failed", "timeout", "cancelled", "lost"];
  var TABS = ["queue", "history", "stats", "profiles", "nodes"];
  function isRejected(s) { return s.state === "cancelled" && typeof s.reason === "string" && s.reason.indexOf("rejected_") === 0; }
  function isMoved(s) { return (s.state === "cancelled" || s.state === "failed") && s.reason === "moved"; }
  function shown(s) { return isRejected(s) ? "rejected" : isMoved(s) ? "moved" : s.state; }

  function el(tag, attrs, kids) {
    var n = document.createElement(tag);
    Object.keys(attrs || {}).forEach(function (k) {
      if (k === "text") { n.textContent = attrs[k]; } else if (k === "cls") { n.className = attrs[k]; } else { n.setAttribute(k, attrs[k]); }
    });
    (kids || []).forEach(function (c) { if (c != null) n.appendChild(typeof c === "string" ? document.createTextNode(c) : c); });
    return n;
  }
  function now() { return config.live ? Date.now() : S.data.taken_at; }
  function dur(ms) {
    if (ms == null) return "";
    var s = Math.round(ms / 1000);
    if (s < 60) return s + "s";
    if (s < 3600) return Math.floor(s / 60) + "m" + (s % 60) + "s";
    return Math.floor(s / 3600) + "h" + Math.floor(s % 3600 / 60) + "m";
  }
  function shortDur(ms) {
    if (ms == null) return "";
    var s = Math.max(0, Math.round(ms / 1000));
    if (s < 60) return s + "s";
    if (s < 3600) return Math.floor(s / 60) + "m";
    if (s < 86400) return Math.floor(s / 3600) + "h" + Math.floor(s % 3600 / 60) + "m";
    return Math.floor(s / 86400) + "d" + Math.floor(s % 86400 / 3600) + "h";
  }
  function shortWait(reason) {
    var r = reason || "";
    return r.length > 40 ? r.slice(0, 39).replace(/\s+$/, "") + "…" : r;
  }
  function when(ms) { return ms != null ? new Date(ms).toLocaleString() : ""; }
  function store(key, value) { try { localStorage.setItem("lr." + key, value); } catch (e) { return; } }
  function load(key) { try { return localStorage.getItem("lr." + key); } catch (e) { return null; } }

  function runnerOf(b, r) {
    r = r || "";
    return r.indexOf("local:") === 0 && b && b !== "local" ? b + ":" + r.slice(6) : r;
  }
  function row(j) {
    var d = j.detail, s = d.summary, steps = d.steps || [];
    var budget = s.timeout_s ? s.timeout_s * 1000 : steps.reduce(function (a, st) { return a + st.timeout_s * 1000; }, 0);
    var t = now();
    var slotWait = /^waits for the slots? of .*?\(held [^)]*\)/.exec(d.wait_reason || "");
    var ws = j.waiting_slot;
    var info = j.slot && s.started_at
      ? "slot held " + dur(t - s.started_at) + " · TTL " + dur(j.slot.ttl_s * 1000)
      : ws
      ? "slot waits" + (ws.wait_reason ? ": " + shortWait(ws.wait_reason) : " for the pool") + " (" + shortDur(t - s.queued_at) + ")"
      : j.list === "running" && s.started_at
      ? dur(t - s.started_at) + (budget ? " / " + dur(budget) : "")
      : (slotWait ? slotWait[0] : shortWait(d.wait_reason)) + (s.started_at ? "" : " (" + shortDur(t - s.queued_at) + ")");
    return {
      j: j, position: j.position || "", job: s.job, state: ws ? "waiting" : shown(s), priority: j.priority != null ? j.priority : (s.priority == null ? null : s.priority), zone: s.zone || "", project: s.project || "",
      source: d.source || "", client_label: s.label || "", labels: (s.labels || []).join(", "), profile: s.profile || "", cwd: d.cwd || "",
      runner: runnerOf(j.broker, s.runner), broker: j.broker || "", wait: info, list: j.list,
      queued: s.queued_at, finished: s.finished_at == null ? null : s.finished_at, duration: s.finished_at && s.started_at ? s.finished_at - s.started_at : null
    };
  }
  function matches(r) {
    var f = S.filters, t = now();
    function has(v, q) { return !q || String(v).toLowerCase().indexOf(q.toLowerCase()) >= 0; }
    if (f.source && r.source !== f.source) return false;
    if (f.period && r.queued < t - Number(f.period) * 1000) return false;
    if (!has(r.project, f.project) || !has(r.client_label, f.label) || !has(r.runner, f.runner)) return false;
    if ((f.zone && r.zone !== f.zone) || (f.broker && r.broker !== f.broker)) return false;
    if (S.tab === "history" && f.result && r.state !== f.result) return false;
    if (f.text) {
      var all = [r.job, r.project, r.client_label, r.labels, r.profile, r.cwd, r.runner, r.broker, r.wait, r.j.detail.note || ""].join(" ");
      if (!has(all, f.text)) return false;
    }
    return true;
  }
  function bySort(sort) {
    var c = sort.col, d = sort.dir;
    return function (a, b) {
      if (!c) return 0;
      var x = a[c], y = b[c];
      if (x == null || y == null) return x == null && y == null ? 0 : x == null ? 1 : -1;
      if (typeof x === "number" && typeof y === "number") return (x - y) * d;
      return String(x).localeCompare(String(y), undefined, { numeric: true }) * d;
    };
  }
  function newestFirst(a, b) {
    return a.finished == null || b.finished == null ? (a.finished == null) - (b.finished == null) : b.finished - a.finished || (a.job < b.job ? 1 : a.job > b.job ? -1 : 0);
  }
  function sorted(rows) {
    var chosen = bySort(S.sort);
    rows.sort(function (a, b) {
      var pin = S.tab === "queue" && S.as, pa = pin && a.client_label === S.as ? 0 : 1, pb = pin && b.client_label === S.as ? 0 : 1;
      return pa !== pb ? pa - pb : chosen(a, b);
    });
    return rows;
  }
  function visible() {
    var lists = S.tab === "history" ? ["history"] : ["running", "queued", "outbox"];
    var rows = S.data.jobs.filter(function (j) { return lists.indexOf(j.list) >= 0; }).map(row);
    if (S.tab !== "history" || !config.live || S.shownFilters !== historyQuery()) rows = rows.filter(matches);
    if (S.tab === "queue" && !S.sort.col) {
      var place = function (r) { return r.j.waiting_slot ? 1e9 : r.position || 0; };
      rows.sort(function (a, b) { return lists.indexOf(a.list) - lists.indexOf(b.list) || place(a) - place(b); });
    }
    if (S.tab === "history" && !S.sort.col) rows.sort(newestFirst);
    return sorted(rows);
  }

  function rowKey(r) { return r.broker + "/" + r.job + "/" + (r.j.detail.summary.client_label || ""); }
  function setSel(i) {
    S.sel = i;
    S.selKey = i >= 0 && S.rows && S.rows[i] ? rowKey(S.rows[i]) : null;
  }
  function markSel(body) {
    Array.prototype.forEach.call(body.children, function (tr, i) { tr.classList.toggle("sel", i === S.sel); });
  }
  function jobCell(r, c, label) {
    var v = c === "queued" ? when(r.queued) : c === "finished" ? when(r.finished) : c === "duration" ? dur(r.duration) : r[c] == null ? "" : String(r[c]);
    var td = el("td", { "data-col": c, "data-label": label, text: v }), url = r.j.detail.github_run_url;
    if (c === "state") td.className = "state-" + r.state;
    if (c === "source" && url && /^https:\/\//.test(url)) td.replaceChildren(el("a", { href: url, rel: "noreferrer noopener", target: "_blank", text: v }));
    return td;
  }
  function renderTable(body, cols) {
    var rows = visible();
    S.rows = rows;
    if (S.selKey != null) {
      S.sel = -1;
      rows.forEach(function (r, i) { if (S.sel < 0 && rowKey(r) === S.selKey) S.sel = i; });
      if (S.sel < 0) S.selKey = null;
    }
    S.waitCells = [];
    body.replaceChildren.apply(body, rows.map(function (r, i) {
      var tr = el("tr", { "data-job": r.job, tabindex: "-1" }, cols.map(function (c) {
        var td = jobCell(r, c, colLabel(c));
        if (c === "wait") {
          S.waitCells.push({ td: td, j: r.j });
          if (r.j.detail.wait_reason) td.title = r.j.detail.wait_reason;
        }
        return td;
      }));
      if (S.as && r.client_label === S.as) tr.classList.add("pinned");
      if (r.j.stale) { tr.classList.add("stale"); tr.title = staleNote(r.j.broker); }
      if (r.j.slot) { tr.classList.add("slot"); if (!r.j.stale) tr.title = "the slot of the unmanaged runner " + r.j.slot.runner + ": it holds the whole pool until its hook releases it; the TTL is a ceiling"; }
      if (r.j.waiting_slot) { tr.classList.add("slot"); if (!r.j.stale) tr.title = "waits for the slot of the unmanaged runner " + r.j.waiting_slot.runner + ": its hook holds the job of that runner until the whole pool is free"; }
      if (i === S.sel) tr.classList.add("sel");
      tr.addEventListener("click", function () { setSel(i); markSel(body); openRow(r.j, false); });
      return tr;
    }));
  }
  var QCOLS = ["position", "job", "state", "priority", "project", "source", "client_label", "labels", "profile", "cwd", "runner", "zone", "broker", "wait"];
  var HCOLS = ["job", "state", "project", "source", "client_label", "profile", "cwd", "runner", "zone", "priority", "broker", "queued", "finished", "duration"];
  var RUN_COLS = HCOLS.filter(function (c) { return c !== "project" && c !== "profile"; });
  var COL_LABELS = { position: "#", job: "Job", state: "State", priority: "Priority", project: "Project", source: "Source", client_label: "Client label", labels: "Labels", profile: "Profile",
    cwd: "Directory", runner: "Runner", zone: "Zone", broker: "Broker", wait: "Waiting / elapsed", queued: "Queued", finished: "Finished", duration: "Duration" };
  function colLabel(c) { return S.tab === "history" ? runLabel(c) : COL_LABELS[c]; }
  function filtersOn() {
    var chosen = S.tab === "nodes" ? [S.nodeBrokers.length, S.nodeZone, S.nodeState, S.nodeQuery]
      : S.tab === "stats" ? LD_FILTERS.map(function (k) { return S.load[k]; }).concat(S.load.period !== LD_DEFAULT.period)
      : S.tab === "profiles" ? PF_FILTERS.map(function (k) { return S.pf.filters[k]; })
      : FILTERS.map(function (k) { return S.filters[k]; });
    return chosen.filter(Boolean).length;
  }
  function resetFilters() {
    if (S.tab === "nodes") {
      S.nodeBrokers = []; S.nodeZone = ""; S.nodeState = ""; S.nodeQuery = ""; S.closedInSearch = {};
      nodeSearch().value = "";
      saveState();
      renderNodes();
      return;
    }
    if (S.tab === "stats") {
      ["period", "hours"].concat(LD_FILTERS).forEach(function (k) { S.load[k] = LD_DEFAULT[k]; });
      saveState();
      askLoad();
      return;
    }
    if (S.tab === "profiles") {
      PF_FILTERS.forEach(function (k) { S.pf.filters[k] = ""; $("pf-f-" + k).value = ""; });
      saveState();
      drawProfiles();
      return;
    }
    FILTERS.forEach(function (k) { S.filters[k] = ""; $("f-" + k).value = ""; });
    S.hp.offset = 0;
    setSel(-1);
    saveState();
    render();
    refresh();
  }
  var PF_COLS = [["name", "Profile"], ["mem_mb", "mem_mb"], ["cpu", "cpu"], ["timeout_s", "timeout_s"], ["disk_mb", "disk_mb"], ["zones", "Zones"], ["tags", "Tags"]];
  var PF_RESOURCES = ["mem_mb", "cpu", "timeout_s", "disk_mb"];
  var PF_FILTERS = PF_COLS.map(function (c) { return c[0]; });
  var PF_SIZES = ["mem_mb", "disk_mb"];
  function pfNumber(text, size) {
    var m = (size ? /^(\d+)([mg]?)$/i : /^(\d+)()$/).exec(text);
    return m ? Number(m[1]) * (m[2].toLowerCase() === "g" ? 1024 : 1) : null;
  }
  function pfRange(text, size) {
    var t = text.trim(), ends = t.split("..");
    if (t === "-") return function (v) { return v == null; };
    var bounds = ends.map(function (e) { return e ? pfNumber(e, size) : undefined; });
    if (ends.length > 2 || bounds.indexOf(null) >= 0) return null;
    if (ends.length === 1) return t ? function (v) { return v === bounds[0]; } : null;
    var low = bounds[0], high = bounds[1];
    if (low === undefined && high === undefined || low > high) return null;
    return function (v) { return v != null && (low === undefined || v >= low) && (high === undefined || v <= high); };
  }
  function pfFilter() {
    var f = S.pf.filters, tests = [], wrong = [];
    var has = function (v, q) { return v.toLowerCase().indexOf(q.toLowerCase()) >= 0; };
    if (f.name) tests.push(function (r) { return has(r.name, f.name); });
    if (f.zones) tests.push(function (r) { return !r.error && r.zones.indexOf(f.zones) >= 0; });
    if (f.tags) tests.push(function (r) { return !r.error && r.tags.some(function (t) { return has(t, f.tags); }); });
    PF_RESOURCES.forEach(function (k) {
      var size = PF_SIZES.indexOf(k) >= 0, fits = f[k] ? pfRange(f[k], size) : null;
      if (f[k] && !fits) wrong.push(k + ": " + f[k] + (size ? " is not a size (4096, 4g, 512m), a range (1g..4g, 1g.., ..4g)" : " is not a number, a range (1024..4096, 1024.., ..4096)") + " or - for no value");
      if (fits) tests.push(function (r) { return !r.error && fits(r[k].value); });
    });
    return { shows: function (r) { return tests.every(function (t) { return t(r); }); }, wrong: wrong };
  }
  function askProfiles() {
    var pf = S.pf, n = ++pf.n;
    var failed = function (text) { if (n !== pf.n) return; pf.error = text; drawProfiles(); };
    fetch("/api/profiles" + (pf.project ? "?project=" + encodeURIComponent(pf.project) : ""), { credentials: "same-origin" }).then(function (r) {
      if (!r.ok) return r.text().then(function (t) { failed(r.status + " " + t); });
      return r.json().then(function (page) {
        if (n !== pf.n) return;
        pf.page = page; pf.error = "";
        if (S.cur && S.cur.type === "profile") { S.cur.asked = S.cur.asking = false; S.cur.gen += 1; }
        if (!pf.editing) drawProfiles();
      });
    }).catch(function (e) { failed(String(e)); });
  }
  function pfValue(row, col) {
    if (PF_RESOURCES.indexOf(col) >= 0) return row[col].value == null ? -1 : row[col].value;
    return Array.isArray(row[col]) ? row[col].join(", ") : row[col];
  }
  function drawProfileNotes() {
    var pf = S.pf, page = pf.page || { orphans: [] };
    var notes = [pf.error, page.error, (page.orphans || []).length ? "hub values of no profile: " + page.orphans.join(", ") : "", pf.page && !page.project ? "no project seen yet: submit an order or run a profile command in it" : ""].concat(pfFilter().wrong).filter(Boolean);
    $("pf-note").hidden = !notes.length;
    $("pf-note").textContent = notes.join(" · ");
  }
  function drawProfiles() {
    var pf = S.pf, page = pf.page || { projects: [], rows: [], orphans: [] }, filter = pfFilter();
    pf.editing = false;
    pf.refused = false;
    var select = $("pf-project");
    select.replaceChildren.apply(select, page.projects.map(function (p) { return el("option", { value: p.project, text: p.project }); }));
    select.value = page.project || "";
    $("pf-root").textContent = page.loading ? "loading…" : page.caption || "";
    $("pf-forget").hidden = !page.project || !page.forget;
    drawProfileNotes();
    var head = $("pf-head");
    head.replaceChildren.apply(head, PF_COLS.map(function (c) {
      var th = el("th", { "data-psort": c[0], text: c[1], tabindex: "0" });
      if (pf.sort.col === c[0]) th.classList.add(pf.sort.dir > 0 ? "asc" : "desc");
      var flip = function () { pf.sort = { col: c[0], dir: pf.sort.col === c[0] ? -pf.sort.dir : 1 }; drawProfiles(); };
      th.addEventListener("click", flip);
      th.addEventListener("keydown", function (e) { if (e.key === "Enter") flip(); });
      return th;
    }));
    var rows = page.rows.filter(filter.shows).sort(function (a, b) {
      var x = pfValue(a, pf.sort.col), y = pfValue(b, pf.sort.col);
      return (typeof x === "number" ? x - y : String(x).localeCompare(String(y), undefined, { numeric: true })) * pf.sort.dir;
    });
    var body = $("pf-body");
    body.replaceChildren.apply(body, rows.map(profileRow));
    var empty = $("pf-empty");
    empty.hidden = !!rows.length || !page.rows.length;
    empty.replaceChildren(el("span", { text: "No profile matches the filters. " }), link("Reset filters", resetFilters));
    renderMenu();
    redrawProfile(page);
  }
  function redrawProfile(page) {
    var c = S.cur;
    if (!c || c.type !== "profile") return;
    var row = page.project === c.project && page.rows.filter(function (r) { return r.name === c.name; })[0];
    if (!row) { closeCard(); return; }
    c.row = row;
    fillProfile(c);
  }
  function profileRow(row) {
    var cells = (row.error ? PF_COLS.slice(0, 2) : PF_COLS).map(function (c) {
      var col = c[0], td = el("td", { "data-col": col, "data-label": c[1] });
      if (col === "name") {
        td.appendChild(link(row.name, function () { openProfile(row); }));
      } else if (row.error) {
        if (col === "mem_mb") { td.textContent = row.error; td.className = "state-failed"; td.setAttribute("colspan", String(PF_COLS.length - 1)); }
      } else if (PF_RESOURCES.indexOf(col) >= 0) {
        resourceCell(td, row, col);
      } else {
        td.textContent = String(pfValue(row, col));
      }
      return td;
    });
    return el("tr", {}, cells);
  }
  function resourceCell(td, row, key) {
    fillResource(td, row, key);
    td.addEventListener("click", function () { if (!S.pf.editing) editCell(td, row, key); });
    td.addEventListener("focusout", function (e) {
      if (!S.pf.swapping && !td.contains(e.relatedTarget) && document.activeElement !== td.children[0]) leaveCell(td, row, key);
    });
  }
  function leaveCell(td, row, key) {
    var pf = S.pf;
    if (pf.editing !== td) return;
    pf.editing = false;
    if (pf.refused) { pf.refused = false; pf.error = ""; drawProfileNotes(); }
    if (pf.page !== pf.editedPage) { drawProfiles(); return; }
    td.replaceChildren();
    fillResource(td, row, key);
  }
  function fillResource(td, row, key) {
    var cell = row[key], text = cell.value == null ? "-" : String(cell.value);
    if (cell.formula) text = cell.formula + " = " + text;
    var value = el("button", { type: "button", cls: "val", title: "Click to change", "aria-label": "Change " + key + " of " + row.name, text: text });
    td.appendChild(value);
    if (cell.hub) {
      var reset = el("button", { type: "button", cls: "lnk", title: "Reset to the repository value", "aria-label": "Reset " + key + " of " + row.name, text: "×" });
      reset.addEventListener("click", function (e) { e.stopPropagation(); setProfileValue(row.name, key, null); });
      [el("span", { text: " " }), el("span", { cls: "tag", text: "hub" }), el("span", { cls: "hint", text: " (" + (cell.repo == null ? "-" : cell.repo) + ") " }), reset].forEach(function (n) { td.appendChild(n); });
    }
  }
  function editCell(td, row, key) {
    S.pf.editing = td;
    S.pf.editedPage = S.pf.page;
    var typed = key === "timeout_s" || key === "cpu";
    var input = el("input", typed ? { type: "text", "aria-label": key + " of " + row.name } : { type: "number", min: "1", step: "1", "aria-label": key + " of " + row.name });
    var now = row[key].formula || row[key].value;
    input.value = now == null ? "" : String(now);
    var cancel = function () { leaveCell(td, row, key); };
    var save = function () {
      var value = input.value.trim(), number = Number(value);
      if (value && (typed || Number.isInteger(number) && number > 0)) setProfileValue(row.name, key, value);
    };
    var button = function (text, title, run) {
      var b = el("button", { type: "button", title: title, "aria-label": title, text: text });
      b.addEventListener("mousedown", function (e) { e.preventDefault(); });
      b.addEventListener("click", function (e) { e.stopPropagation(); run(); });
      b.addEventListener("keydown", function (e) { e.stopPropagation(); if (e.key === "Escape") cancel(); });
      return b;
    };
    input.addEventListener("keydown", function (e) {
      e.stopPropagation();
      if (e.key === "Escape") cancel();
      else if (e.key === "Enter") save();
    });
    S.pf.swapping = true;
    td.replaceChildren(input, button("✓", "Save (Enter)", save), button("✕", "Cancel (Esc)", cancel));
    input.focus();
    S.pf.swapping = false;
  }
  function setProfileValue(profile, key, value) {
    var failed = function (text) {
      S.pf.error = text;
      S.pf.refused = !!S.pf.editing;
      if (S.pf.editing) drawProfileNotes(); else drawProfiles();
    };
    post("/api/profiles", { project: S.pf.page.project, profile: profile, key: key, value: value }).then(function (r) {
      if (r.ok) { S.pf.editing = false; askProfiles(); return null; }
      return r.text().then(function (t) { failed(r.status + " " + t); });
    }).catch(function (e) { failed(String(e)); });
  }
  function askForget() {
    var page = S.pf.page;
    if (!page || !page.project || !page.forget) return;
    S.pf.forget = page.project;
    $("forget-text").textContent = page.forget;
    $("forget-error").textContent = "";
    $("forget-dialog").showModal();
  }
  function doForget() {
    var failed = function (text) { $("forget-error").textContent = text; };
    post("/api/forget-project", { project: S.pf.forget }).then(function (r) {
      if (!r.ok) return r.text().then(function (t) { failed(r.status + " " + t); });
      $("forget-dialog").close();
      S.pf.project = ""; S.pf.page = null; S.pf.error = "";
      drawProfiles();
      askProfiles();
      return null;
    }).catch(function (e) { failed(String(e)); });
  }
  function openProfile(row) {
    go({ type: "profile", project: S.pf.page.project, name: row.name, row: row, tab: S.profileTab || "details", gen: 0 }, false);
  }
  var PROFILE_TABS = ["details", "commands", "runners", "history"];
  function setProfileTab(t) {
    if (!S.cur || S.cur.type !== "profile") return;
    S.cur.tab = t;
    S.profileTab = t;
    showProfileTab();
  }
  function showProfileTab() {
    var c = S.cur;
    PROFILE_TABS.forEach(function (t) {
      $("profile-tab-" + t).setAttribute("aria-selected", String(c.tab === t));
      $("profile-" + t).hidden = c.tab !== t;
    });
    if (c.tab === "history") {
      if (runsOf(c).at !== S.snapN) askRuns(c);
      renderRuns(c);
    }
    if (c.tab !== "runners") return;
    if (c.row.error) { $("profile-runners").replaceChildren(el("p", { cls: "note", text: c.row.error })); return; }
    if (!c.asked) askFits(c);
    renderFits(c);
  }
  function runsOf(c) {
    if (!c.runs) c.runs = { offset: 0, limit: Number($("pr-size").value) || 20, sort: { col: "", dir: 1 }, data: null, shown: "", failed: "", n: 0, handledN: 0, at: -1 };
    return c.runs;
  }
  function runsQuery(c) {
    return "project=" + encodeURIComponent(c.project) + "&profile=" + encodeURIComponent(c.name) + "&offset=" + c.runs.offset + "&limit=" + c.runs.limit;
  }
  function runsShown() { return !!S.cur && S.cur.type === "profile" && S.cur.tab === "history"; }
  function askRuns(c) {
    var r = runsOf(c), n = ++r.n, query = runsQuery(c);
    var draw = function () { if (S.cur === c && runsShown()) renderRuns(c); };
    r.at = S.snapN;
    fetch("/api/profiles/runs?" + query, { credentials: "same-origin" }).then(function (a) {
      return a.ok ? a.json() : a.text().then(function (t) { throw new Error(a.status + " " + t); });
    }).then(function (d) {
      if (n <= r.handledN || query !== runsQuery(c)) return;
      r.handledN = n;
      r.data = d;
      r.shown = query;
      r.failed = "";
      var hp = d.history_page;
      if (hp && !hp.partial && r.offset > 0 && r.offset >= hp.total) { pageRuns(c, lastPage(hp.total, r.limit), r.limit); return; }
      draw();
    }).catch(function (e) {
      if (n < r.handledN || query !== runsQuery(c)) return;
      r.handledN = n;
      r.failed = e && e.message ? e.message : String(e);
      r.at = -1;
      draw();
    });
  }
  function pageRuns(c, offset, limit) {
    var r = runsOf(c);
    r.offset = Math.max(0, offset);
    r.limit = limit;
    r.failed = "";
    askRuns(c);
    if (S.cur === c && runsShown()) renderRuns(c);
  }
  function runsNote(project) {
    var folder = /^([\\/]|[A-Za-z]:)/.test(project) ? project.split(/[\\/]/).filter(Boolean).pop() : "";
    return "The finished runs of this profile at every broker. A broker that shows you the orders of others in summary gives only your own runs here."
      + (folder ? " The project has no origin: its runs are found by the name of its folder " + folder + ", which other projects may share." : "");
  }
  function renderRuns(c) {
    var r = runsOf(c), d = r.data, silent = d && d.history_silent || [], asking = r.shown !== runsQuery(c), hp = d && d.history_page;
    var rows = d && !asking ? d.jobs.map(row).sort(r.sort.col ? bySort(r.sort) : newestFirst) : [];
    var sort = r.sort.col ? r.sort : { col: "finished", dir: -1 };
    $("pr-size").value = String(r.limit);
    $("pr-prev").disabled = r.offset <= 0;
    $("pr-next").disabled = !hp || r.offset + r.limit >= hp.total;
    $("pr-text").textContent = r.failed ? "The runs could not be read: " + r.failed + "; they are asked for again with the next update."
      : !d ? "Asking the brokers…" : asking ? "loading the page…" : pagerText(hp, rows);
    $("pr-note").textContent = runsNote(c.project);
    markAwaited($("pr-wait"), silent, "runs");
    $("pr-empty").hidden = !d || asking || !!rows.length;
    $("pr-empty").textContent = silent.length ? "No finished runs from the brokers that answered; " + silentText(silent, "runs").join(" · ") : "No finished runs of this profile.";
    $("pr-table").hidden = !rows.length;
    var head = $("pr-head"), body = $("pr-body");
    head.replaceChildren.apply(head, RUN_COLS.map(function (col) {
      var th = el("th", { "data-rsort": col, text: runLabel(col), tabindex: "0" });
      if (sort.col === col) th.classList.add(sort.dir > 0 ? "asc" : "desc");
      var flip = function () { r.sort = { col: col, dir: r.sort.col === col ? -r.sort.dir : 1 }; renderRuns(c); };
      th.addEventListener("click", flip);
      th.addEventListener("keydown", function (e) { if (e.key === "Enter") flip(); });
      return th;
    }));
    body.replaceChildren.apply(body, rows.map(function (run) {
      var show = function () { openRow(run.j, true); };
      var tr = el("tr", { "data-job": run.job }, RUN_COLS.map(function (col) {
        if (col !== "job") return jobCell(run, col, runLabel(col));
        return el("td", { "data-col": col, "data-label": runLabel(col) }, [link(run.job, show)]);
      }));
      if (run.j.stale) { tr.classList.add("stale"); tr.title = staleNote(run.j.broker); }
      tr.addEventListener("click", show);
      return tr;
    }));
  }
  function runLabel(col) { return col === "state" ? "Result" : COL_LABELS[col]; }
  function putRows(dl, rows) {
    rows.forEach(function (r) {
      dl.appendChild(el("dt", { text: r.label }));
      dl.appendChild(el("dd", { cls: r.tone && r.tone !== "plain" ? "tone-" + r.tone : "", text: r.value }));
    });
  }
  function fillProfile(c) {
    var row = c.row, dl = $("profile-fields");
    $("profile-card-title").textContent = row.name;
    dl.replaceChildren();
    sectionHead(dl, "Description");
    putRows(dl, row.error ? [{ label: "Error", value: row.error, tone: "bad" }] : row.description);
    if (row.requested.length) {
      var asked = splitRows(row.requested, 1);
      sectionHead(dl, "Requested");
      putRows(dl, asked.caps.concat(asked.rest));
    }
    fillCommands(row);
    $("profile-card").hidden = false;
    showProfileTab();
  }
  function cardTable(heads, rows) {
    return el("div", { cls: "scroll" }, [el("table", { cls: "fits" }, [
      el("thead", {}, [el("tr", {}, heads.map(function (h) { return el("th", { text: h }); }))]),
      el("tbody", {}, rows.map(function (cells) {
        return el("tr", {}, cells.map(function (v, i) { return el("td", { "data-label": heads[i] }, [].concat(v)); }));
      }))
    ])]);
  }
  function stepBlock(st) {
    var text = st.command, code = el("pre", { cls: "cmd", text: text });
    if (text.length <= 160 && text.indexOf("\n") < 0) return el("div", { cls: "step-cmd" }, [el("strong", { text: st.name }), code]);
    return el("details", { cls: "step-cmd" }, [el("summary", {}, [el("strong", { text: st.name }), " " + text.split("\n")[0].slice(0, 80) + "…"]), code]);
  }
  function platformsText(row) {
    if (row.platforms.length) return row.platforms.join(", ");
    return row.platforms_except.length ? "any except " + row.platforms_except.join(", ") : "any";
  }
  function acceptsText(a) {
    var what = a.one_of ? "one of " + a.one_of.join(", ") : a.pattern ? "pattern " + a.pattern : "any";
    return what + (a.many ? "; may be repeated" : "");
  }
  function fillCommands(row) {
    var note = function (text) { return el("p", { cls: "note", text: text }); };
    if (row.error) { $("profile-commands").replaceChildren(note(row.error)); return; }
    var args = row.args.map(function (a) { return [a.name, a.required ? "yes" : "no", a.default == null ? "-" : a.default, acceptsText(a)]; });
    var commands = row.commands.map(function (r) {
      return [r.variant, r.zones.join(", ") || "none", platformsText(r), r.conditions.length ? r.conditions.map(function (x) { return el("div", { text: x }); }) : "-", r.steps.map(stepBlock)];
    });
    $("profile-commands").replaceChildren(
      el("h3", { text: "Arguments" }), args.length ? cardTable(["Argument", "Required", "Default", "Accepts"], args) : note("The profile takes no arguments."),
      el("h3", { text: "Commands" }), commands.length ? cardTable(["Variant", "Zones", "Platforms", "Other conditions", "Steps"], commands) : note("The profiles file of the project is not there: the commands are not known."));
  }

  function sortChoice() {
    if (S.tab === "nodes") return S.nodeSort || { col: "name", dir: 1 };
    return S.sort.col || S.tab !== "history" ? S.sort : { col: "finished", dir: -1 };
  }
  function nodeViewName() { return S.nodeView || load("nodeView") || "graph"; }
  var narrow = window.matchMedia ? window.matchMedia("(max-width: 640px)") : { matches: true };
  function menuOpen() { return document.body.classList.contains("menu-open"); }
  function renderMenu() {
    var n = filtersOn(), toggle = $("menu-toggle");
    $("ld-controls").hidden = S.tab !== "stats" || !config.live;
    if (S.tab !== "nodes") $("menu-nodes").replaceChildren();
    toggle.hidden = S.tab === "stats" && !config.live;
    toggle.textContent = n ? "Filters (" + n + ")" : "Filters";
    $("f-reset").disabled = !n;
    $("ld-reset").disabled = !n;
    if (config.live) $("pf-reset").disabled = !n;
    toggle.setAttribute("aria-expanded", String(menuOpen()));
    var sortable = S.tab === "nodes" ? nodeViewName() === "table" : S.tab !== "stats" && S.tab !== "profiles";
    $("sort-bar").hidden = !sortable;
    if (!sortable) return;
    var select = $("sort-col");
    if (S.sortTab !== S.tab) {
      S.sortTab = S.tab;
      var cols = S.tab === "nodes" ? NODE_COLS : [["", "default order"]].concat((S.tab === "history" ? HCOLS : QCOLS).map(function (c) { return [c, colLabel(c)]; }));
      select.replaceChildren.apply(select, cols.map(function (c) { return el("option", { value: c[0], text: c[1] }); }));
    }
    var sort = sortChoice(), dir = $("sort-dir");
    select.value = sort.col;
    dir.textContent = sort.dir < 0 ? "▼ descending" : "▲ ascending";
    dir.disabled = !sort.col;
  }
  function sortBy(col, dir) {
    if (S.tab === "nodes") { S.nodeSort = { col: col, dir: dir }; renderNodes(); return; }
    S.sort = { col: col, dir: dir };
    saveState();
    render();
  }
  function setMenu(open) {
    var next = !!(open && narrow.matches);
    if (next === menuOpen()) return;
    document.body.classList.toggle("menu-open", next);
    if (S.tab === "nodes") renderNodes(); else renderMenu();
    $(next ? "menu-close" : "menu-toggle").focus();
  }

  var LD_DEFAULT = { group: "broker", metric: "busy", period: "86400", hours: "24", broker: "", runner: "", client: "" };
  var LD_KEYS = Object.keys(LD_DEFAULT), LD_SHOW = ["hub", "jobs", "lost", "why", "rejected"];
  var LD_FILTERS = ["broker", "runner", "client"];
  var LD_ONE_OF = { group: ["broker", "runner", "client"], metric: ["busy", "runs", "fill"], period: ["3600", "86400", "604800", "custom"] };
  var LD_SPAN = { "3600": "last 1 h", "86400": "last 24 h", "604800": "last 7 d" };
  function loadChoice(src, saved) {
    LD_KEYS.forEach(function (k) {
      var v = src[k] == null ? "" : String(src[k]);
      if (LD_ONE_OF[k] ? LD_ONE_OF[k].indexOf(v) < 0 : k === "hours" && !(Number(v) >= 1)) v = LD_DEFAULT[k];
      S.load[k] = v;
    });
    if (S.load.group !== "broker" && S.load.metric === "fill") S.load.metric = "busy";
    S.load.v += 1;
    S.load.show = {};
    LD_SHOW.forEach(function (k) { S.load.show[k] = !(saved && saved.show && saved.show[k] === false); });
  }
  function loadHours(v) { var h = Number(v == null ? S.load.hours : v); return h >= 1 ? Math.min(h, 8784) : h > 0 ? 1 : 24; }
  function loadPeriod() { return S.load.period === "custom" ? Math.round(loadHours() * 3600) : Number(S.load.period); }
  function loadSpan() { return LD_SPAN[S.load.period] || "last " + loadHours() + " h"; }
  function remember(report) {
    [["broker", report.brokers], ["runner", report.runners], ["client", report.clients]].forEach(function (p) {
      var seen = S.load.seen[p[0]];
      (p[1] || []).forEach(function (r) {
        var v = r.key || r.name;
        if (v && !seen.some(function (s) { return s.v === v; })) seen.push({ v: v, t: r.name || v });
      });
      seen.sort(function (a, b) { return a.t < b.t ? -1 : a.t > b.t ? 1 : 0; });
    });
  }
  function askLoad() {
    if (!config.live) return;
    var n = ++S.load.n, query = "period=" + loadPeriod();
    LD_FILTERS.forEach(function (k) { if (S.load[k]) query += "&" + k + "=" + encodeURIComponent(S.load[k]); });
    S.load.asking = true;
    renderLoad();
    fetch("/api/load?" + query, { credentials: "same-origin" }).then(function (r) {
      return r.ok ? r.json() : r.text().then(function (t) { throw new Error(r.status + " " + t); });
    }).then(function (d) {
      if (n !== S.load.n) return;
      if (!d || typeof d !== "object") throw new Error("the hub sent no report");
      S.load.report = d;
      S.load.error = "";
      remember(d);
    }).catch(function (e) {
      if (n === S.load.n) S.load.error = e && e.message ? e.message : String(e);
    }).then(function () {
      if (n !== S.load.n) return;
      S.load.asking = false;
      renderLoad();
      askAwaited(S.load.again.splice(0));
    });
  }
  function askAwaited(brokers) {
    if (S.tab !== "stats") return;
    if (S.load.asking) { S.load.again = S.load.again.concat(brokers); return; }
    var waited = S.load.report && S.load.report.pending || [];
    if (waited.length && brokers.some(function (b) { return b === "hub" || waited.indexOf(b) >= 0; })) askLoad();
  }
  function loadOptions(id, seen, chosen, any) {
    var box = $(id), known = seen.some(function (s) { return s.v === chosen; });
    var all = !known && chosen ? seen.concat([{ v: chosen, t: chosen }]) : seen;
    box.replaceChildren.apply(box, [el("option", { value: "", text: any || "all" })].concat(all.map(function (s) { return el("option", { value: s.v, text: s.t }); })));
    box.value = chosen;
  }
  function clockOf(ms) {
    var d = new Date(ms), two = function (v) { return (v < 10 ? "0" : "") + v; };
    return two(d.getHours()) + ":" + two(d.getMinutes()) + ":" + two(d.getSeconds());
  }
  function awaitedLoad() {
    var r = S.load.report || {}, waited = r.pending || [];
    var lost = (r.stale || []).filter(function (b) { return waited.indexOf(b) < 0; });
    return waited.map(function (b) { return { broker: b, pending: true }; }).concat(lost.map(function (b) { return { broker: b, note: "its last figures are shown" }; }));
  }
  function renderLoad() {
    var L = S.load, note = $("ld-note"), blocks = $("ld-blocks");
    L.drawn = L.v;
    if (!config.live) {
      note.textContent = "Statistics are shown by the live dashboard.";
      note.hidden = false;
      blocks.replaceChildren();
      return;
    }
    ["group", "metric", "period", "hours"].forEach(function (k) { $("ld-" + k).value = L[k]; });
    $("ld-hours-label").hidden = L.period !== "custom";
    $("ld-metric-fill").disabled = L.group !== "broker";
    LD_FILTERS.forEach(function (k) { loadOptions("ld-" + k, L.seen[k], L[k]); });
    LD_SHOW.forEach(function (k) { $("ld-show-" + k).checked = L.show[k]; });
    var text = L.error ? "Could not get the statistics: " + L.error : L.asking && !L.report ? "Asking the hub…" : "";
    showAwaited(["ld-wait"].concat(S.tab === "stats" ? ["head-wait"] : []), awaitedLoad(), "figures");
    note.textContent = text;
    note.hidden = !text;
    $("ld-stamp").textContent = L.report ? "as of " + clockOf(L.report.taken_at) : "";
    if (L.report) {
      LRLoad.render(blocks, L.report, { group: L.group, metric: L.metric, span: loadSpan(), show: L.show, runner: L.runner, open: L.open, toggle: toggleBroker });
    } else {
      blocks.replaceChildren();
    }
    renderMenu();
  }
  function toggleBroker(name) {
    S.load.open[name] = !S.load.open[name];
    renderLoad();
  }
  function oldToggle(count) {
    if (!count && !S.showOld) return null;
    var box = el("input", { type: "checkbox", id: "show-old" });
    box.checked = S.showOld;
    box.addEventListener("change", function () { S.showOld = box.checked; render(); });
    return el("label", { cls: "note old-toggle" }, [box, " Show runners offline for more than 7 days" + (count ? " (" + count + " hidden)" : "")]);
  }
  function svgEl(tag, attrs) {
    var n = document.createElementNS("http://www.w3.org/2000/svg", tag);
    Object.keys(attrs).forEach(function (k) { if (k === "text") { n.textContent = attrs[k]; } else { n.setAttribute(k, attrs[k]); } });
    return n;
  }
  function speedText(milli) { var t = String(milli / 1000); return t.indexOf(".") < 0 ? t + ".0" : t; }
  function gb(mb) { return mb == null ? "—" : (Math.round(mb / 102.4) / 10) + " GB"; }
  function capacity(r) { return (r.cpu == null ? "?" : r.cpu) + " cores · " + gb(r.memMb); }
  function poolText(p) { return p ? "pool free " + p.freeCpu + "/" + p.totalCpu + " cores · " + gb(p.freeMemMb) + "/" + gb(p.totalMemMb) : "pool unknown"; }
  function unmanagedWord(u) {
    if (u.state === "held") return "holds the pool";
    if (u.state === "waiting") return "waiting";
    if (u.frozen) return "frozen";
    return u.state === "idle" && u.seen ? "idle" : "unknown";
  }
  function nodeRunner(m, r) {
    var idle = r.state === "online" ? "idle" : r.state;
    var u = r.unmanaged;
    var word = u ? unmanagedWord(u) : (r.working ? "working" : idle);
    var cap = u ? (u.state === "held" ? "pool fully held · " + capacity(r) : "") : capacity(r) + (r.version ? " · " + r.version : "");
    var row = el("div", { cls: "rn " + r.state + (u ? " unmanaged" : ""), title: r.name + (u ? " · unmanaged" : " · " + capacity(r) + (r.tags.length ? " · " + r.tags.join(", ") : "")), "data-runner": r.name }, [
      el("span", { cls: "dot " + r.state }),
      el("span", { cls: "rn-name" }, [r.name, u ? el("span", { cls: "chip", text: "unmanaged" }) : null, r.warn ? el("span", { cls: "rn-warn", title: "programs not found or unmet", text: " ⚠" }) : null]),
      el("span", { cls: "rn-state", text: word }),
      el("span", { cls: "rn-cap", text: cap }),
      el("span", { cls: "rn-tags", text: r.tagsText })
    ]);
    row.setAttribute("tabindex", "0");
    row.setAttribute("role", "button");
    row.addEventListener("click", function (e) { e.stopPropagation(); openRunner(m.broker, r.name, false); });
    row.addEventListener("keydown", function (e) {
      if (e.key !== "Enter" && e.key !== " ") return;
      e.stopPropagation();
      if (e.preventDefault) e.preventDefault();
      openRunner(m.broker, r.name, false);
    });
    return row;
  }
  function nodeColumn(m, title, list) {
    return el("div", { cls: "col" }, [el("div", { cls: "col-title", text: title })].concat(list.map(function (r) { return nodeRunner(m, r); })));
  }
  function searched(m) {
    var q = S.nodeQuery.toLowerCase();
    return !!q && m.host.concat(m.container).some(function (r) { return r.kind === "unmanaged" && r.name.toLowerCase().indexOf(q) >= 0; });
  }
  function othersOpen(m) {
    return searched(m) ? !S.closedInSearch[m.broker] : !!S.openUnmanaged[m.broker];
  }
  function nodeOthers(m) {
    var list = m.host.concat(m.container).filter(graphUnmanaged);
    if (!list.length) return [];
    var open = othersOpen(m);
    var busy = list.filter(function (r) { return r.working; }).length;
    var more = el("button", { type: "button", cls: "rn-more", "aria-expanded": String(open), text: "unmanaged: " + list.length + " · " + busy + " busy" });
    more.addEventListener("click", function (e) {
      e.stopPropagation();
      if (searched(m)) S.closedInSearch[m.broker] = open; else S.openUnmanaged[m.broker] = !open;
      renderNodes();
    });
    S.toggles[m.broker] = more;
    more.addEventListener("keydown", function (e) { e.stopPropagation(); });
    return open ? [more, el("div", { cls: "col others" }, list.map(function (r) { return nodeRunner(m, r); }))] : [more];
  }
  function nodeMachine(m, box) {
    var down = m.state !== "online";
    var cols = [], host = m.host.filter(graphManaged), container = m.container.filter(graphManaged);
    if (host.length) cols.push(nodeColumn(m, "on the machine" + (m.os ? " · " + m.os : ""), host));
    if (container.length) cols.push(nodeColumn(m, "in a container" + (m.containerOs ? " · " + m.containerOs : ""), container));
    var card = el("div", { cls: "node" + (down ? " down" : ""), "data-node": m.broker, tabindex: "0", role: "button" }, [
      el("div", { cls: "node-head" }, [
        el("span", { cls: "dot " + (down ? "offline" : "online") }),
        el("strong", { text: m.broker }),
        el("span", { cls: "chips" }, m.roles.map(function (r) { return el("span", { cls: "chip", text: r }); }))
      ]),
      el("div", { cls: "node-line", text: down ? (m.note ? m.note + " · " + ((m.host.length || m.container.length) ? "last known values" : "nothing known yet") : "no connection · last known values") : (m.note ? m.note + " · " : "") + (m.os || "OS unknown") + (m.version ? " · localrunner " + m.version : "") }),
      el("div", { cls: "node-line", text: "disk free " + gb(m.diskFreeMb) }),
      el("div", { cls: "node-line", text: poolText(m.pool) }),
      el("div", { cls: "node-line", text: "queue " + queueText(m) })
    ].concat(cols.length ? [el("div", { cls: "cols" }, cols)] : [], nodeOthers(m)));
    card.style.left = box.x + "px"; card.style.top = box.y + "px"; card.style.width = box.w + "px";
    card.addEventListener("click", function () { openMachine(m, false); });
    card.addEventListener("keydown", function (e) { if (e.key === "Enter") openMachine(m, false); });
    return card;
  }
  var NAV = [];
  function link(text, open) {
    var b = el("button", { type: "button", cls: "lnk", text: text });
    b.addEventListener("click", function (e) { if (e && e.stopPropagation) e.stopPropagation(); open(); });
    return b;
  }
  function navLabel(c) { return c.type === "job" ? "job " + c.id : c.type === "runner" || c.type === "profile" ? c.type + " " + c.name : "machine " + c.broker; }
  function go(entry, inside) {
    if (inside && S.cur) { NAV.push(S.cur); } else { NAV = []; }
    S.cur = entry;
    showCur();
  }
  function back() {
    if (!NAV.length) return;
    S.cur = NAV.pop();
    showCur();
  }
  function backButtons() {
    var prev = NAV[NAV.length - 1];
    ["card-back", "node-card-back"].concat(config.live ? "profile-card-back" : []).forEach(function (id) {
      var b = $(id);
      b.hidden = !prev;
      b.textContent = prev ? "← Back to " + navLabel(prev) : "";
    });
  }
  function isOver(j) { return FINAL.indexOf(j.detail.summary.state) >= 0; }
  function holderOf(broker, id) {
    return S.data.jobs.filter(function (j) { return j.broker === broker && !isOver(j) && j.detail.summary.job === id; })[0] || null;
  }
  function recordsOf(j) {
    var s = j.detail.summary, client = s.client_label;
    return S.data.jobs.filter(function (o) {
      var t = o.detail.summary;
      return t.job === s.job && (t.client_label === client || !t.client_label || !client);
    });
  }
  function goesOn(records) {
    var real = records.filter(function (o) { return !isMoved(o.detail.summary); });
    return real.filter(function (o) { return !isOver(o); })[0] || real[0] || null;
  }
  function recordOf(j) {
    var all = recordsOf(j), own = all.filter(function (o) { return (o.broker || "") === (j.broker || ""); })[0];
    if (own && (!isMoved(own.detail.summary) || isMoved(j.detail.summary))) return own;
    return goesOn(all) || own || null;
  }
  function machineOf(broker) {
    return buildGraph(S.data, { showAll: true, query: "" }).machines.filter(function (m) { return m.broker === broker; })[0] || null;
  }
  function showCur() {
    var c = S.cur;
    if (config.live && c.type !== "profile") $("profile-card").hidden = true;
    if (c.type === "job") {
      $("node-card").hidden = true;
      S.node = null;
      S.nodeRunner = null;
      openCard(recordOf(c.job) || c.job);
      showTab();
    } else {
      $("card").hidden = true;
      S.open = null;
      S.logGen += 1;
      if (c.type === "profile") {
        $("node-card").hidden = true;
        S.node = null;
        S.nodeRunner = null;
        fillProfile(c);
      } else if (c.type === "runner") {
        S.node = c.broker;
        S.nodeRunner = c.name;
        fillRunner(c.broker, c.name);
      } else {
        S.node = c.broker;
        S.nodeRunner = null;
        fillNode(machineOf(c.broker) || c.m);
      }
    }
    backButtons();
  }
  function openJob(j, inside) { go({ type: "job", id: j.detail.summary.job, job: j, broker: j.broker, tab: S.cardTab || "details" }, inside); }
  function slotOf(j) { return j.slot || j.waiting_slot; }
  function openRow(j, inside) { if (slotOf(j)) openRunner(j.broker, slotOf(j).runner, inside); else openJob(j, inside); }
  function openRunner(broker, name, inside) { go({ type: "runner", broker: broker, name: name }, inside); }
  function openMachine(m, inside) { go({ type: "machine", broker: m.broker, m: m }, inside); }
  var CARD_TABS = ["details", "runners", "log"];
  function setTab(t) {
    if (!S.cur || S.cur.type !== "job") return;
    S.cur.tab = t;
    S.cardTab = t;
    showTab();
  }
  function showTab() {
    var c = S.cur, can = !!config.live;
    $("card-tab-runners").hidden = !can;
    if (c.tab === "runners" && !can) c.tab = "details";
    CARD_TABS.forEach(function (t) {
      $("card-tab-" + t).setAttribute("aria-selected", String(c.tab === t));
      $("card-" + t).hidden = c.tab !== t;
    });
    if (c.tab === "runners") {
      if (!c.asked) askFits(c);
      renderFits(c);
    }
  }
  function fitsPath(c) {
    if (c.type !== "profile") return "explain/" + encodeURIComponent(c.id);
    return "profiles/fits?project=" + encodeURIComponent(c.project) + "&profile=" + encodeURIComponent(c.name);
  }
  function askFits(c) {
    var gen = c.gen;
    c.asked = true;
    c.asking = true;
    c.late = [];
    if (S.awaiting.indexOf(c) < 0) S.awaiting.push(c);
    fetch("/api/" + fitsPath(c), { credentials: "same-origin" }).then(function (r) { return r.ok ? r.json() : r.text().then(function (t) { return { failed: r.status + " " + t }; }); })
      .catch(function (e) { return { failed: String(e) }; })
      .then(function (d) {
        if (gen !== c.gen) return;
        c.asking = false;
        c.failed = d && d.failed || "";
        if (c.failed) d = null;
        c.note = d ? d.note || "" : c.note;
        if (d || !c.fits) {
          c.fits = d && Array.isArray(d.fits) ? d.fits : null;
          c.pending = d && d.pending || [];
          c.unanswered = d && d.unanswered || [];
        }
        if (S.cur === c) { if (c.type === "profile") showProfileTab(); else showTab(); }
        askLateFits(c, c.late.splice(0));
        if (!c.asking && !c.pending.length) S.awaiting = S.awaiting.filter(function (x) { return x !== c; });
      });
  }
  function askLateFits(c, brokers) {
    if (c.asking) { c.late = c.late.concat(brokers); return; }
    if (!brokers.some(function (b) { return c.pending.length && (b === "hub" || c.pending.indexOf(b) >= 0); })) return;
    if (S.cur === c && c.tab === "runners") askFits(c);
    else { c.asked = false; S.awaiting = S.awaiting.filter(function (x) { return x !== c; }); }
  }
  function askLate(broker) {
    askAwaited([broker]);
    S.awaiting.slice().forEach(function (c) { askLateFits(c, [broker]); });
  }
  function staleNote(broker) {
    var b = ((S.data && S.data.brokers) || []).filter(function (x) { return x.name === broker; })[0];
    if (b && b.available) return "stale: the broker " + broker + " has not answered yet; this is its last known state";
    return "stale: the broker " + (broker || "") + " is unreachable" + (b && b.since ? " since " + when(b.since) : "") + "; this is its last known state";
  }
  function noVerdicts(broker) {
    var b = ((S.data && S.data.brokers) || []).filter(function (x) { return x.name === broker; })[0];
    var name = broker ? "The broker " + broker + (b && b.version ? " (version " + b.version + ")" : "") : "The broker";
    return name + " gives no runner verdicts for this job" + (b && b.version ? ": it may be older than this hub; upgrade it with `localrunner upgrade`." : ".");
  }
  function isUnmanaged(broker, name) {
    return (S.data.runners || []).some(function (g) {
      return g.broker === broker && (g.runners || []).some(function (x) { return x.name === name && x.kind === "unmanaged"; });
    });
  }
  var FIT_COLS = ["Runner", "Zone", "Speed", "timeout_s", "cpu", "Verdict", "Why not"];
  var known = function (value) { return value == null ? "-" : String(value); };
  function renderFits(c) {
    var profile = c.type === "profile", pane = $(profile ? "profile-runners" : "card-runners"), mark = tappable(el("span", { cls: "await", role: "status" }));
    var note = el("div", { cls: "bar" }, [el("span", { cls: "rn-warn", text: "The runners of every broker, as they are now." }), mark]);
    if (c.fits === undefined) { pane.replaceChildren(note, el("p", { cls: "note", text: profile ? "Asking the brokers…" : "Asking the broker…" })); return; }
    var silent = c.pending.map(function (b) { return { broker: b, pending: true }; }).concat(c.unanswered.map(function (b) { return { broker: b, note: "it did not answer" }; }));
    markAwaited(mark, silent, "runners");
    if (c.fits === null) {
      var none = profile ? c.failed || "No broker gives verdicts on its runners." : noVerdicts(c.broker);
      var why = silent.length ? silentText(silent, "runners") : [none];
      pane.replaceChildren.apply(pane, why.map(function (t) { return el("p", { cls: "note", text: t }); }));
      return;
    }
    var rows = c.fits.filter(function (f) { return !isUnmanaged(f.broker || c.broker, f.runner); }).map(function (f) {
      var broker = f.broker || c.broker;
      return el("tr", { "data-runner": f.runner }, [
        el("td", { "data-label": FIT_COLS[0] }, [link(runnerOf(broker, f.runner), function () { openRunner(broker, f.runner, true); }), " ", el("span", { cls: "chip", text: f.state })]),
        el("td", { "data-label": FIT_COLS[1], text: zoneOf(broker, f.runner) }),
        el("td", { "data-label": FIT_COLS[2], text: f.speed_milli == null ? "-" : speedText(f.speed_milli) }),
        el("td", { "data-label": FIT_COLS[3], text: known(f.timeout_s) }),
        el("td", { "data-label": FIT_COLS[4], text: known(f.cpu) }),
        el("td", { "data-label": FIT_COLS[5], cls: f.fits ? "state-passed" : "state-failed", text: f.fits ? "fits" : "does not fit" }),
        el("td", { "data-label": FIT_COLS[6] }, (f.reasons || []).map(function (x) { return el("div", { text: x }); }))
      ]);
    });
    var table = el("table", { cls: "fits" }, [
      el("thead", {}, [el("tr", {}, FIT_COLS.map(function (h) { return el("th", { text: h }); }))]),
      el("tbody", { id: profile ? "profile-fits" : "card-fits" }, rows)
    ]);
    var list = rows.length ? [el("div", { cls: "scroll" }, [table])] : silent.length ? [] : [el("p", { cls: "note", text: profile ? "No broker knows a runner." : "The broker knows no runner." })];
    if (c.note) list.unshift(el("p", { cls: "note", text: c.note }));
    pane.replaceChildren.apply(pane, [note].concat(list));
  }
  function zoneOf(broker, name) {
    var card = cardOf(broker, name), row = card && card.rows.filter(function (r) { return r.label === "zone"; })[0];
    return row ? row.value : "";
  }
  function jobsOf(broker, name) {
    var mine = S.data.jobs.filter(function (j) { return !slotOf(j) && j.broker === broker && j.detail.summary.runner === name; });
    return mine.filter(function (j) { var st = j.detail.summary.state; return FINAL.indexOf(st) < 0 && st !== "queued"; }).slice(0, 1);
  }
  function jobsCell(broker, name) {
    var kids = [];
    jobsOf(broker, name).forEach(function (j) {
      var s = j.detail.summary;
      kids.push(el("div", {}, [link(s.job, function () { openJob(j, true); }), " " + shown(s) + (s.profile ? " (" + s.profile + ")" : "")]));
    });
    return kids.length ? el("dd", { cls: "jobs" }, kids) : null;
  }
  function heldCell(broker, r) {
    var m = /^(.*) by (\S+)(.*)$/.exec(r.value), j = m && holderOf(broker, m[2]);
    if (!j) return el("dd", { text: r.value });
    return el("dd", {}, [m[1] + " by ", link(m[2], function () { openJob(j, true); }), m[3]]);
  }
  var CAPS = [["platforms", "platform"], ["max_job_timeout_s", "timeout_s"], ["mem_mb", "mem_mb"], ["cpu", "cpu"], ["disk", "disk_mb"], ["programs", "programs"], ["tags", "tags"], ["tag held", "exclusive"], ["", "exclusive_dir"],
    ["services", "services"], ["cache", "cache"], ["commands", "commands"], ["zone", "zones"], ["", "variants"], ["secrets", "secrets"], ["", "args"], ["job_env", ""], ["min_mem_mb", ""], ["min_free_disk_mb", ""], ["enforcement", ""]];
  function capIndex(label, side) {
    if (!label) return -1;
    for (var i = 0; i < CAPS.length; i++) { if (CAPS[i][side] === label) return i; }
    return -1;
  }
  function splitRows(rows, side) {
    var rest = [], caps = [], last = null;
    rows.forEach(function (r) {
      var i = r.label === "" && last ? last.i : capIndex(r.label, side);
      if (i < 0) { rest.push(r); last = null; return; }
      caps.push({ i: i, n: caps.length, r: r });
      last = { i: i };
    });
    caps.sort(function (a, b) { return a.i - b.i || a.n - b.n; });
    return { rest: rest, caps: caps.map(function (c) { return c.r; }) };
  }
  function sectionHead(dl, text) {
    dl.appendChild(el("dt", { cls: "section-head", text: text }));
    dl.appendChild(el("dd", { cls: "section-head", text: "" }));
  }
  function cardOf(broker, name) {
    return (S.data.runner_cards || []).filter(function (c) { return c.broker === broker && c.runner === name; })[0] || null;
  }
  function fillRunner(broker, name) {
    var card = cardOf(broker, name), dl = $("node-card-fields");
    $("node-card-title").textContent = name;
    dl.replaceChildren();
    if (!card) {
      dl.appendChild(el("dt", { text: "" }));
      dl.appendChild(el("dd", { text: "This snapshot carries no card for this runner." }));
    } else {
      var unmanaged = card.rows.some(function (r) { return r.label === "kind" && r.value.indexOf("unmanaged") === 0; });
      var jobs = jobsCell(broker, name), parts = splitRows(card.rows.filter(function (r) { return r.label !== "jobs"; }), 0);
      if (unmanaged) parts = { rest: parts.rest.concat(parts.caps), caps: [] };
      var put = function (r) {
        dl.appendChild(el("dt", { text: r.label }));
        dl.appendChild(r.label === "tag held" ? heldCell(broker, r) : el("dd", { cls: r.tone && r.tone !== "plain" ? "tone-" + r.tone : "", text: r.value }));
      };
      if (!unmanaged) sectionHead(dl, "Description");
      parts.rest.forEach(put);
      if (jobs) { dl.appendChild(el("dt", { text: "job" })); dl.appendChild(jobs); }
      if (parts.caps.length) { sectionHead(dl, "Provided capabilities"); parts.caps.forEach(put); }
    }
    $("node-card").hidden = false;
  }
  function fillNode(m) {
    if (S.nodeRunner) {
      var known = m.host.concat(m.container).some(function (r) { return r.name === S.nodeRunner; });
      if (known || cardOf(m.broker, S.nodeRunner)) { fillRunner(m.broker, S.nodeRunner); return; }
      S.nodeRunner = null;
    }
    $("node-card-title").textContent = m.broker;
    var f = [["Zone", m.zone], ["State", m.state === "online" ? "online" : "no connection"], ["Roles", m.roles.join(", ")], ["OS", m.os], ["Version", m.version], ["Disk free", m.diskFreeMb == null ? null : gb(m.diskFreeMb)], ["Pool", m.pool ? poolText(m.pool) : null], ["Queue", queueText(m)],
      ["Orders in outbox", m.outbox == null ? null : String(m.outbox)]];
    var dl = $("node-card-fields");
    dl.replaceChildren();
    f.forEach(function (p) { if (p[1] != null && p[1] !== "") { dl.appendChild(el("dt", { text: p[0] })); dl.appendChild(el("dd", { text: String(p[1]) })); } });
    var runnerField = function (where) {
      return function (r) {
        dl.appendChild(el("dt", { text: "Runner" }));
        var tail = r.unmanaged ? " · " + where + " · unmanaged · " + unmanagedWord(r.unmanaged) : " · " + where + " · " + r.state + " · " + capacity(r);
        dl.appendChild(el("dd", {}, [link(r.name, function () { openRunner(m.broker, r.name, true); }), tail]));
      };
    };
    m.host.forEach(runnerField("on the machine"));
    m.container.forEach(runnerField("container"));
    $("node-card").hidden = false;
  }
  function nodeSearch() {
    if (S.nodeSearch) return S.nodeSearch;
    var box = el("input", { type: "search", id: "node-search", placeholder: "runner or machine", "aria-label": "Find a runner or a machine" });
    box.value = S.nodeQuery;
    box.addEventListener("input", function () { S.nodeQuery = box.value; S.closedInSearch = {}; renderNodes(); });
    S.nodeSearch = box;
    return box;
  }
  function showSpeeds(request) {
    return request.then(function (r) {
      if (r.ok) return r.json().then(function (t) { S.speed.table = t; S.speed.error = ""; renderNodes(); });
      return r.text().then(function (t) { S.speed.error = r.status + " " + t; renderNodes(); });
    }).catch(function (e) { S.speed.error = String(e); renderNodes(); });
  }
  function askSpeeds() {
    S.speed.asked = true;
    return showSpeeds(fetch("/api/speeds", { credentials: "same-origin" }));
  }
  function toldSpeeds() {
    var table = (S.speed.table && S.speed.table.warnings) || [];
    return (S.speed.told || []).concat(table.filter(function (w) { return (S.speed.told || []).indexOf(w) < 0; }));
  }
  function speedsWaiting() {
    return ((S.speed.table || {}).rows || []).some(function (r) { return /waiting$/.test(r.measured); });
  }
  function measureSpeeds() {
    S.speed.busy = true;
    renderNodes();
    var done = function () { S.speed.busy = false; renderNodes(); };
    showSpeeds(post("/api/speeds/measure", {})).then(function () { S.speed.told = (S.speed.table && S.speed.table.warnings) || []; done(); });
  }
  function setSpeed(key) {
    var value = S.speed.typed.trim() || null;
    post("/api/speeds", { runner: key, value: value }).then(function (r) {
      if (r.ok) { S.speed.editing = ""; return askSpeeds(); }
      return r.text().then(function (t) { S.speed.error = r.status + " " + t; renderNodes(); });
    }).catch(function (e) { S.speed.error = String(e); renderNodes(); });
  }
  function speedInput(key) {
    var input = el("input", { type: "text", "aria-label": "Own speed of " + key });
    input.value = S.speed.typed;
    input.addEventListener("input", function () { S.speed.typed = input.value; });
    input.addEventListener("keydown", function (e) {
      e.stopPropagation();
      if (e.key === "Escape") { S.speed.editing = ""; S.speed.error = ""; renderNodes(); }
      else if (e.key === "Enter") { S.speed.typed = input.value; setSpeed(key); }
    });
    return input;
  }
  function ownCell(entry) {
    var td = el("td", { "data-label": "Own speed" });
    if (entry.fixed) { td.textContent = "-"; return td; }
    var key = entry.runner;
    td.appendChild(S.speed.editing === key ? speedInput(key) : el("button", { type: "button", cls: "val", title: "Click to set; empty removes it", "aria-label": "Change the own speed of " + key, text: entry.own || "-" }));
    td.addEventListener("click", function (e) {
      e.stopPropagation();
      if (S.speed.editing === key) return;
      S.speed.editing = key;
      S.speed.typed = entry.own || "";
      var input = speedInput(key);
      td.replaceChildren(input);
      input.focus();
    });
    return td;
  }
  function speedBar() {
    var button = el("button", { type: "button", id: "speed-measure", title: "Queue a measurement of one core of this machine and of every runner, ahead of the waiting orders", text: S.speed.busy ? "Measuring…" : "Measure" });
    button.disabled = S.speed.busy;
    button.addEventListener("click", measureSpeeds);
    var warnings = toldSpeeds();
    return el("div", { cls: "bar speed-bar" }, [button].concat(
      S.speed.error ? [el("span", { cls: "error", text: " " + S.speed.error })] : [],
      warnings.map(function (w) { return el("span", { cls: "note", text: " " + w }); })));
  }
  function sharedNames() {
    var owner = {}, shared = {};
    (S.data.runners || []).forEach(function (b) {
      b.runners.forEach(function (r) {
        var name = r.name.replace(/^local:/, "");
        if (owner[name] !== undefined && owner[name] !== b.broker) shared[name] = true;
        owner[name] = b.broker;
      });
    });
    return shared;
  }
  function nodeRows(model) {
    var rows = [], shared = sharedNames();
    model.machines.forEach(function (m) {
      if (m.matched) rows.push({ speed: null, measured: "", own: "", name: m.broker, kind: m.roles.join("+"), zone: m.zone || "", state: m.state, version: m.version || "", tags: "", free: m.pool ? m.pool.freeCpu + "/" + m.pool.totalCpu + " cores · " + gb(m.pool.freeMemMb) + "/" + gb(m.pool.totalMemMb) : "", queue: m.queue, open: function () { openMachine(m, false); } });
      m.host.concat(m.container).forEach(function (r) {
        var bare = r.name.replace(/^local:/, "");
        var key = m.broker + ":" + bare;
        var speed = !r.unmanaged && S.speed.table && (S.speed.table.rows || []).filter(function (s) { return s.runner === key; })[0];
        rows.push({ speed: speed || null, measured: speed ? speed.measured : "", own: speed ? speed.own || "-" : "", name: shared[bare] ? key : r.name, kind: r.unmanaged ? "unmanaged runner" : "runner", zone: r.zone || m.zone || "", state: r.state, version: r.version || "", tags: r.tags.join(", "), free: r.unmanaged ? "" : capacity(r), queue: "", open: function () { openRunner(m.broker, r.name, false); } });
      });
    });
    return rows;
  }
  var NODE_COLS = [["name", "Name"], ["kind", "Kind"], ["zone", "Zone"], ["state", "State"], ["version", "Version"], ["tags", "Tags"], ["free", "Free resources"], ["queue", "Queue"]];
  function nodeSelect(label, key, values) {
    if (S[key] && values.indexOf(S[key]) < 0) values = values.concat(S[key]);
    var sel = el("select", { "aria-label": label });
    sel.appendChild(el("option", { value: "", text: label + ": all" }));
    values.forEach(function (v) { sel.appendChild(el("option", { value: v, text: v })); });
    sel.value = S[key] || "";
    sel.addEventListener("change", function () { S[key] = sel.value; saveState(); renderNodes(); });
    return sel;
  }
  function brokerCheck(names, name) {
    var box = el("input", { type: "checkbox", "data-broker": name });
    box.checked = !S.nodeBrokers.length || S.nodeBrokers.indexOf(name) >= 0;
    box.addEventListener("change", function () {
      var chosen = (S.nodeBrokers.length ? S.nodeBrokers : names).filter(function (n) { return n !== name; });
      if (box.checked) chosen = chosen.concat(name);
      S.nodeBrokers = names.every(function (n) { return chosen.indexOf(n) >= 0; }) ? [] : chosen;
      saveState();
      renderNodes();
    });
    return el("label", {}, [box, " " + name]);
  }
  function nodeFilters(all) {
    var names = (S.data.brokers || []).map(function (b) { return b.name; });
    var zones = {}, states = {};
    var reset = el("button", { type: "button", id: "node-reset", text: "Reset filters" });
    reset.disabled = !filtersOn();
    reset.addEventListener("click", resetFilters);
    nodeRows(all).forEach(function (r) { if (r.zone) zones[r.zone] = 1; states[r.state] = 1; });
    return el("div", { cls: "bar node-filters menu-item" }, [el("span", { text: "Broker" })].concat(
      names.map(function (name) { return brokerCheck(names, name); }),
      [nodeSelect("Zone", "nodeZone", Object.keys(zones).sort()), nodeSelect("State", "nodeState", Object.keys(states).sort()), reset]));
  }
  function nodeTable(model) {
    var sort = S.nodeSort || { col: "name", dir: 1 };
    var rows = nodeRows(model);
    rows.sort(function (a, b) {
      var x = a[sort.col], y = b[sort.col];
      if (typeof x === "number" || typeof y === "number") return ((x === "" ? -1 : x) - (y === "" ? -1 : y)) * sort.dir;
      return String(x).localeCompare(String(y)) * sort.dir;
    });
    var cols = ((S.speed.table || {}).rows || []).length ? NODE_COLS.concat([["measured", "Speed measured"], ["own", "Own speed"]]) : NODE_COLS;
    var head = el("tr", {}, cols.map(function (c) {
      var th = el("th", { "data-nsort": c[0], text: c[1], tabindex: "0" });
      if (sort.col === c[0]) th.classList.add(sort.dir > 0 ? "asc" : "desc");
      var flip = function () { sortBy(c[0], sort.col === c[0] ? -sort.dir : 1); };
      th.addEventListener("click", flip);
      th.addEventListener("keydown", function (e) { if (e.key === "Enter") flip(); });
      return th;
    }));
    var body = rows.map(function (r) {
      var tr = el("tr", { cls: "node-row " + r.state, tabindex: "0", role: "button" }, cols.map(function (c) { return c[0] === "own" && r.speed ? ownCell(r.speed) : el("td", { "data-label": c[1], text: String(r[c[0]]) }); }));
      if (r.speed) tr.setAttribute("data-speed", r.speed.runner);
      tr.addEventListener("click", r.open);
      tr.addEventListener("keydown", function (e) { if (e.key === "Enter") r.open(); });
      return tr;
    });
    return el("div", { cls: "node-table" }, [el("table", { cls: "grid", id: "node-table" }, [el("thead", {}, [head]), el("tbody", {}, body)])]);
  }
  function nodeSwitch() {
    var view = nodeViewName();
    var pick = function (v) { S.nodeView = v; S.speed.asked = false; store("nodeView", v); renderNodes(); };
    var mk = function (v, text) {
      var b = el("button", { type: "button", cls: "lnk", text: text, "aria-pressed": String(view === v) });
      b.addEventListener("click", function () { pick(v); });
      return b;
    };
    return el("div", { cls: "bar view-switch" }, [mk("graph", "Graph"), mk("table", "Table")]);
  }
  function sizeView(box) {
    if (S.full) { box.style.height = ""; return; }
    if (!box.getBoundingClientRect || !window.innerHeight) return;
    box.style.height = "0px";
    var top = box.getBoundingClientRect().top + (window.scrollY || 0);
    var left = window.innerHeight - top - 12;
    box.style.height = Math.max(160, Math.floor(left < 240 ? window.innerHeight - 24 : left)) + "px";
  }
  function graphViewSize(box) {
    return { w: box.clientWidth || window.innerWidth || 1024, h: box.clientHeight || 640 };
  }
  function applyView() {
    var g = S.graph;
    if (!g || !g.stage) return;
    sizeView(g.box);
    var size = graphViewSize(g.box);
    g.shown = (S.full && S.view) || graphFit(g.width, g.height, size.w, size.h);
    g.stage.style.transform = "translate(" + g.shown.x + "px, " + g.shown.y + "px) scale(" + g.shown.k + ")";
  }
  function moveView(next) {
    S.view = next;
    applyView();
  }
  function zoomView(factor, x, y) {
    if (S.graph.shown) moveView(graphZoom(S.graph.shown, factor, x, y));
  }
  function graphPointers(box) {
    var pointers = {}, dragged = false;
    var spot = function (e) {
      var r = box.getBoundingClientRect ? box.getBoundingClientRect() : { left: 0, top: 0 };
      return { x: e.clientX - r.left, y: e.clientY - r.top };
    };
    var others = function (id) { return Object.keys(pointers).filter(function (k) { return k !== String(id); }).map(function (k) { return pointers[k]; }); };
    var drop = function (e) {
      delete pointers[e.pointerId];
      setTimeout(function () { dragged = false; }, 0);
    };
    box.addEventListener("wheel", function (e) {
      if (!S.full) return;
      e.preventDefault();
      if (!e.deltaY) return;
      var p = spot(e);
      zoomView(e.deltaY < 0 ? 1.15 : 1 / 1.15, p.x, p.y);
    }, { passive: false });
    box.addEventListener("pointerdown", function (e) {
      if (e.button || !S.full) return;
      if (e.isPrimary) pointers = {};
      dragged = false;
      var p = spot(e);
      pointers[e.pointerId] = { x: p.x, y: p.y, fromX: p.x, fromY: p.y, held: false };
    });
    box.addEventListener("pointermove", function (e) {
      var mine = pointers[e.pointerId];
      if (!mine) return;
      if (e.buttons === 0) { drop(e); return; }
      var p = spot(e), other = others(e.pointerId)[0];
      if (!mine.held && !other && Math.abs(p.x - mine.fromX) <= 4 && Math.abs(p.y - mine.fromY) <= 4) return;
      if (!mine.held) {
        mine.held = true;
        if (box.setPointerCapture) box.setPointerCapture(e.pointerId);
      }
      dragged = true;
      if (other) {
        var before = Math.hypot(mine.x - other.x, mine.y - other.y), after = Math.hypot(p.x - other.x, p.y - other.y);
        if (before && after) zoomView(after / before, (p.x + other.x) / 2, (p.y + other.y) / 2);
      } else if (S.graph.shown) {
        moveView(graphPan(S.graph.shown, p.x - mine.x, p.y - mine.y));
      }
      mine.x = p.x;
      mine.y = p.y;
    });
    box.addEventListener("pointerup", drop);
    box.addEventListener("pointercancel", drop);
    box.addEventListener("click", function (e) {
      if (!dragged) return;
      dragged = false;
      e.stopPropagation();
      e.preventDefault();
    }, true);
  }
  function setFull(on) {
    var g = S.graph, title = on ? "Exit full screen" : "Expand to full screen";
    S.full = on;
    S.view = null;
    g.box.className = on ? "graph-view full" : "graph-view";
    g.full.textContent = on ? "Collapse" : "Expand";
    g.full.setAttribute("title", title);
    g.full.setAttribute("aria-label", title);
    g.moves.forEach(function (b) { b.hidden = !on; });
    applyView();
  }
  function graphBox() {
    if (S.graph) return S.graph;
    var box = el("div", { cls: "graph-view" });
    var button = function (id, text, title, act) {
      var b = el("button", { type: "button", id: id, text: text, title: title, "aria-label": title });
      b.addEventListener("click", act);
      return b;
    };
    var around = function (factor) { var size = graphViewSize(box); zoomView(factor, size.w / 2, size.h / 2); };
    var moves = [
      button("g-in", "+", "Zoom in", function () { around(1.25); }),
      button("g-out", "−", "Zoom out", function () { around(1 / 1.25); }),
      button("g-fit", "Fit", "Fit the graph to the window", function () { moveView(null); })
    ];
    var full = button("g-full", "", "", function () { setFull(!S.full); });
    var tools = el("div", { cls: "graph-tools" }, moves.concat([full]));
    tools.addEventListener("pointerdown", function (e) { e.stopPropagation(); });
    graphPointers(box);
    window.addEventListener("resize", applyView);
    S.graph = { box: box, tools: tools, moves: moves, full: full, stage: null, width: 0, height: 0, shown: null };
    setFull(S.full);
    return S.graph;
  }
  function renderNodes() {
    var root = $("tab-nodes"), model = buildGraph(S.data, { showAll: S.showOld, query: S.nodeQuery, brokers: S.nodeBrokers, zone: S.nodeZone, state: S.nodeState });
    var all = buildGraph(S.data, { showAll: S.showOld, query: "" });
    var tableView = nodeViewName() === "table";
    renderMenu();
    if (!all.machines.length) { $("menu-nodes").replaceChildren(); root.replaceChildren(el("p", { text: "No machines known." })); $("node-card").hidden = true; return; }
    var opened = {};
    model.machines.forEach(function (m) { opened[m.broker] = othersOpen(m); });
    var lay = layoutGraph(model, opened), t = model.totals;
    var focused = Object.keys(S.toggles).filter(function (b) { return S.toggles[b] === document.activeElement; })[0];
    S.toggles = {};
    var tiles = [
      ["Runners online", t.runnersOnline + " of " + t.runnersAll + (t.hiddenOffline ? " (+" + t.hiddenOffline + " long offline)" : "")], ["Machines online", t.machinesOnline + " of " + t.machinesAll],
      ["Cores free", t.cpuFree + " of " + t.cpuTotal], ["Memory free", gb(t.memFreeMb) + " of " + gb(t.memTotalMb)],
      ["Disk free", t.diskFreeMb ? gb(t.diskFreeMb) : "—"], ["Runners working", String(t.working)], ["Orders waiting", String(t.waiting)]
    ].map(function (p) { return el("div", { cls: "tile" }, [el("span", { cls: "tile-label", text: p[0] }), el("strong", { text: p[1] })]); });
    var svg = svgEl("svg", { "class": "graph-lines", width: lay.width, height: lay.height, viewBox: "0 0 " + lay.width + " " + lay.height, "aria-hidden": "true" });
    lay.rings.forEach(function (r) {
      svg.appendChild(svgEl("ellipse", { "class": "ring", cx: r.cx, cy: r.cy, rx: r.rx, ry: r.ry }));
      svg.appendChild(svgEl("text", { "class": "ring-label", x: r.lx, y: r.ly, "text-anchor": "middle", text: r.zone }));
    });
    var stage = el("div", { cls: "graph" }, [svg]);
    stage.style.width = lay.width + "px"; stage.style.height = lay.height + "px";
    model.machines.forEach(function (m) {
      var b = lay.boxes[m.broker];
      if (model.centre !== null && m.broker !== model.centre) {
        svg.appendChild(svgEl("line", { "class": "link" + (m.state === "online" ? "" : " down"), x1: lay.centre.x, y1: lay.centre.y, x2: b.x + b.w / 2, y2: b.y + b.h / 2 }));
      }
    });
    model.machines.forEach(function (m) { stage.appendChild(nodeMachine(m, lay.boxes[m.broker])); });
    var box = nodeSearch(), typing = document.activeElement === box, from = box.selectionStart, to = box.selectionEnd;
    var q = S.nodeQuery.toLowerCase();
    var found = model.machines.some(function (m) { return m.broker !== model.centre || m.host.length + m.container.length > 0 || m.broker.toLowerCase().indexOf(q) >= 0; });
    var parts = [el("div", { cls: "tiles" }, tiles), nodeSwitch(), el("div", { cls: "bar node-search" }, [box])];
    var controls = nodeFilters(all), popped = menuOpen();
    $("menu-nodes").replaceChildren.apply($("menu-nodes"), popped ? [controls] : []);
    if (!popped) parts.push(controls);
    if (model.hidden) parts.push(el("p", { cls: "note", text: "hidden by filter: " + model.hidden }));
    if (!found) parts.push(el("p", { cls: "note", text: "No runner or machine matches." }));
    var toggle = oldToggle(t.hiddenOffline);
    if (toggle) parts.push(toggle);
    if (model.centre === null) parts.push(el("p", { cls: "note", text: "No local broker: machines are placed by their zone." }));
    if (tableView) {
      if (config.live) parts.push(speedBar());
      parts.push(el("div", { cls: "scroll" }, [nodeTable(model)]));
    } else {
      var view = graphBox();
      view.stage = stage;
      view.width = lay.width;
      view.height = lay.height;
      view.box.replaceChildren(stage, view.tools);
      parts.push(view.box);
    }
    root.replaceChildren.apply(root, parts);
    if (tableView && config.live && !S.speed.asked) askSpeeds();
    if (!tableView) applyView();
    if (!tableView && focused && S.toggles[focused]) S.toggles[focused].focus({ preventScroll: true });
    if (typing) {
      box.focus();
      if (from != null && box.setSelectionRange) box.setSelectionRange(from, to);
    }
    var open = buildGraph(S.data, { showAll: S.showOld, query: S.nodeQuery }).machines.filter(function (m) { return m.broker === S.node; })[0];
    if (open) fillNode(open); else $("node-card").hidden = true;
  }
  function pagerText(hp, loaded) {
    var older = loaded.filter(function (x) { return (x.j || x).stale; }).length, shown = loaded.length - older;
    if (!hp) return shown + " runs";
    var page = Math.floor(hp.offset / hp.limit) + 1, pages = Math.max(1, Math.ceil(hp.total / hp.limit));
    var most = hp.approximate ? "at most " : "";
    return "shown " + shown + " of " + most + hp.total + " runs, page " + page + " of " + most + pages + (older ? ", and " + older + " from an older answer" : "") + (hp.partial ? " (incomplete: not every broker answered)" : "");
  }
  function lastPage(total, limit) { return Math.floor(Math.max(0, total - 1) / limit) * limit; }
  function renderPager() {
    var hp = S.data.history_page, text = $("hp-text");
    var loaded = S.data.jobs.filter(function (j) { return j.list === "history"; });
    var query = snapshotQuery(), asking = config.live && S.shownQuery !== query, searching = asking && S.shownFilters !== historyQuery();
    $("hp-prev").disabled = searching || !hp || hp.offset <= 0;
    $("hp-next").disabled = searching || !hp || hp.offset + hp.limit >= hp.total;
    if (asking && S.failedQuery === query) { text.textContent = "The search failed: the hub gave no answer; it is made again with the next update."; return; }
    if (searching) { text.textContent = "searching… " + S.rows.length + " of the " + loaded.length + " runs loaded before match"; return; }
    if (asking) { text.textContent = "loading the page…"; return; }
    text.textContent = pagerText(hp, loaded);
  }
  function queueText(m) {
    if (!m.queue && m.note && m.state === "online") return "unknown";
    return m.queue + (m.queue === 1 ? " order" : " orders");
  }
  function silentText(silent, what) {
    var waited = (silent || []).filter(function (b) { return b.pending; }), lost = (silent || []).filter(function (b) { return !b.pending; });
    var parts = [];
    var many = waited.length > 1;
    if (waited.length) parts.push("still waiting for the answer" + (many ? "s" : "") + " of " + waited.map(function (b) { return b.broker; }).join(", ") + "; " + (many ? "their " : "its ") + what + " are added when " + (many ? "they come" : "it comes"));
    if (lost.length) parts.push(what + " may be missing or out of date, no answer from: " + lost.map(function (b) { return b.broker + " (" + b.note + ")"; }).join(", "));
    return parts;
  }
  function markAwaited(mark, silent, what) {
    var names = function (pending) { return (silent || []).filter(function (b) { return !!b.pending === pending; }).map(function (b) { return b.broker; }).join(", "); };
    var waited = names(true), lost = names(false);
    mark.textContent = [waited && "waiting: " + waited, lost && "no answer: " + lost].filter(Boolean).join(" · ");
    mark.title = silentText(silent, what).join(" · ");
    mark.tabIndex = mark.textContent ? 0 : -1;
    if (!mark.textContent) mark.classList.remove("open");
  }
  function tappable(mark) {
    var flip = function () { mark.classList.toggle("open", !!mark.textContent && !mark.classList.contains("open")); };
    mark.addEventListener("click", flip);
    mark.addEventListener("keydown", function (e) { if (e.key === "Enter") flip(); });
    return mark;
  }
  function showAwaited(ids, silent, what) { ids.forEach(function (id) { markAwaited($(id), silent, what); }); }
  function renderQueueCount(cut) {
    var lists = ["running", "queued", "outbox"];
    var all = S.data.jobs.filter(function (j) { return lists.indexOf(j.list) >= 0; }).length, seen = S.rows.length;
    var filtered = FILTERS.some(function (k) { return k !== "result" && !!S.filters[k]; });
    var jobs = function (n) { return n + (n === 1 ? " job" : " jobs"); };
    var of = filtered ? seen + " of " : "";
    $("queue-count").textContent = !cut ? of + jobs(all)
      : !filtered ? all + " of " + jobs(all + cut) + " listed"
      : of + all + " listed " + (all === 1 ? "job" : "jobs") + ", " + jobs(all + cut) + " in all";
  }
  function renderQueueNote() {
    var qc = S.data.queue_count, cut = !!qc && qc.total > qc.shown;
    renderQueueCount(cut ? qc.total - qc.shown : 0);
    $("queue-note").hidden = !cut;
    $("queue-note").textContent = cut ? "shown " + qc.shown + " of " + qc.total + " queued orders; the broker's list limit cut the rest" : "";
  }
  function brokerOptions() {
    var names = (S.data.brokers || []).map(function (b) { return b.name; }), chosen = S.filters.broker;
    var key = JSON.stringify([names, chosen && names.indexOf(chosen) < 0 ? chosen : ""]);
    if (key !== S.brokerKey) {
      S.brokerKey = key;
      loadOptions("f-broker", names.map(function (n) { return { v: n, t: n }; }), chosen, "any broker");
    }
    $("f-broker").value = chosen;
  }
  function pageTo(offset, limit) {
    S.hp = { offset: Math.max(0, offset), limit: limit };
    setSel(-1);
    if (S.tab === "history") renderPager();
    refresh();
  }

  function render() {
    document.querySelectorAll(".tabs button[data-tab]").forEach(function (b) { b.setAttribute("aria-selected", String(b.dataset.tab === S.tab)); });
    document.querySelectorAll(".tab").forEach(function (t) { t.hidden = t.id !== "tab-" + S.tab; });
    $("filters").hidden = S.tab === "stats" || S.tab === "nodes" || S.tab === "profiles";
    if (config.live) $("pf-filters").hidden = S.tab !== "profiles";
    $("f-result").hidden = S.tab !== "history";
    if (S.full && (S.tab !== "nodes" || nodeViewName() === "table")) setFull(false);
    brokerOptions();
    var shownSort = sortChoice();
    document.querySelectorAll("th[data-sort]").forEach(function (th) {
      th.classList.toggle("asc", th.dataset.sort === shownSort.col && shownSort.dir > 0);
      th.classList.toggle("desc", th.dataset.sort === shownSort.col && shownSort.dir < 0);
    });
    if (S.tab === "queue") { renderTable($("queue-body"), QCOLS); renderQueueNote(); showAwaited(["f-wait", "head-wait"], S.data.queue_silent, "orders"); }
    if (S.tab === "history") { renderTable($("history-body"), HCOLS); renderPager(); showAwaited(["f-wait", "head-wait"], S.data.history_silent, "runs"); }
    if (S.tab === "stats") { showAwaited(["head-wait"], awaitedLoad(), "figures"); if (S.load.drawn !== S.load.v) renderLoad(); }
    if (S.tab === "profiles") showAwaited(["head-wait"], [], "");
    if (S.tab === "nodes") { showAwaited(["head-wait"], [], ""); renderNodes(); }
    if (S.open) {
      var fresh = recordOf(S.cur && S.cur.type === "job" ? S.cur.job : S.open);
      if (fresh) fillCard(fresh);
    }
    if (S.cur && S.cur.type === "runner" && S.tab !== "nodes") fillRunner(S.cur.broker, S.cur.name);
    renderMenu();
  }

  function saveState() {
    var h = new URLSearchParams();
    h.set("tab", S.tab);
    FILTERS.forEach(function (k) { if (S.filters[k]) h.set(k, S.filters[k]); });
    if (S.sort.col) h.set("sort", (S.sort.dir < 0 ? "-" : "") + S.sort.col);
    LD_KEYS.forEach(function (k) { if (S.load[k] !== LD_DEFAULT[k]) h.set("ld_" + k, S.load[k]); });
    S.nodeBrokers.forEach(function (name) { h.append("n_broker", name); });
    if (S.nodeZone) h.set("n_zone", S.nodeZone);
    if (S.nodeState) h.set("n_state", S.nodeState);
    PF_FILTERS.forEach(function (k) { if (S.pf.filters[k]) h.set("pf_" + k, S.pf.filters[k]); });
    history.replaceState(null, "", "#" + h.toString());
    store("filters", JSON.stringify(S.filters));
    var keep = { show: S.load.show };
    LD_KEYS.forEach(function (k) { keep[k] = S.load[k]; });
    store("load", JSON.stringify(keep));
  }
  function restoreState() {
    var h = new URLSearchParams(location.hash.slice(1)), saved = {};
    try { saved = JSON.parse(load("filters") || "{}") || {}; } catch (e) { saved = {}; }
    var fromHash = FILTERS.some(function (k) { return h.has(k); });
    S.filters = {};
    FILTERS.forEach(function (k) { S.filters[k] = (fromHash ? h.get(k) : saved[k]) || ""; $("f-" + k).value = S.filters[k]; });
    var tab = h.get("tab") || "queue";
    S.tab = tab === "runners" || tab === "brokers" ? "nodes" : TABS.indexOf(tab) >= 0 && (config.live || tab !== "profiles") ? tab : "queue";
    S.nodeBrokers = h.getAll("n_broker");
    S.nodeZone = h.get("n_zone") || "";
    S.nodeState = h.get("n_state") || "";
    PF_FILTERS.forEach(function (k) { S.pf.filters[k] = h.get("pf_" + k) || ""; if (config.live) $("pf-f-" + k).value = S.pf.filters[k]; });
    var savedLoad = {};
    try { savedLoad = JSON.parse(load("load") || "{}") || {}; } catch (e) { savedLoad = {}; }
    var ldHash = LD_KEYS.some(function (k) { return h.has("ld_" + k); }), choice = {};
    LD_KEYS.forEach(function (k) { choice[k] = ldHash ? h.get("ld_" + k) : savedLoad[k]; });
    loadChoice(choice, savedLoad);
    var sort = (h.get("sort") || "").replace(/^(-?)label$/, "$1client_label");
    S.sort = { col: sort.replace(/^-/, ""), dir: sort.charAt(0) === "-" ? -1 : 1 };
  }

  function movesText(j) {
    var asked = S.cur && S.cur.moves || [], read = j.moved_from || [];
    var from = (asked.length >= read.length ? asked : read).filter(function (b) { return b !== j.broker; }), way = from.concat(j.broker || []);
    if (isMoved(j.detail.summary)) {
      var next = goesOn(recordsOf(j));
      way.push(next && next.broker || "another broker");
    } else if (!from.length) return null;
    return way.join(" → ");
  }
  function askMoves(j) {
    var c = S.cur, s = j.detail.summary;
    var gave = recordsOf(j).filter(function (o) { return isMoved(o.detail.summary); }).map(function (o) { return [o.broker, o.moved_from]; });
    var silent = (S.data.history_silent || []).map(function (b) { return b.broker; });
    var key = JSON.stringify([j.broker, isOver(j), j.moved_from, gave, silent]);
    if (!config.live || !c || c.type !== "job" || c.movesKey === key) return;
    c.movesKey = key;
    fetch("/api/moves/" + encodeURIComponent(s.job) + "?client=" + encodeURIComponent(s.client_label || ""), { credentials: "same-origin" }).then(function (r) { return r.ok ? r.json() : null; })
      .then(function (d) {
        if (c.movesKey !== key) return;
        if (!d || !Array.isArray(d.moved_from)) { c.movesKey = null; return; }
        if (!d.partial || d.moved_from.length >= (c.moves || []).length) c.moves = d.moved_from;
        if (S.cur === c && S.open) fillCard(S.open);
        if (d.partial && c.movesKey === key) c.movesKey = null;
      }).catch(function () { if (c.movesKey === key) c.movesKey = null; });
  }
  function fillCard(j) {
    S.open = j;
    var d = j.detail, s = d.summary, t = now(), was = S.step;
    if (S.stepAuto) {
      var live = (d.steps || []).filter(function (st) { return st.state === "running"; })[0];
      S.step = live ? live.name : "";
    }
    $("card-title").textContent = s.job + " · " + shown(s) + (j.stale ? " (stale: " + staleNote(j.broker).replace(/^stale: /, "") + ")" : "");
    var f = [["Project", s.project], ["Source", d.source], ["Run", d.github_run_url], ["Client label (--as)", s.label], ["Profile labels", (s.labels || []).join(", ")], ["Priority", j.priority], ["Client", s.client_label], ["Note", d.note],
      ["Directory", d.cwd], ["Profile", s.profile], ["Platform", s.platform], ["Runner", runnerOf(j.broker, s.runner)], ["Zone", s.zone], ["Rule", s.rule],
      ["Requests", j.requested && !(j.needs || []).length ? j.requested.mem_mb + " MB, " + j.requested.cpu + " CPU" + (j.requested.tags && j.requested.tags.length ? ", tags " + j.requested.tags.join(", ") : "") : null],
      ["Timeout", s.timeout_s && !(j.needs || []).length ? dur(s.timeout_s * 1000) : null],
      ["Broker", j.broker], [isRejected(s) ? "Rejected because" : "Waiting because", d.wait_reason], ["Queued", when(s.queued_at)], ["Exit code", s.exit_code], ["Outcome", j.ending], ["Moved", movesText(j)],
      ["Peak memory", s.peak_mem_mb != null ? s.peak_mem_mb + " MB" : null], ["Peak disk", s.peak_disk_mb != null ? s.peak_disk_mb + " MB" : null],
      ["CPU quota", s.cpu_held ? "reached (" + s.cpu_held.cores + (s.cpu_held.cores === 1 ? " core" : " cores") + ") for " + dur(s.cpu_held.held_ms) + " of " + dur(s.cpu_held.run_ms) : null],
      ["Secrets", (d.secrets || []).join(", ")]];
    var dl = $("card-fields");
    dl.replaceChildren();
    sectionHead(dl, "Description");
    f.forEach(function (p) {
      if (p[1] == null || p[1] === "") return;
      dl.appendChild(el("dt", { text: p[0] }));
      if (p[0] === "Runner" && s.runner && j.broker) {
        dl.appendChild(el("dd", {}, [link(String(p[1]), function () { openRunner(j.broker, s.runner, true); })]));
      } else {
        dl.appendChild(el("dd", { text: String(p[1]) }));
      }
    });
    if ((j.needs || []).length) {
      sectionHead(dl, "Requested");
      var asked = splitRows(j.needs, 1);
      asked.caps.concat(asked.rest).forEach(function (r) {
        dl.appendChild(el("dt", { text: r.label }));
        dl.appendChild(el("dd", { cls: r.tone && r.tone !== "plain" ? "tone-" + r.tone : "", text: r.value }));
      });
    }
    var steps = $("card-steps");
    S.stepCells = [];
    steps.replaceChildren.apply(steps, (d.steps || []).map(function (st) {
      var spent = st.started_at ? (st.finished_at || t) - st.started_at : 0;
      var state = st.state === "queued" && FINAL.indexOf(s.state) >= 0 ? "skipped" : st.state;
      var fill = el("div", { cls: "fill " + state });
      fill.style.width = (state === "skipped" ? 100 : Math.min(100, st.timeout_s ? 100 * spent / (st.timeout_s * 1000) : 0)) + "%";
      var row = el("button", { type: "button", cls: "step" + (st.name === S.step ? " chosen" : ""), "aria-pressed": String(st.name === S.step), title: "Show the log of this step" },
        [el("span", { text: st.name + " · " + state }), el("div", { cls: "track" }, [fill]), el("span", { text: dur(spent) + " / " + dur(st.timeout_s * 1000) })]);
      if (state === "running") S.stepCells.push({ label: row.children[2], fill: fill, st: st });
      row.addEventListener("click", function () { S.stepAuto = false; S.step = S.step === st.name ? "" : st.name; fillCard(S.open); showLog(); });
      return row;
    }));
    $("card-cancel").hidden = !config.live || FINAL.indexOf(s.state) >= 0;
    $("card").hidden = false;
    if (isOver(j) && !$("log-follow").disabled) finishFollow();
    if (!isOver(j) && $("log-follow").disabled) { $("log-follow").disabled = false; $("log-follow").checked = true; }
    askMoves(j);
    if (S.step !== was && S.log) showLog();
  }
  function finishFollow() {
    var f = $("log-follow");
    S.stick = f.checked;
    f.checked = false;
    f.disabled = true;
    loadLog();
  }
  function openCard(j) {
    var over = FINAL.indexOf(j.detail.summary.state) >= 0;
    $("log-follow").checked = !over;
    $("log-follow").disabled = over;
    S.stick = false;
    S.logGen += 1;
    S.stepAuto = true;
    S.log = "";
    S.noLog = false;
    fillCard(j);
    S.log = (j.last_lines || []).join("\n");
    showLog();
    loadLog();
  }
  function stepLog(text, name) {
    if (!name) return text;
    var out = [], on = false, found = false, head = "=== step ";
    var mine = /^( \|| ===| cancelled at | (passed|failed|timeout|skipped|cancelled)[ ,])/;
    text.split("\n").forEach(function (l) {
      if (l.indexOf(head) === 0 && /===\s*$/.test(l)) {
        var rest = l.slice(head.length);
        on = rest.indexOf(name) === 0 && mine.test(rest.slice(name.length));
        found = found || on;
      }
      if (on) out.push(l);
    });
    return found ? out.join("\n") : null;
  }
  function showLog() {
    var q = $("log-search").value.toLowerCase(), part = stepLog(S.log, S.step), all = part == null ? S.log : part;
    $("log-title").textContent = !S.step || S.noLog ? "Log" : part == null ? "Log (step " + S.step + " is not in the loaded part)" : "Log · step " + S.step;
    $("log-copy").disabled = $("log-download").disabled = !!S.noLog;
    var text = q ? all.split("\n").filter(function (l) { return l.toLowerCase().indexOf(q) >= 0; }).join("\n") : all;
    var pre = $("log");
    var top = pre.scrollTop;
    pre.textContent = text;
    if (($("log-follow").checked || S.stick) && !q) { pre.scrollTop = pre.scrollHeight; } else { pre.scrollTop = top; }
  }
  function loadLog() {
    if (!S.open) return;
    var id = S.open.detail.summary.job;
    if (!config.live) {
      S.noLog = config.logs[id] == null;
      S.log = !S.noLog ? config.logs[id] : config.with_logs ? "(no log)" : "(logs are not included in this snapshot)";
      showLog();
      return;
    }
    var gen = ++S.logGen;
    fetch("/api/log/" + encodeURIComponent(id), { credentials: "same-origin" }).then(function (r) { return r.ok ? r.text() : ""; })
      .then(function (t) { if (gen === S.logGen && S.open && S.open.detail.summary.job === id && t) { S.log = t; showLog(); S.stick = false; } }).catch(function () { return; });
  }
  function closeCard() { $("card").hidden = true; $("node-card").hidden = true; if (config.live) $("profile-card").hidden = true; S.node = null; S.nodeRunner = null; S.open = null; S.logGen += 1; NAV = []; S.cur = null; }

  function askCancel(jobs) {
    if (!jobs.length) return;
    S.cancelJobs = jobs;
    var list = $("cancel-list");
    list.replaceChildren.apply(list, jobs.map(function (j) { var s = j.detail.summary; return el("li", { text: s.job + " — " + (s.project || "") + " " + (s.label || "") + " (" + s.state + ")" }); }));
    $("cancel-error").textContent = "";
    $("cancel-reason").value = "";
    $("cancel-dialog").showModal();
  }
  function post(path, body) {
    return fetch(path, { method: "POST", credentials: "same-origin", headers: { "content-type": "application/json", "x-lr-csrf": csrf }, body: JSON.stringify(body) });
  }
  function doCancel() {
    var ids = S.cancelJobs.map(function (j) { return j.detail.summary.job; }), reason = $("cancel-reason").value || null;
    post("/api/cancel", { job: ids[0], reason: reason }).then(function (r) {
      if (r.ok) { $("cancel-dialog").close(); refresh(); return null; }
      return r.text().then(function (t) { $("cancel-error").textContent = r.status + " " + t; });
    }).catch(function (e) { $("cancel-error").textContent = String(e); });
  }

  function download(name, text, type) {
    var a = el("a", { download: name, href: URL.createObjectURL(new Blob([text], { type: type })) });
    document.body.appendChild(a); a.click(); a.remove();
    setTimeout(function () { URL.revokeObjectURL(a.href); }, 1000);
  }

  function tickTime() {
    if (!config.live) return;
    (S.waitCells || []).forEach(function (c) { c.td.textContent = row(c.j).wait; });
    var t = now();
    (S.stepCells || []).forEach(function (c) {
      var spent = (c.st.finished_at || t) - c.st.started_at;
      c.label.textContent = dur(spent) + " / " + dur(c.st.timeout_s * 1000);
      c.fill.style.width = Math.min(100, c.st.timeout_s ? 100 * spent / (c.st.timeout_s * 1000) : 0) + "%";
    });
  }

  var timer = null;
  function historyQuery() {
    return FILTERS.map(function (k) { return S.filters[k] ? "&h_" + k + "=" + encodeURIComponent(S.filters[k]) : ""; }).join("");
  }
  function snapshotQuery() { return "history_offset=" + S.hp.offset + "&history_limit=" + S.hp.limit + historyQuery(); }
  function refresh() {
    if (!config.live) return;
    var n = ++S.snapN, query = snapshotQuery();
    if (S.failedQuery) { S.failedQuery = ""; if (S.tab === "history") renderPager(); }
    fetch("/api/snapshot?" + query, { credentials: "same-origin" }).then(function (r) { return r.ok ? r.json() : null; })
      .then(function (d) {
        if (n <= S.shownN || query !== snapshotQuery()) return;
        if (!d) throw new Error("no snapshot");
        S.shownN = n;
        S.data = d;
        showsQuery();
        if (speedsWaiting()) S.speed.asked = false;
        render();
        stepBack(d.history_page);
      }).catch(function () {
        if (n !== S.snapN || query === S.shownQuery) return;
        S.failedQuery = query;
        if (S.tab === "history") renderPager();
      });
    if (S.open && $("log-follow").checked) loadLog();
    if (runsShown()) askRuns(S.cur);
  }
  function showsQuery() { S.shownQuery = snapshotQuery(); S.shownFilters = historyQuery(); S.failedQuery = ""; }
  function stepBack(hp) {
    if (hp && !hp.partial && S.hp.offset > 0 && S.hp.offset >= hp.total) pageTo(lastPage(hp.total, S.hp.limit), S.hp.limit);
  }
  function schedule() { if (!timer) timer = setTimeout(function () { timer = null; refresh(); }, 300); }
  function connect() {
    var conn = $("conn"), hint = $("conn-hint"), downSince = null;
    var es = new EventSource("/api/events");
    es.onopen = function () { downSince = null; hint.hidden = true; conn.textContent = "live"; conn.className = "conn live"; refresh(); askLate("hub"); };
    es.onerror = function () {
      conn.textContent = "reconnecting…"; conn.className = "conn down";
      if (downSince === null) downSince = Date.now();
      if (Date.now() - downSince >= 60000) {
        hint.textContent = "The hub may have restarted and this link no longer works: run `localrunner dashboard` for a new one.";
        hint.hidden = false;
      }
    };
    es.addEventListener("update", function (e) {
      schedule();
      var broker = null;
      try { broker = JSON.parse(e.data).broker; } catch (x) { return; }
      askLate(broker || "hub");
    });
  }

  function move(delta) {
    var n = (S.rows || []).length;
    if (!n) return;
    setSel(Math.max(0, Math.min(n - 1, S.sel + delta)));
    render();
    var tr = document.querySelector("tbody tr.sel");
    if (tr) tr.focus();
  }
  var pendingG = false;
  document.addEventListener("keydown", function (e) {
    var typing = /^(INPUT|SELECT|TEXTAREA)$/.test(e.target.tagName);
    if (e.key === "Escape") { if (typing) e.target.blur(); if (menuOpen()) setMenu(false); else if (!S.full || S.open || S.node || S.cur) closeCard(); else if (!$("help-dialog").open && !$("cancel-dialog").open && !(config.live && $("forget-dialog").open)) setFull(false); return; }
    if (typing || e.ctrlKey || e.metaKey || e.altKey) return;
    if (pendingG) {
      pendingG = false;
      var tab = { q: "queue", h: "history", s: "stats", p: "profiles", n: "nodes" }[e.key];
      if (tab && (config.live || tab !== "profiles")) openTab(tab);
      return;
    }
    if (e.key === "/") { e.preventDefault(); setMenu(true); $(S.tab === "profiles" ? "pf-f-name" : "f-text").focus(); } else if (e.key === "j") { move(1); } else if (e.key === "k") { move(-1); } else if (e.key === "g") { pendingG = true; } else if (e.key === "?") { $("help-dialog").showModal(); } else if (e.key === "Enter" && S.rows && S.rows[S.sel]) { openRow(S.rows[S.sel].j, false); }
  });

  function openTab(t) { S.tab = t; S.pf.editing = false; setSel(-1); saveState(); render(); askTab(); }
  function askTab() { if (S.tab === "stats") askLoad(); if (S.tab === "profiles") askProfiles(); }
  if (config.live) {
    $("pf-project").addEventListener("change", function (e) { S.pf.project = e.target.value; dropRows(); askProfiles(); });
    $("pf-forget").addEventListener("click", askForget);
    $("forget-no").addEventListener("click", function () { $("forget-dialog").close(); });
    $("forget-yes").addEventListener("click", doForget);
    $("pf-reset").addEventListener("click", resetFilters);
    PF_FILTERS.forEach(function (k) { $("pf-f-" + k).addEventListener("input", function (e) { S.pf.filters[k] = e.target.value; saveState(); drawProfiles(); }); });
    $("profile-card-close").addEventListener("click", closeCard);
    $("profile-card-back").addEventListener("click", back);
    PROFILE_TABS.forEach(function (t) { $("profile-tab-" + t).addEventListener("click", function () { setProfileTab(t); }); });
    var turn = function (step) { var r = runsOf(S.cur); pageRuns(S.cur, r.offset + step * r.limit, r.limit); };
    $("pr-prev").addEventListener("click", function () { turn(-1); });
    $("pr-next").addEventListener("click", function () { turn(1); });
    $("pr-size").addEventListener("change", function (e) { pageRuns(S.cur, 0, Number(e.target.value) || 20); });
  }
  function dropRows() {
    var page = S.pf.page;
    if (!page) return;
    S.pf.page = { projects: page.projects, project: S.pf.project, loading: true, rows: [], orphans: [] };
    drawProfiles();
  }
  document.querySelectorAll(".tabs button[data-tab]").forEach(function (b) { b.addEventListener("click", function () { openTab(b.dataset.tab); }); });
  ["group", "metric"].forEach(function (k) {
    $("ld-" + k).addEventListener("change", function (e) {
      S.load[k] = e.target.value;
      if (S.load.group !== "broker" && S.load.metric === "fill") S.load.metric = "busy";
      saveState();
      renderLoad();
    });
  });
  ["period", "hours"].concat(LD_FILTERS).forEach(function (k) {
    $("ld-" + k).addEventListener("change", function (e) {
      if (k === "hours") e.target.value = String(loadHours(e.target.value));
      S.load[k] = e.target.value; saveState(); askLoad();
    });
  });
  LD_SHOW.forEach(function (k) {
    $("ld-show-" + k).addEventListener("change", function (e) { S.load.show[k] = !!e.target.checked; saveState(); renderLoad(); });
  });
  $("ld-refresh").addEventListener("click", askLoad);
  ["f-reset", "ld-reset"].forEach(function (id) { $(id).addEventListener("click", resetFilters); });
  $("menu-toggle").addEventListener("click", function () { setMenu(!menuOpen()); });
  $("menu-close").addEventListener("click", function () { setMenu(false); });
  $("menu").addEventListener("click", function (e) { if (e.target === $("menu")) setMenu(false); });
  if (narrow.addEventListener) narrow.addEventListener("change", function () { if (!narrow.matches) setMenu(false); if (S.tab === "stats") renderLoad(); });
  $("sort-col").addEventListener("change", function (e) { sortBy(e.target.value, 1); });
  $("sort-dir").addEventListener("click", function () { var sort = sortChoice(); if (sort.col) sortBy(sort.col, -sort.dir); });
  document.querySelectorAll("th[data-sort]").forEach(function (th) {
    th.addEventListener("click", function () { var c = th.dataset.sort; S.sort = { col: c, dir: S.sort.col === c ? -S.sort.dir : 1 }; saveState(); render(); });
  });
  FILTERS.forEach(function (k) { $("f-" + k).addEventListener("input", function (e) { S.filters[k] = e.target.value; S.hp.offset = 0; setSel(-1); saveState(); render(); if (config.live) schedule(); }); });
  $("hp-prev").addEventListener("click", function () { pageTo(S.hp.offset - S.hp.limit, S.hp.limit); });
  $("hp-next").addEventListener("click", function () { pageTo(S.hp.offset + S.hp.limit, S.hp.limit); });
  $("hp-size").addEventListener("change", function (e) { pageTo(0, Number(e.target.value) || 20); });
  $("card-close").addEventListener("click", closeCard);
  $("node-card-close").addEventListener("click", closeCard);
  $("card-back").addEventListener("click", back);
  $("node-card-back").addEventListener("click", back);
  CARD_TABS.forEach(function (t) { $("card-tab-" + t).addEventListener("click", function () { setTab(t); }); });
  $("card-cancel").addEventListener("click", function () { if (S.open) askCancel([S.open]); });
  $("cancel-no").addEventListener("click", function () { $("cancel-dialog").close(); });
  $("cancel-yes").addEventListener("click", doCancel);
  ["f-wait", "ld-wait", "head-wait"].forEach(function (id) { tappable($(id)); });
  $("help").addEventListener("click", function () { $("help-dialog").showModal(); });
  $("help-close").addEventListener("click", function () { $("help-dialog").close(); });
  $("log-search").addEventListener("input", showLog);
  $("log-follow").addEventListener("change", showLog);
  $("log").addEventListener("scroll", function () {
    var f = $("log-follow"), pre = $("log");
    if ((f.checked || S.stick) && pre.scrollHeight - pre.scrollTop - pre.clientHeight > 8) { f.checked = false; S.stick = false; }
  });
  $("log-copy").addEventListener("click", function () { if (navigator.clipboard) navigator.clipboard.writeText($("log").textContent); });
  $("log-download").addEventListener("click", function () { if (S.open) download(S.open.detail.summary.job + ".log", S.log, "text/plain"); });

  window.addEventListener("hashchange", function () {
    var before = historyQuery();
    restoreState();
    if (historyQuery() !== before) S.hp.offset = 0;
    setSel(-1);
    render();
    if (config.live) schedule();
    askTab();
  });
  if (!config.live) document.querySelectorAll(".live-only").forEach(function (n) { n.classList.add("hidden-mode"); });
  S.filters = {};
  showsQuery();
  restoreState();
  render();
  askTab();
  if (config.live) {
    connect();
    setInterval(function () { if (S.open && $("log-follow").checked) loadLog(); }, 2000);
    setInterval(tickTime, 1000);
  }
}());

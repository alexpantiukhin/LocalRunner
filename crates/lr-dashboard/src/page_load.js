var LRLoad = (function () {
  "use strict";
  var TITLES = { busy: "Busy time", runs: "Runs", fill: "Resource fill of the broker (memory and CPU in use / capacity)" };
  var STATS = ["min", "avg", "median", "p95", "max"];
  function el(tag, attrs, kids) {
    var n = document.createElement(tag);
    Object.keys(attrs || {}).forEach(function (k) {
      if (k === "text") { n.textContent = attrs[k]; } else if (k === "cls") { n.className = attrs[k]; } else { n.setAttribute(k, attrs[k]); }
    });
    (kids || []).forEach(function (c) { if (c != null) n.appendChild(typeof c === "string" ? document.createTextNode(c) : c); });
    return n;
  }
  function dur(ms) {
    if (ms == null) return "";
    var s = Math.round(ms / 1000);
    if (s < 60) return s + "s";
    if (s < 3600) return Math.floor(s / 60) + "m" + (s % 60) + "s";
    return Math.floor(s / 3600) + "h" + Math.floor(s % 3600 / 60) + "m";
  }
  function gb(mb) { return (Math.round(mb / 102.4) / 10) + " GB"; }
  function share(part, all) { return all ? Math.round(100 * part / all) : 0; }
  function hint(text) { return el("p", { cls: "hint", text: text }); }
  function isOld(report, broker) { return (report.stale || []).indexOf(broker) >= 0; }
  function anyOld(report) { return !!(report.stale || []).length; }
  function rowOld(report, r, group) { return group === "client" ? anyOld(report) : isOld(report, group === "broker" ? r.name : r.broker); }
  function block(name, title, kids, old) {
    return el("div", { cls: "group ld-block" + (old ? " stale" : ""), "data-block": name }, [el("h3", { text: title })].concat(kids));
  }
  function table(head, rows) {
    return el("div", { cls: "scroll" }, [el("table", { cls: "ld-table" }, [
      el("thead", {}, [el("tr", {}, head.map(function (h) { return el("th", { text: h }); }))]),
      el("tbody", {}, rows.map(function (r) { return el("tr", r.stale ? { cls: "stale" } : {}, r.map(function (v, i) { return el("td", { "data-label": head[i], text: v == null ? "" : String(v) }); })); }))
    ])]);
  }
  function title(r, group) {
    if (group === "broker") return r.name + " (" + r.runners + (r.runners === 1 ? " runner)" : " runners)");
    return group === "runner" && r.broker ? r.name + " · " + r.broker : r.name;
  }
  function ownMark(broker, metric, withOthers) {
    if (!broker || !broker.own_only) return null;
    var others = withOthers && broker.others;
    if (!others || !others.runs) return "own runs only";
    return "own runs only · others " + (metric === "runs" ? others.runs + (others.runs === 1 ? " run" : " runs") : dur(others.busy_ms));
  }
  function ownHint(brokers) {
    var names = brokers.filter(function (b) { return b.own_only; }).map(function (b) { return b.name; });
    if (!names.length) return null;
    return hint(names.join(", ") + ": only your own runs are counted (you do not own " + (names.length === 1 ? "this broker)." : "these brokers)."));
  }
  function loadBlock(report, rows, view) {
    var metric = view.group === "broker" || view.metric !== "fill" ? view.metric : "busy";
    var head = TITLES[metric] + " by " + view.group + " — " + view.span;
    var kids = [], merged = view.group === "client" && anyOld(report);
    var old = function (r) { return !merged && rowOld(report, r, view.group); };
    var mark = function (r) {
      if (view.group === "client") return null;
      var name = view.group === "broker" ? r.name : r.broker;
      var broker = (report.brokers || []).filter(function (b) { return b.name === name; })[0];
      return ownMark(broker, metric, view.group === "broker");
    };
    if (!rows.length) {
      kids.push(el("p", { text: "Nothing for this filter." }));
    } else if (metric === "fill") {
      var items = [];
      rows.forEach(function (r) {
        items.push({ stale: old(r), k: r.name + " · memory", v: r.mem_fill_bp || 0, cls: "m", t: r.mem_fill_bp == null ? "—" : Math.round(r.mem_fill_bp / 100) + "% of " + gb(r.mem_mb) + " on average" });
        items.push({ stale: old(r), k: r.name + " · CPU", v: r.cpu_fill_bp || 0, cls: "m", t: r.cpu_fill_bp == null ? "—" : Math.round(r.cpu_fill_bp / 100) + "% of " + r.cpu + " cores on average", note: mark(r) });
      });
      kids.push(el("div", { cls: "scroll" }, [LRCharts.bars(head, items, 10000, true)]));
    } else {
      var key = metric === "runs" ? "runs" : "busy_ms";
      var all = rows.reduce(function (a, r) { return a + (r[key] || 0); }, 0);
      var top = Math.max.apply(null, rows.map(function (r) { return r[key] || 0; }).concat([1]));
      var item = function (r, k, sub) {
        var v = r[key] || 0;
        return { stale: old(r), note: sub ? null : mark(r), k: k, v: v, cls: "m", t: metric === "runs" ? v + " runs · " + share(v, all) + "%" : dur(v) + " · " + share(v, all) + "% of all busy time" };
      };
      if (view.group !== "broker") {
        kids.push(el("div", { cls: "scroll" }, [LRCharts.bars(head, rows.map(function (r) { return item(r, title(r, view.group)); }), top, true)]));
      } else {
        rows.forEach(function (r) {
          var open = !!(view.open && view.open[r.name]);
          var line = el("div", { cls: "ld-row", "data-broker": r.name, role: "button", tabindex: "0", "aria-expanded": String(open) },
            [LRCharts.bars(head, [item(r, (open ? "▾ " : "▸ ") + title(r, "broker"))], top, true)]);
          line.addEventListener("click", function () { if (view.toggle) view.toggle(r.name); });
          line.addEventListener("keydown", function (e) { if ((e.key === "Enter" || e.key === " ") && view.toggle) { if (e.preventDefault) e.preventDefault(); view.toggle(r.name); } });
          kids.push(el("div", { cls: "scroll" }, [line]));
          if (!open) return;
          var subs = (report.runners || []).filter(function (x) { return x.broker === r.name; });
          kids.push(el("div", { cls: "scroll ld-sub", "data-runners-of": r.name }, [subs.length
            ? LRCharts.bars(head, subs.map(function (x) { return item(x, "  " + x.name, true); }), top, true)
            : el("p", { cls: "hint", text: "No runner of this broker in the report." })]));
        });
      }
    }
    var own = ownHint(report.brokers || []);
    if (own) kids.push(own);
    if (view.group === "broker") kids.push(hint((metric === "fill" ? "" : "Click a broker to see its runners. ") + "Resource fill (memory, CPU) is shown for brokers only: a runner takes one order at a time, so its fill says nothing; the broker pool does."));
    return block("group", head, kids, merged);
  }
  function waitRow(name, s) { return [name, s.count].concat(STATS.map(function (k) { return dur(s[k]); })); }
  function hubBlock(report) {
    var rows = [];
    if (report.wait_ms) rows.push(waitRow("all orders", report.wait_ms));
    (report.clients || []).forEach(function (c) { if (c.wait_ms) rows.push(waitRow("by client: " + c.name, c.wait_ms)); });
    return block("hub", "Hub: waiting in the queue", [
      hint("Waiting belongs to the hub, not to a runner: an order waits for any suitable runner, so it is not split by runner or broker."),
      rows.length ? table(["wait", "orders"].concat(STATS), rows) : el("p", { text: "No order waited in this period." })
    ], anyOld(report));
  }
  var MEASURES = [
    ["Run time", "run_ms", dur],
    ["Requested memory, MB", "req_mem_mb", String],
    ["Requested CPU, cores", "req_cpu", String],
    ["Requested timeout", "req_timeout_s", function (s) { return dur(s * 1000); }],
    ["Peak memory measured, MB", "peak_mem_mb", String],
    ["Peak vs requested memory, %", "peak_vs_req_pct", String]
  ];
  function jobsBlock(report, rows, view) {
    var kids = [], merged = view.group === "client" && anyOld(report);
    rows.forEach(function (r) {
      var own = [];
      own.push(el("h4", { text: title(r, view.group) + " — " + r.runs + (r.runs === 1 ? " job" : " jobs") }));
      own.push(table([""].concat(STATS), MEASURES.map(function (m) {
        var s = r[m[1]];
        return [m[0]].concat(STATS.map(function (k) { return s ? m[2](s[k]) : "—"; }));
      })));
      kids.push(!merged && rowOld(report, r, view.group) ? el("div", { cls: "stale" }, own) : el("div", {}, own));
    });
    if (!rows.length) kids.push(el("p", { text: "Nothing for this filter." }));
    kids.push(hint("avg is pulled by outliers, so median and p95 stand next to it. Requested = what the order declares (memory, CPU, timeout); peak = measured on the runner. One table per group chosen above."));
    return block("jobs", "Jobs: run time and requested resources", kids, merged);
  }
  function line(report, r, cells) {
    cells.stale = isOld(report, r.broker);
    return cells;
  }
  function lostBlock(report) {
    var rows = (report.runners || []).map(function (r) { return line(report, r, [r.name, r.broker || "", r.lost || 0]); });
    return block("lost", "Lost runs (the runner disappeared during the run)", [
      rows.length ? table(["runner", "broker", "lost runs"], rows) : el("p", { text: "No runner in this report." })
    ]);
  }
  function whyBlock(report) {
    var rows = (report.runners || []).filter(function (r) { return r.only_here != null; });
    if (!rows.length) return null;
    return block("why", "Why the skew: orders that fit only one runner", [
      table(["runner", "broker", "fit only this runner", "could go to any runner"],
        rows.map(function (r) { return line(report, r, [r.name, r.broker || "", r.only_here, r.any || 0]); })),
      hint("An order that fits only one runner waits for that runner, however free the others " +
        "are; an order that could go to any runner goes to the first free one."),
      hint("The verdict is computed from the stored requirements of the orders against the " +
        "runners as they are now, not as they were then. It is judged for you, the viewer of " +
        "this page: the zone of a runner is taken from where you ask, so for the client that " +
        "sent an order other runners may fit.")
    ]);
  }
  function rejectedBlock(report) {
    if (!report.rejected) return null;
    var hubNote = hint("Refusals made by the hub itself are not counted here.");
    if (!report.rejected.length) return block("rejected", "Rejected orders", [el("p", { text: "No order was rejected by a broker in this period." }), hubNote], anyOld(report));
    return block("rejected", "Rejected orders", [
      table(["reason", "orders", "example", "clients"],
        report.rejected.map(function (r) { return [r.code, r.orders, r.example || "", (r.clients || []).join(", ")]; })),
      hint("Orders a broker refused at intake. They never ran, so they are in no other figure on this tab."),
      hubNote
    ], anyOld(report));
  }
  /**
   * Draws the blocks of the Stats tab into `root` from `report` (the JSON of a load report) as
   * `ask` chose them: `group`, `metric`, `span` (the period in words) and `show` (`hub`,
   * `jobs`, `lost`, `why`, `rejected`; the `why` block is left out when no runner row
   * carries `only_here`, and the `rejected` block when the report has no `rejected`, as from
   * older brokers), `open` (the brokers expanded into their runners),
   * `runner` (the runner filter; the rejected block is then one line saying to clear it)
   * and `toggle` (called with a broker name when its row is clicked). The figures of the brokers
   * in `report.stale` are grey, and so are the blocks that merge them with others.
   */
  function render(root, report, ask) {
    var rows = report[ask.group + "s"] || [], kids = [];
    var none = (report.without_load || []).filter(function (b) { return !isOld(report, b); });
    if (none.length) kids.push(el("p", { cls: "note", text: "No statistics from: " + none.join(", ") + "." }));
    if (report.truncated) kids.push(el("p", { cls: "note", text: "The broker holds more runs than were counted; the oldest are left out." }));
    kids.push(loadBlock(report, rows, ask));
    if (ask.show.hub) kids.push(hubBlock(report));
    if (ask.show.jobs) kids.push(jobsBlock(report, rows, ask));
    if (ask.show.lost) kids.push(lostBlock(report));
    if (ask.show.why) { var why = whyBlock(report); if (why) kids.push(why); }
    if (ask.show.rejected) {
      if (ask.runner) kids.push(block("rejected", "Rejected orders", [el("p", { text: "Rejected orders have no runner; clear the runner filter to see them." })]));
      else { var rej = rejectedBlock(report); if (rej) kids.push(rej); }
    }
    root.replaceChildren.apply(root, kids);
  }
  return { render: render };
}());

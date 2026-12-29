var handlers = {}, sources = [], logText = "", nextData = null, ids = {};
function El(tag, id) {
  var self = this;
  this.tagName = tag.toUpperCase(); this.id = id || ""; this.children = []; this.attrs = {}; this.listeners = {};
  this.style = {}; this.dataset = {}; this.value = ""; this.textContent = ""; this.hidden = false; this.className = "";
  this.checked = false;
  function has(c) { return self.className.split(" ").indexOf(c) >= 0; }
  this.classList = {
    add: function (c) { if (!has(c)) self.className = (self.className + " " + c).trim(); },
    remove: function (c) { self.className = self.className.split(" ").filter(function (x) { return x !== c; }).join(" "); },
    toggle: function (c, on) { if (on) { this.add(c); } else { this.remove(c); } },
    contains: has
  };
}
El.prototype.setAttribute = function (k, v) { this.attrs[k] = String(v); };
El.prototype.getAttribute = function (k) { return this.attrs[k] == null ? "" : this.attrs[k]; };
El.prototype.appendChild = function (c) { this.children.push(c); return c; };
El.prototype.contains = function (n) { return n === this || this.children.some(function (c) { return c.contains ? c.contains(n) : false; }); };
El.prototype.replaceChildren = function () {
  var active = document.activeElement;
  var lost = active && this.children.some(function (c) { return c.contains && c.contains(active); });
  if (lost) { document.activeElement = document.body; this.fire("focusout", { relatedTarget: null }); }
  this.children = Array.prototype.slice.call(arguments);
};
El.prototype.focus = function () { document.activeElement = this; };
El.prototype.blur = function () { if (document.activeElement === this) document.activeElement = document.body; };
El.prototype.setSelectionRange = function (a, b) { this.selectionStart = a; this.selectionEnd = b; };
El.prototype.addEventListener = function (t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); };
El.prototype.fire = function (t, more) { var self = this; (this.listeners[t] || []).forEach(function (f) { f(Object.assign({ target: self, preventDefault: function () {}, stopPropagation: function () {} }, more)); }); };
El.prototype.text = function () { return this.textContent + this.children.map(function (c) { return c.text ? c.text() : c.textContent; }).join(""); };
["showModal", "close", "remove", "click"].forEach(function (m) { El.prototype[m] = function () {}; });
var TABS = ["queue", "history", "stats", "profiles", "nodes"];
globalThis.document = {
  getElementById: function (id) { return ids[id] || (ids[id] = new El("div", id)); },
  querySelector: function () { return new El("meta"); },
  querySelectorAll: function (sel) {
    if (sel === "th[data-sort]") return heads;
    return sel === ".tab" ? TABS.map(function (t) { return document.getElementById("tab-" + t); }) : [];
  },
  createElement: function (t) { return new El(t); },
  createElementNS: function (ns, t) { return new El(t); },
  createTextNode: function (s) { return { textContent: s }; },
  addEventListener: function (t, f) { handlers["doc:" + t] = f; },
  body: new El("body")
};
document.activeElement = document.body;
globalThis.window = { addEventListener: function (t, f) { handlers[t] = f; } };
var heads = ["project", "job"].map(function (c) { var th = new El("th"); th.dataset.sort = c; return th; });
var narrow = { matches: true, listeners: [], addEventListener: function (t, f) { this.listeners.push(f); } };
window.matchMedia = function () { return narrow; };
globalThis.location = { search: "", hash: "" };
globalThis.history = { replaceState: function (a, b, h) { location.hash = h; } };
globalThis.localStorage = { getItem: function () { return null; }, setItem: function () {} };
var intervals = [];
globalThis.setInterval = function (f, ms) { intervals.push({ f: f, ms: ms }); return intervals.length; };
globalThis.EventSource = function () { var es = this; this.listeners = {}; this.addEventListener = function (t, f) { es.listeners[t] = f; }; sources.push(this); };
var fetches = [], routes = {}, urls = [], posts = [], loadData = null, loadFail = null;
globalThis.fetch = function (url, options) {
  if (options && options.method === "POST") posts.push({ url: String(url), body: JSON.parse(options.body) });
  fetches.push(url);
  urls.push(String(url));
  if (String(url).indexOf("/api/load") === 0) {
    var fail = loadFail;
    return Promise.resolve({ ok: !fail, status: fail ? fail.status : 200, json: function () { return Promise.resolve(fail ? null : loadData); }, text: function () { return Promise.resolve(fail ? fail.text : JSON.stringify(loadData)); } });
  }
  var route = Object.keys(routes).filter(function (k) { return url.indexOf(k) === 0; })[0];
  if (route) {
    var r = routes[route];
    return Promise.resolve({ ok: r.ok !== false, status: r.ok === false ? 404 : 200, json: function () { return Promise.resolve(r.body); }, text: function () { return Promise.resolve(JSON.stringify(r.body)); } });
  }
  return Promise.resolve({
    ok: true,
    json: function () { return Promise.resolve(nextData); },
    text: function () { return Promise.resolve(logText); }
  });
};
function tick() { return new Promise(function (r) { setTimeout(r, 5); }); }
function start(config, data) {
  document.getElementById("lr-config").textContent = JSON.stringify(config);
  document.getElementById("lr-data").textContent = JSON.stringify(data);
  nextData = data;
}

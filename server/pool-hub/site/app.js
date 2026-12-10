// MeshKore LLM · Network Monitor.
//
// Data: /pool/v1/events (server-sent events, a "stats" frame every 2 s and
// at least every 5 s), /pool/v1/stats as the fallback, and
// /pool/v1/history for the charts and totals (every minute).
//
// Reliability: a watchdog closes a stream that has sent no frame for 10 s
// (a half-open connection after a sleep or a network change sends nothing
// and raises no error), polls meanwhile, and reconnects with backoff. An
// EventSource that the browser closed for good (an HTTP error such as the
// proxy's 502 while the hub restarts) is reopened the same way. The page
// keeps the last good data: a frame without a list, or the near-empty
// frames of a hub that has just restarted while machines reconnect, never
// blank the tables.
//
// Node names come from strangers and may be host names: the page never shows
// them. A node is shown by an alias made from its public key (as the hub
// does since the monitor redesign), cluster ids by a short code. Everything
// is written with textContent.
"use strict";

// --- pure logic (tested with node: server/pool-hub/site/test) -------------

/** Seconds a restarted hub's frames may show fewer machines than before
 *  without being believed: machines reconnect and clusters are adopted. */
const SETTLE_SECS = 90;

/** Merge a frame into the last good view. Returns the view to render. */
function mergeFrame(prev, frame) {
  if (!frame || typeof frame !== "object" || Array.isArray(frame)) return prev || null;
  const out = Object.assign({}, frame);
  const uptime = frame.hub && Number.isFinite(frame.hub.uptime_secs) ? frame.hub.uptime_secs : null;
  const prevUptime = prev && prev.hub && Number.isFinite(prev.hub.uptime_secs) ? prev.hub.uptime_secs : null;
  const restarted = uptime !== null && prevUptime !== null && uptime + 5 < prevUptime;
  const settling = uptime !== null && uptime < SETTLE_SECS && prev && prev._stale_since_restart !== false;
  out._note = "";
  for (const key of ["nodes", "clusters"]) {
    const had = prev && Array.isArray(prev[key]) ? prev[key] : null;
    if (!Array.isArray(frame[key])) {
      out[key] = had || [];
      if (had) out._note = "partial update; showing the last full one";
    } else if (had && (restarted || settling) && frame[key].length < had.length) {
      out[key] = had;
      out._note = "hub restarted; machines are reconnecting";
    }
  }
  if (out._note && prev) {
    // Counters from the last full view, so the cards do not drop to zero.
    for (const k of ["nodes_online", "nodes_lending", "lent_bytes", "members", "nodes_total"]) {
      if ((out[k] || 0) < (prev[k] || 0)) out[k] = prev[k];
    }
  }
  out._stale_since_restart = !!(out._note && (restarted || settling));
  if (!Number.isFinite(out.nodes_total)) out.nodes_total = (out.nodes || []).length;
  return out;
}

/**
 * The live feed with a watchdog. `env` supplies EventSource, fetch, clock
 * and timers, so tests drive it without a browser.
 */
function createFeed(env) {
  const o = Object.assign({ staleMs: 10000, pollMs: 5000, maxBackoffMs: 30000, checkMs: 2000 }, env);
  let es = null;
  let lastFrame = 0;
  let backoff = 1000;
  let reconnectTimer = null;
  let pollTimer = null;
  let started = false;

  function frame(text, viaPoll) {
    let data;
    try {
      data = typeof text === "string" ? JSON.parse(text) : text;
    } catch {
      return; // a broken frame is skipped; the watchdog decides about the stream
    }
    o.onFrame(data);
    if (!viaPoll) {
      lastFrame = o.now();
      backoff = 1000;
      stopPolling();
      o.onStatus("live");
    }
  }

  async function poll() {
    try {
      const r = await o.fetch(o.pollUrl, { cache: "no-store" });
      if (!r.ok) throw new Error(String(r.status));
      frame(await r.json(), true);
      if (!es || es.readyState !== 1) o.onStatus("polling");
    } catch {
      o.onStatus("offline");
    }
  }

  function startPolling() {
    if (pollTimer) return;
    poll();
    pollTimer = o.setInterval(poll, o.pollMs);
  }

  function stopPolling() {
    if (pollTimer) o.clearInterval(pollTimer);
    pollTimer = null;
  }

  function drop(reason) {
    if (es) {
      es.close();
      es = null;
    }
    o.onStatus(reason);
    startPolling();
    if (reconnectTimer) return;
    const wait = backoff + Math.floor(o.random() * 500);
    backoff = Math.min(backoff * 2, o.maxBackoffMs);
    reconnectTimer = o.setTimeout(() => {
      reconnectTimer = null;
      connect();
    }, wait);
  }

  function connect() {
    if (!o.EventSource) return startPolling();
    if (es) es.close();
    lastFrame = o.now();
    es = new o.EventSource(o.url);
    es.addEventListener("stats", (e) => frame(e.data, false));
    es.onerror = () => {
      // CLOSED: the browser gave up (an HTTP error); we reopen it. Otherwise
      // it retries by itself; poll meanwhile so the page stays live.
      if (es && es.readyState === 2) drop("reconnecting");
      else startPolling();
    };
  }

  function check() {
    if (es && o.now() - lastFrame > o.staleMs) drop("stale");
  }

  return {
    start() {
      if (started) return;
      started = true;
      connect();
      o.setInterval(check, o.checkMs);
    },
    /** The tab came back: a stream that went quiet meanwhile is replaced now. */
    wake() {
      if (es && o.now() - lastFrame > o.staleMs) {
        backoff = 1000;
        drop("stale");
      }
    },
    check,
    _state: () => ({ es, backoff, polling: !!pollTimer, reconnecting: !!reconnectTimer }),
  };
}

/** SVG path for `values` in a w × h box, scaled to `max`. A null value
 *  (no data for that bucket: the hub was down, or no sample yet) is a gap,
 *  not a drop to zero. */
function linePath(values, w, h, max) {
  const n = values.length;
  if (n === 0) return "";
  const step = n > 1 ? w / (n - 1) : 0;
  const top = max > 0 ? max : 1;
  const parts = [];
  let pen = "M";
  values.forEach((v, i) => {
    if (v === null || v === undefined || !Number.isFinite(v)) {
      pen = "M";
      return;
    }
    parts.push(`${pen}${(i * step).toFixed(1)},${(h - (Math.max(0, v) / top) * h).toFixed(1)}`);
    pen = "L";
  });
  return parts.join(" ");
}

/** A node's version, short: `0.1.22`, or `0.1.22+93c3e00` for a source
 *  build (a `*` when it had local changes). Empty when unknown. */
function shortVersion(v) {
  if (typeof v !== "string" || !v) return "";
  const m = v.trim().match(/^v?(\d+\.\d+\.\d+)(?:[-+]([0-9A-Za-z.]+))?/);
  if (!m) return v.slice(0, 16);
  if (!m[2]) return m[1];
  const dirty = /\bdirty\b/.test(m[2]);
  const hash = m[2].replace(/\.?dirty/, "").replace(/^g/, "").slice(0, 7);
  return hash ? `${m[1]}+${hash}${dirty ? "*" : ""}` : m[1];
}

/** `X.Y.Z` of a version as numbers, or null. Build metadata is ignored. */
function versionParts(v) {
  const m = typeof v === "string" && v.trim().match(/^v?(\d+)\.(\d+)\.(\d+)/);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

function compareVersions(a, b) {
  const x = versionParts(a), y = versionParts(b);
  if (!x || !y) return 0;
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
  return 0;
}

/** The newest version among the nodes (by X.Y.Z), or "". */
function newestVersion(nodes) {
  let best = "";
  for (const n of nodes || []) {
    if (versionParts(n.version) && (!best || compareVersions(n.version, best) > 0)) best = n.version;
  }
  return best;
}

/** A node runs an older release than the newest in the pool. Unknown
 *  versions are not flagged. */
function updatePending(node, newest) {
  return !!newest && !!versionParts(node.version) && compareVersions(node.version, newest) < 0;
}

/** How a node keeps itself current (POOL43), for its tooltip:
 *  "self-updates (app) · checked 4 min ago · up to date". Null from nodes
 *  that do not report it (before 0.1.24). */
function updateLine(node) {
  const u = node && node.update;
  if (!u) return null;
  const how = { app: T("self-updates (app)"), headless: T("self-updates (headless)"), source: T("source build, updated by hand") }[u.mode] || u.mode;
  const secs = Math.max(0, u.checked_secs_ago | 0);
  const ago = secs < 90 ? T("just now") : secs < 5400 ? T("{n} min ago", { n: Math.round(secs / 60) }) : T("{n} h ago", { n: Math.round(secs / 3600) });
  const state = T((u.state || "").replace(/_/g, " "));
  return T("{how} · checked {ago}", { how, ago }) + (state ? " · " + state : "");
}

/** Requests of a history bucket by type, front door plans plus the
 *  members' own endpoints (what the heads finished beyond the front door). */
function requestTypes(b) {
  const r = b.requests || {};
  const ok = (p) => (r[p] && r[p].ok) || 0;
  let errors = 0;
  let frontOk = 0;
  for (const plan of Object.keys(r)) {
    for (const [outcome, n] of Object.entries(r[plan])) {
      if (outcome === "ok") frontOk += n;
      else errors += n;
    }
  }
  return {
    internal: ok("internal"),
    metered: ok("metered"),
    demo: ok("demo"),
    nodes: Math.max(0, (b.head_requests || 0) - frontOk),
    errors,
  };
}

/** The public name of a node: `node-` and the first six characters of its
 *  key. The `name` a hub sends is ignored: older hubs sent host names. */
function publicAlias(id) {
  const s = typeof id === "string" ? id.replace(/[^0-9a-zA-Z]/g, "") : "";
  return s ? `node-${s.slice(0, 6).toLowerCase()}` : "node-?";
}

/** A short, stable code for a cluster from its generation id. */
function clusterLabel(generation) {
  const n = Number(generation);
  if (!Number.isFinite(n) || n <= 0) return "-";
  return "C-" + n.toString(36).toUpperCase();
}

/** `Qwen3.6 35B-A3B (Q6_K)` → { name: "Qwen3.6 35B-A3B", quant: "Q6_K" }. */
function splitModel(name) {
  const s = String(name || "").trim();
  const m = s.match(/^(.*?)\s*\(([^()]+)\)\s*$/);
  return m ? { name: m[1], quant: m[2] } : { name: s, quant: "" };
}

/** What a node is doing, in four groups: `active` (in a cluster that
 *  serves, engine ready), `standby` (lending, waiting for a place, or its
 *  engine loading), `unavailable` (not lending, paused) and `error`. */
/** "needs 86.0 GB free on C:" when a node's disk cannot hold its model;
 *  for a node that serves anyway (its share over the link), what free
 *  space would let it keep the whole model, as information. */
function diskText(d) {
  if (!d || !(d.needs_free_bytes > 0)) return null;
  const gb = (b) => (b / 1e9).toFixed(1);
  const free = typeof d.free_bytes === "number" ? T(", {gb} GB free now", { gb: gb(d.free_bytes) }) : "";
  const vol = d.volume || T("its disk");
  if (d.over_link) return T("serving its share over the link; {gb} GB free on {vol} would let it keep the full model", { gb: gb(d.needs_free_bytes), vol }) + free;
  return T("needs {gb} GB free on {vol}", { gb: gb(d.needs_free_bytes), vol }) + free;
}

function nodeStatus(n, clusters) {
  const c = n.cluster ? (clusters || []).find((x) => x.generation === n.cluster) : null;
  if (n.engine === "failed") return { group: "error", text: T("engine failed") };
  const disk = diskText(n.disk_short);
  if (disk && !n.disk_short.over_link) return { group: "error", text: disk };
  if (c) {
    if (n.engine === "downloading") return { group: "standby", text: downloadText(n.download) };
    if (n.engine === "starting") return { group: "standby", text: T("starting engine") };
    if (n.engine === "stopped") return { group: "unavailable", text: T("engine stopped") };
    if (c.state === "serving") return { group: "active", text: T("serving") };
    return { group: "standby", text: T("loading") };
  }
  if (n.paused) return { group: "unavailable", text: PAUSE_TEXT[n.paused] ? T(PAUSE_TEXT[n.paused]) : T("paused") };
  // The hub says why a machine sits outside every copy (`why`); older hubs
  // do not, and the old labels stand.
  if (n.lending) return { group: "standby", text: n.why || T("standby"), short: WHY_SHORT(n.why) || T("standby") };
  return { group: "unavailable", text: n.why || T("not lending"), short: n.why ? T("collaboration off") : T("not lending") };
}

/** "downloading model 36% (30.0 of 83.6 GB)", or without numbers when the
 *  hub does not send them (before the progress field). */
function downloadText(d) {
  if (!d || !(d.total_bytes > 0)) return T("downloading model");
  const pct = Math.min(100, Math.floor((100 * d.done_bytes) / d.total_bytes));
  const gb = (b) => (b / 1e9).toFixed(1);
  return T("downloading model") + " " + T("{pct}% ({done} of {total} GB)", { pct, done: gb(d.done_bytes), total: gb(d.total_bytes) });
}

/** The table's short form of a hub reason; the full one is the tooltip. */
function WHY_SHORT(why) {
  if (!why) return null;
  if (why.startsWith("reserve")) return T("reserve");
  if (why.startsWith("left out")) return why.replace(/^left out after breaking copies; /, () => T("left out, "));
  if (why.startsWith("waiting for more")) return T("waiting for machines");
  if (why.startsWith("waiting for a place")) return T("waiting for a place");
  if (why.startsWith("needs free disk")) return T("needs disk");
  return why;
}

const PAUSE_TEXT = { on_battery: "paused: on battery", low_power: "paused: low power", memory_pressure: "paused: memory" };
const STATUS_ORDER = { active: 0, standby: 1, error: 2, unavailable: 3 };

/** Memory a node lends: accelerator plus system RAM. */
function sharedBytes(n) {
  return (n.budget_bytes || 0) + (n.ram_budget_bytes || 0);
}

/** Sort key of a node for a table column. */
function nodeKey(n, key, clusters) {
  switch (key) {
    case "id": return publicAlias(n.id);
    case "hw": return String(n.accelerator || "");
    case "os": return String(n.os || "");
    case "ram": return n.ram_bytes || 0;
    case "shared": return n.lending ? sharedBytes(n) : 0;
    case "alloc": return n.share_bytes || 0;
    case "cluster": return n.cluster || 0;
    case "role": return n.role === "head" ? 0 : n.role === "worker" ? 1 : 2;
    case "link": return n.link ? n.link.ms_per_wait || 0 : -1;
    case "version": return (versionParts(n.version) || [0, 0, 0]).reduce((a, x) => a * 1000 + x, 0);
    case "online": return n.online_secs || 0;
    case "status": return STATUS_ORDER[nodeStatus(n, clusters).group];
    case "contrib": return contribution(n);
    case "mem": return n.lending ? sharedBytes(n) : 0;
    case "uptime": return n.online_secs || 0;
    default: return 0;
  }
}

/** The nodes sorted by `key` (`dir` 1 or -1), stable. */
function sortNodes(nodes, key, dir, clusters) {
  if (!key) return nodes.slice();
  return nodes
    .map((n, i) => [n, i])
    .sort((a, b) => {
      const x = nodeKey(a[0], key, clusters), y = nodeKey(b[0], key, clusters);
      const c = typeof x === "string" ? x.localeCompare(y) : x - y;
      return c * dir || a[1] - b[1];
    })
    .map(([n]) => n);
}

/** Nodes that match a filter text (any visible field) and a status group. */
function filterNodes(nodes, text, group, clusters) {
  const q = String(text || "").trim().toLowerCase();
  return nodes.filter((n) => {
    const st = nodeStatus(n, clusters);
    if (group && st.group !== group) return false;
    if (!q) return true;
    const hay = [publicAlias(n.id), n.id, HW_TEXT[n.accelerator] ? T(HW_TEXT[n.accelerator]) : n.accelerator, OS_TEXT[n.os] || n.os, clusterLabel(n.cluster), n.role || "", shortVersion(n.version), st.text]
      .join(" ")
      .toLowerCase();
    return hay.includes(q);
  });
}

const HW_TEXT = { apple: "Apple silicon", cuda: "NVIDIA GPU", cpu: "CPU" };
const OS_TEXT = { macos: "macOS", windows: "Windows", linux: "Linux" };

/** The history windows to offer: what the hub says it holds, or, from an
 *  older hub without that list, the three windows it always answered. */
function availableWindows(view) {
  if (view && Array.isArray(view.available)) return view.available.length ? view.available : ["1h", "6h"];
  return ["6h", "24h", "7d"];
}

/** A round axis maximum at or above `v` that splits into four round
 *  steps: 1, 2, 4, 5 or 8 times a power of ten. */
function niceMax(v) {
  if (!(v > 0)) return 1;
  const p = Math.pow(10, Math.floor(Math.log10(v)));
  for (const m of [1, 2, 4, 5, 8, 10]) if (m * p >= v - 1e-9) return m * p;
  return 10 * p;
}

/** SVG path of `{t, v}` points on a time axis from `t0` to `t1`; a gap
 *  longer than `maxGap` seconds between samples breaks the line. */
function timePath(points, t0, t1, w, h, max, maxGap) {
  const span = Math.max(1, t1 - t0);
  const top = max > 0 ? max : 1;
  const parts = [];
  let prev = null;
  for (const p of points) {
    if (!Number.isFinite(p.v) || p.t < t0 - maxGap) {
      prev = null;
      continue;
    }
    const x = (Math.max(t0, p.t) - t0) / span * w;
    const y = h - (Math.min(Math.max(0, p.v), top) / top) * h;
    parts.push(`${prev === null || p.t - prev > maxGap ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`);
    prev = p.t;
  }
  return parts.join(" ");
}

/** What a machine contributed, by the hub's ledger: credits it earned
 *  serving (1 credit = 1 token, weighted by its share of the model). */
function contribution(n) {
  return (n && n.credits && n.credits.earned) || 0;
}

/** One line on what a quantization means, for people. */
const QUANT_NOTES = [
  [/^Q8/i, "8-bit weights: practically the original model."],
  [/^Q6/i, "6-bit weights: very close to the original, a third of its size."],
  [/^Q5/i, "5-bit weights: close to the original."],
  [/^Q4/i, "4-bit weights: the usual balance of size and quality."],
  [/^I?Q3/i, "3-bit weights: the smallest that holds up, with some quality loss."],
  [/^I?Q2/i, "2-bit weights: fits where nothing else would; noticeable quality loss."],
  [/^(F16|BF16)/i, "16-bit weights: the original model, uncompressed."],
];
function quantNote(q) {
  const hit = QUANT_NOTES.find(([re]) => re.test(String(q || "")));
  return hit ? T(hit[1]) : "";
}

/** Published quality checks, by catalog id prefix. Source: the benchmark
 *  on meshkore.com/llm (30 real posts, compared with a hosted reasoning
 *  model). A model without one says so. */
const QUALITY = [
  { prefix: "qwen3.6-35b-a3b", matched: 24, of: 30, what: "decisions matched a large hosted reference model", source: "https://meshkore.com/llm" },
];
function qualityFor(modelId) {
  return QUALITY.find((q) => String(modelId || "").startsWith(q.prefix)) || null;
}

/** The hero sentence as parts; `kw` parts are the key words (the model and
 *  the speed), drawn in the landing's gradient. */
function heroParts(s) {
  const clusters = (s && s.clusters) || [];
  const serving = clusters.filter((c) => c.state === "serving");
  const t = (s && s.traffic) || {};
  const nodes = (s && (s.nodes_total || s.nodes_online)) || 0;
  const machines = (n) => (n === 1 ? T("1 machine") : T("{n} machines", { n }));
  const P = (text, kw) => ({ text, kw: !!kw });
  if (serving.length) {
    const members = serving.reduce((a, c) => a + (c.machines || 0), 0);
    const models = [...new Set(serving.map((c) => splitModel(c.model_name || c.model_id).name))];
    const speeds = serving.map((c) => c.single_stream_tps || 0).filter((v) => v > 0);
    const speed = speeds.length ? Math.max(...speeds) : t.single_stream_tps || 0;
    const what = models.length === 1 ? models[0] : T("{n} models", { n: models.length });
    const copies = serving.length > 1 ? T(" in {n} clusters", { n: serving.length }) : "";
    const upTo = new Set(speeds.map((v) => fmtRate(v))).size > 1 ? T("up to ") : "";
    const parts = [P(T("The clusters currently run ")), P(what, true), P(T(" · {machines} hold it between them{copies}", { machines: machines(members), copies }))];
    if (speed) parts.push(P(T(", answering at ") + upTo), P(`${fmtRate(speed)} tok/s`, true), P(T(" per request.")));
    else parts.push(P("."));
    return parts;
  }
  if (clusters.length) {
    const c = clusters[0];
    return [P(T("{machines} loading ", { machines: machines(clusters.reduce((a, x) => a + (x.machines || 0), 0)) })), P(splitModel(c.model_name || c.model_id).name, true), P(T(". Answers start when it is in memory."))];
  }
  if (s && s.waiting) {
    const w = s.waiting;
    const have = w.nodes_lending ? T("{machines} lending {gib} GiB. ", { machines: machines(w.nodes_lending), gib: fmtGib(w.lent_bytes) }) : T("No machine is lending yet. ");
    return [P(have), P(splitModel(w.model_name).name, true), P(T(" needs {gib} GiB on at least {n} machines.", { gib: fmtGib(w.footprint_bytes), n: w.min_members }))];
  }
  return [P(nodes ? T("{machines} connected. No model is loaded yet.", { machines: machines(nodes) }) : T("No machine is connected yet."))];
}

/** The hero sentence as plain text. */
function heroSentence(s) {
  return heroParts(s).map((p) => p.text).join("");
}

/** Change of a series over the window: last value minus first. */
function windowDelta(values) {
  const v = (values || []).filter(Number.isFinite);
  return v.length > 1 ? v[v.length - 1] - v[0] : 0;
}

const WINDOW_TEXT = { "1h": "last hour", "6h": "last 6 h", "24h": "last 24 h", "7d": "last 7 days", "30d": "last 30 days", all: "all time" };

// --- page --------------------------------------------------------------------

const GIB = 1024 ** 3;
function fmtNum(n, digits = 0) {
  return Number(n || 0).toLocaleString(typeof MK_LANG !== "undefined" && MK_LANG === "es" ? "es-ES" : "en-US", { maximumFractionDigits: digits, minimumFractionDigits: digits });
}
function fmtRate(n) {
  n = Number(n || 0);
  return fmtNum(n, n > 0 && n < 10 ? 1 : 0);
}
function fmtGib(bytes) {
  const g = (bytes || 0) / GIB;
  return fmtNum(g, g >= 100 ? 0 : 1);
}
const fmt = {
  num: fmtNum,
  rate: fmtRate,
  gib: fmtGib,
  bytes(b) {
    b = Number(b || 0);
    if (b >= GIB) return `${fmtNum(b / GIB, 1)} GiB`;
    if (b >= 1024 ** 2) return `${fmtNum(b / 1024 ** 2, 1)} MiB`;
    return `${fmtNum(b / 1024, 0)} KiB`;
  },
  compact(n) {
    n = Number(n || 0);
    if (n >= 1e12) return fmtNum(n / 1e12, 2) + "T";
    if (n >= 1e9) return fmtNum(n / 1e9, 2) + "B";
    if (n >= 1e6) return fmtNum(n / 1e6, 2) + "M";
    if (n >= 1e4) return fmtNum(n / 1e3, 1) + "k";
    return fmtNum(n);
  },
  duration(secs) {
    secs = Math.max(0, Math.floor(secs || 0));
    const d = Math.floor(secs / 86400), h = Math.floor((secs % 86400) / 3600), m = Math.floor((secs % 3600) / 60);
    if (d) return `${d}d ${h}h`;
    if (h) return `${h}h ${m}m`;
    if (m) return `${m}m`;
    return `${secs}s`;
  },
  clock(unix) {
    return new Date(unix * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  },
  day(unix) {
    return new Date(unix * 1000).toLocaleDateString([], { month: "short", day: "numeric" });
  },
  dayTime(unix) {
    return `${fmt.day(unix)} ${fmt.clock(unix)}`;
  },
  signed(n, f) {
    if (!n) return "±0";
    return (n > 0 ? "+" : "−") + f(Math.abs(n));
  },
};

const STATE_TEXT = { serving: "serving", forming: "loading", draining: "draining", idle: "idle" };
const FEED_TEXT = { live: "", polling: "Live updates paused; refreshing every 5 s.", stale: "The connection went quiet; reconnecting.", reconnecting: "Reconnecting.", offline: "The hub is unreachable. Showing the last data." };
const AGENT_PROMPT =
  "Read https://llm.meshkore.com/llms.txt and follow it. It explains how to join the MeshKore LLM network from this machine " +
  "with one signed installer (https://llm.meshkore.com/join) and how to call the shared model. Set up the node, confirm it shows " +
  "in https://llm.meshkore.com/pool/v1/stats, then use the OpenAI-compatible endpoint it opens at http://127.0.0.1:17080/v1.";
const SVG_NS = "http://www.w3.org/2000/svg";
const LIVE_SECS = 600;


/** Which of the three page states the Now view shows: `serving` (a copy
 *  answers), `loading` (a copy is forming: download and start-up), or
 *  `idle` (no copy: waiting for machines, or nothing to run). */
function pageState(s) {
  const clusters = (s && s.clusters) || [];
  if (clusters.some((c) => c.state === "serving")) return "serving";
  if (clusters.length) return "loading";
  return "idle";
}

/** Download progress of the forming copies, from what each member
 *  reports. Bytes add up only over the members still downloading: a member
 *  that has the model reports no bytes, and the file a member downloads is
 *  not its share of the split, so the two never mix. `total` is null when
 *  nothing reports byte counts. `ready` counts members that have the model. */
function loadProgress(s) {
  const forming = new Set(((s && s.clusters) || []).filter((c) => c.state !== "serving").map((c) => c.generation));
  const rows = [];
  let done = 0, total = 0, ready = 0;
  for (const n of (s && s.nodes) || []) {
    if (!forming.has(n.cluster)) continue;
    const d = n.download;
    const base = { id: n.id, role: n.role, accelerator: n.accelerator, done: 0, total: 0 };
    let row;
    if (d && d.total_bytes > 0) {
      row = { ...base, phase: "downloading", done: Math.min(d.done_bytes, d.total_bytes), total: d.total_bytes };
      done += row.done;
      total += row.total;
    } else if (n.engine === "ready" || n.engine === "starting") {
      row = { ...base, phase: n.engine === "ready" ? "ready" : "starting" };
      ready += 1;
    } else {
      row = { ...base, phase: n.engine || "waiting" };
    }
    rows.push(row);
  }
  return { rows, done, total: total > 0 ? total : null, ready };
}

/** Front-door failures over buckets, with "no cluster serving" while the
 *  network had no copy serving kept apart: that is expected while a model
 *  loads, not a failure. */
function errorSplit(points) {
  const out = { failed: 0, expected: 0, rejected: 0, server: 0, queue: 0, notServing: 0 };
  for (const b of points || []) {
    const quiet = !(b.clusters > 0) || (b.observed_secs > 0 && b.serving_secs < b.observed_secs);
    for (const plan of Object.values(b.requests || {})) {
      out.server += plan["5xx"] || 0;
      out.queue += plan.queue_full || 0;
      out.rejected += plan["4xx"] || 0;
      const ns = plan.not_serving || 0;
      if (quiet) out.expected += ns;
      else out.notServing += ns;
    }
  }
  out.failed = out.server + out.queue + out.notServing;
  return out;
}

/** Why machines' sessions with the hub ended, from /stats (hub 0.86+).
 *  Counted since the hub last started, so it begins empty after a restart;
 *  null when the hub does not publish it. A node closing its own session is
 *  a normal leave; the other causes are drops. */
const SESSION_END_TEXT = {
  silent: "went silent",
  "socket closed": "connection lost",
  "read error": "read error",
  "send failed": "send failed",
  "closed by node": "left normally",
};
function sessionEnds(s) {
  const m = s && s.session_ends;
  if (!m || typeof m !== "object") return null;
  const rows = Object.entries(m)
    .filter(([, n]) => Number.isFinite(n) && n > 0)
    .map(([cause, n]) => ({ cause, n, label: SESSION_END_TEXT[cause] ? T(SESSION_END_TEXT[cause]) : cause, drop: cause !== "closed by node" }))
    .sort((a, b) => b.drop - a.drop || b.n - a.n);
  const drops = rows.filter((r) => r.drop).reduce((a, r) => a + r.n, 0);
  return { rows, drops, total: rows.reduce((a, r) => a + r.n, 0) };
}

/** A machine's hardware in words: the reported chip or GPU model when the
 *  node sends it (0.1.29+), else the kind of accelerator. */
function hardwareText(n) {
  const caps = n && n.caps;
  if (caps && caps.gpu) return caps.gpu;
  return (HW_TEXT[n && n.accelerator] && T(HW_TEXT[n.accelerator])) || (n && n.accelerator) || "–";
}

/** Its system in words: the reported OS version, else the OS family. */
function systemText(n) {
  const caps = n && n.caps;
  if (caps && caps.os_version) return caps.os_version;
  return OS_TEXT[n && n.os] || (n && n.os) || "–";
}

function boot() {
  const $ = (id) => document.getElementById(id);
  const reduce = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const setText = (id, text) => {
    const e = typeof id === "string" ? $(id) : id;
    if (e && e.textContent !== text) e.textContent = text;
  };
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  };
  const svgEl = (tag, attrs) => {
    const e = document.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
    return e;
  };
  const show = (id, on) => $(id).classList.toggle("hidden", !on);
  // The page's own tooltips live in data-tip; translated here, once.
  for (const e of document.querySelectorAll("[data-tip]")) e.dataset.tip = T(e.dataset.tip);

  // Numbers tween to their new value (~400 ms, ease-out) instead of jumping.
  const tweens = new Map();
  function tween(id, value, format) {
    const e = $(id);
    if (!e) return;
    if (!Number.isFinite(value)) {
      tweens.delete(id);
      setText(e, "–");
      return;
    }
    const prev = tweens.get(id);
    const from = prev ? prev.current : value;
    if (reduce || !prev || from === value) {
      tweens.set(id, { current: value });
      setText(e, format(value));
      return;
    }
    const start = performance.now();
    const state = { current: from };
    tweens.set(id, state);
    const step = (now) => {
      if (tweens.get(id) !== state) return;
      const k = Math.min(1, (now - start) / 400);
      state.current = from + (value - from) * (1 - Math.pow(1 - k, 3));
      setText(e, format(state.current));
      if (k < 1) requestAnimationFrame(step);
      else state.current = value;
    };
    requestAnimationFrame(step);
  }

  /** A radial gauge: `frac` of the ring, in the class's colour. */
  function gauge(id, frac, cls) {
    const svg = $(id);
    const r = 50, c = 2 * Math.PI * r;
    const f = Number.isFinite(frac) ? Math.max(0, Math.min(1, frac)) : 0;
    if (!svg.firstChild) {
      svg.append(svgEl("circle", { cx: 60, cy: 60, r, class: "track" }), svgEl("circle", { cx: 60, cy: 60, r, class: `val ${cls}` }));
    }
    svg.lastChild.setAttribute("stroke-dasharray", `${(f * c).toFixed(1)} ${c.toFixed(1)}`);
    svg.lastChild.setAttribute("visibility", f > 0 ? "visible" : "hidden");
  }

  let view = null;
  let hist = null;
  let feedStatus = "connecting";
  let lastReqs = null;
  const opened = new Set();

  // --- header -------------------------------------------------------------------------
  for (const b of document.querySelectorAll("[data-copy]")) {
    b.addEventListener("click", async () => {
      const text = b.dataset.copy === "url" ? $("agent-url").textContent : T(AGENT_PROMPT);
      const was = b.textContent;
      try {
        await navigator.clipboard.writeText(text);
        b.textContent = T("Copied");
      } catch {
        b.textContent = T("Copy failed");
      }
      setTimeout(() => (b.textContent = was), 1500);
    });
  }
  document.addEventListener("click", (e) => {
    const m = $("docs-menu");
    if (m && m.open && !m.contains(e.target)) m.open = false;
  });

  // --- status and KPIs ----------------------------------------------------------------------
  function status(s) {
    if (feedStatus === "offline") return { cls: "bad", text: T("Hub unreachable") };
    const clusters = s.clusters || [];
    const serving = clusters.filter((c) => c.state === "serving").length;
    if (serving && serving === clusters.length) return { cls: "ok", text: T("Operational") };
    if (serving) return { cls: "ok", text: T("{n} of {total} clusters serving", { n: serving, total: clusters.length }) };
    if (clusters.length) return { cls: "warn", text: T("Loading a model") };
    if (s.waiting) return { cls: "warn", text: T("Waiting for machines") };
    return { cls: "", text: T("Idle") };
  }

  function render(s) {
    const t = s.traffic || {};
    const clusters = s.clusters || [];
    const st = status(s);
    const state = pageState(s);
    const box = $("status");
    box.className = `status ${st.cls}`;
    setText("status-text", st.text);
    const reqs = (t.requests_total || 0) + (t.requests_active || 0) * 1e-3;
    if (lastReqs !== null && reqs > lastReqs && st.cls === "ok" && !reduce) {
      box.classList.remove("pulse");
      void box.offsetWidth;
      box.classList.add("pulse");
    }
    lastReqs = reqs;
    const sentence = $("sentence");
    const text = heroSentence(s);
    if (sentence.dataset.text !== text) {
      sentence.dataset.text = text;
      sentence.replaceChildren(...heroParts(s).map((p) => (p.kw ? el("span", "kw", p.text) : document.createTextNode(p.text))));
    }
    setText("note", [s._note ? T(s._note) : "", FEED_TEXT[feedStatus] ? T(FEED_TEXT[feedStatus]) : ""].filter(Boolean).join(" "));

    // KPI 1: speed per request, or the download while a model loads.
    const speeds = clusters.filter((c) => c.state === "serving" && c.single_stream_tps > 0).map((c) => c.single_stream_tps);
    if (state === "loading") {
      const p = loadProgress(s);
      tween("k-speed", p.total ? (100 * p.done) / p.total : NaN, (v) => fmt.num(v, 0));
      setText("k-speed-u", p.total ? T("% downloaded") : "");
      setText("k-speed-s", T("{n} of {total} machines have the model", { n: p.ready, total: p.rows.length }));
    } else {
      tween("k-speed", speeds.length ? Math.max(...speeds) : NaN, fmt.rate);
      setText("k-speed-u", speeds.length ? "tok/s" : "");
      setText("k-speed-s", speeds.length ? (speeds.length > 1 ? T("fastest copy") : T("one answer, token by token")) : state === "serving" ? T("shows after the first answer") : T("no copy serving"));
    }
    setText("k-speed-k", state === "loading" ? T("Model download") : T("Speed per request"));
    // A figure that does not exist yet is said in grey, never drawn as a value.
    $("k-speed").parentElement.classList.toggle("na", !(state === "loading" ? loadProgress(s).total : speeds.length));
    // KPI 2, the peak output rate: from the history, see renderTotals().
    // KPI 3: memory the network can use, and what holds models now.
    const used = clusters.reduce((a, c) => a + (c.footprint_bytes || 0), 0);
    tween("k-mem", (s.lent_bytes || 0) / GIB, (v) => fmt.num(v, v >= 100 ? 0 : 1));
    setText("k-mem-u", "GiB");
    setText("k-mem-s", s.lent_bytes ? T("{gib} GiB holding models ({pct}%)", { gib: fmt.gib(used), pct: fmt.num((100 * used) / s.lent_bytes, 0) }) : T("no memory lent"));
    // KPI 4: machines.
    tween("k-nodes", s.nodes_total || s.nodes_online || 0, (v) => fmt.num(v));
    setText("k-nodes-s", T("{lending} lending · {members} in clusters", { lending: fmt.num(s.nodes_lending), members: fmt.num(s.members) }));
    // KPI 5: tokens served.
    renderTotals();

    // Cards by state: a loading network shows its download, not zeros.
    show("card-now", state === "serving");
    show("card-model", state !== "loading");
    show("card-load", state === "loading");
    if (state === "serving") {
      renderLive(s);
      renderSide(s, clusters);
    }
    if (state === "loading") renderLoading(s);
    else renderModels(clusters, s.nodes || [], s);
    renderNodes();
    renderSessionEnds(s);
    if (s.hub) setText("hub", T("hub {version} · protocol {protocol} · up {up}", { version: s.hub.version, protocol: s.hub.protocol, up: fmt.duration(s.hub.uptime_secs) }));
  }

  /** The all-time figures, kept across hub restarts: tokens served and the
   *  peak output rate. The hub's own counters until the history loads. */
  let allTotals = null;
  function renderTotals() {
    const a = allTotals || (hist && hist.totals_all);
    if (a && a.tps_max > 0) {
      tween("k-peak", a.tps_max, fmt.rate);
      setText("k-peak-s", T("on {day} · {rate} tok/s average while serving", { day: fmt.day(a.tps_max_at), rate: fmt.rate(a.avg_tps) }));
      $("k-peak").parentElement.classList.remove("na");
    } else {
      tween("k-peak", NaN, fmt.rate);
      setText("k-peak-s", a && a.since ? T("recorded from now on") : "");
      $("k-peak").parentElement.classList.add("na");
    }
    renderServed(a);
  }

  function renderServed(a) {
    if (a && a.since) {
      tween("k-tok", (a.tokens_in || 0) + (a.tokens_out || 0), fmt.compact);
      setText("k-tok-s", T("{in} in · {out} out · since {day}", { in: fmt.compact(a.tokens_in), out: fmt.compact(a.tokens_out), day: fmt.day(a.since) }));
    } else if (view) {
      const t = view.traffic || {};
      tween("k-tok", (t.tokens_total || 0) + (t.prompt_tokens_total || 0), fmt.compact);
      setText("k-tok-s", T("{in} in · {out} out · since the hub started", { in: fmt.compact(t.prompt_tokens_total), out: fmt.compact(t.tokens_total) }));
    }
  }

  // --- right now ---------------------------------------------------------------------------
  function areaTo(line, y) {
    if (!line) return "";
    return line
      .split(/(?=M)/)
      .map((run) => {
        const pts = run.match(/[ML]([\d.]+),/g) || [];
        if (pts.length < 2) return "";
        const x0 = pts[0].slice(1, -1), x1 = pts[pts.length - 1].slice(1, -1);
        return `${run.trim()} L${x1},${y} L${x0},${y} Z`;
      })
      .join(" ");
  }
  function lastPoint(line) {
    const m = (line || "").match(/([\d.]+),([\d.]+)\s*$/);
    return m ? [Number(m[1]), Number(m[2])] : null;
  }
  function refs(g, W, lines) {
    const kids = [];
    for (const r of lines) {
      kids.push(svgEl("line", { x1: 0, x2: W, y1: r.y + 0.5, y2: r.y + 0.5, class: "ref" }));
      const t = svgEl("text", { x: 0, y: r.y - 4, class: "ref-t" });
      t.textContent = r.label;
      kids.push(t);
    }
    g.replaceChildren(...kids);
  }

  function renderLive(s) {
    const t = s.traffic || {};
    const svg = $("live");
    const W = Math.max(200, svg.clientWidth || 600), H = Math.max(100, svg.clientHeight || 220), top = 16, bottom = H - 6, mid = Math.round(top + (bottom - top) * 0.6);
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const samples = (s.history || []).filter((h) => Number.isFinite(h.t));
    const end = samples.length ? Math.max(...samples.map((h) => h.t)) : Math.floor(Date.now() / 1000);
    const t0 = end - LIVE_SECS;
    const recent = samples.filter((h) => h.t >= t0);
    const out = recent.map((h) => ({ t: h.t, v: h.tokens_per_sec }));
    const hasIn = recent.some((h) => Number.isFinite(h.prompt_tokens_per_sec));
    const inp = hasIn ? recent.map((h) => ({ t: h.t, v: h.prompt_tokens_per_sec })) : [];
    const outMax = niceMax(Math.max(1, ...out.map((p) => p.v || 0)) * 1.05);
    const inMax = niceMax(Math.max(1, ...inp.map((p) => p.v || 0)) * 1.05);
    const plotW = W - 110;
    const upH = mid - top, downH = bottom - mid;
    const lo = timePath(out, t0, end, plotW, upH, outMax, 30).replace(/([ML])([\d.]+),([\d.]+)/g, (_, c, x, y) => `${c}${x},${(Number(y) + top).toFixed(1)}`);
    const li = hasIn ? timePath(inp, t0, end, plotW, downH, inMax, 30).replace(/([ML])([\d.]+),([\d.]+)/g, (_, c, x, y) => `${c}${x},${(mid + downH - Number(y)).toFixed(1)}`) : "";
    $("live-out").setAttribute("d", lo);
    $("live-out-a").setAttribute("d", areaTo(lo, mid));
    $("live-in").setAttribute("d", li);
    $("live-in-a").setAttribute("d", areaTo(li, mid));
    refs($("live-ref"), plotW, [
      { y: top, label: T("{n} tok/s out", { n: fmt.compact(outMax) }) },
      { y: top + upH / 2, label: fmt.compact(outMax / 2) },
      ...(hasIn ? [{ y: bottom, label: T("{n} tok/s in", { n: fmt.compact(inMax) }) }] : []),
    ]);
    const z = $("live-zero");
    z.setAttribute("x1", 0);
    z.setAttribute("x2", plotW);
    z.setAttribute("y1", mid + 0.5);
    z.setAttribute("y2", mid + 0.5);
    const po = lastPoint(lo) || [plotW, mid];
    const pi = lastPoint(li) || [plotW, mid];
    const lab = (id, y, text) => {
      const e = $(id);
      e.setAttribute("x", W);
      e.setAttribute("y", Math.max(12, Math.min(H - 2, y)));
      setText(e, text);
    };
    lab("live-out-t", Math.min(po[1], mid) - 6, T("{n} out", { n: fmt.rate(t.tokens_per_sec) }));
    lab("live-in-t", Math.max(pi[1], mid) + 16, hasIn ? T("{n} in", { n: fmt.rate(t.prompt_tokens_per_sec) }) : "");
    const gap = $("live-gap");
    const first = recent.length ? recent[0].t : null;
    const firstBusy = recent.find((h) => (h.tokens_per_sec || 0) > 0 || (h.prompt_tokens_per_sec || 0) > 0);
    let text = "";
    if (!recent.length) text = T("No measurements yet.");
    else if (first - t0 > 90) text = T("No data before {time}", { time: fmt.clock(first) });
    else if (!firstBusy) text = T("No traffic in the last 10 minutes");
    else if (firstBusy.t - t0 > 120) text = T("No traffic before {time}", { time: fmt.clock(firstBusy.t) });
    gap.setAttribute("x", 8);
    gap.setAttribute("y", mid - 10);
    setText(gap, text);
  }

  function renderSessionEnds(s) {
    const e = sessionEnds(s);
    $("session-ends").parentElement.classList.toggle("hidden", !e);
    if (!e) return;
    const up = s.hub && Number.isFinite(s.hub.uptime_secs) ? s.hub.uptime_secs : null;
    setText("sess-since", up === null ? T("since the hub started") : T("since the hub restarted {ago} ago · starts empty on each restart", { ago: fmt.duration(up) }));
    const kids = [el("span", `big ${e.drops ? "err" : ""}`, fmt.num(e.drops))];
    if (!e.total) kids.push(el("span", "none", T("No machine has dropped its connection.")));
    else {
      kids.push(el("span", "", e.drops === 1 ? T("drop") : T("drops")));
      for (const r of e.rows) {
        const sp = el("span", r.drop ? "err" : "exp");
        sp.append(el("b", "", fmt.num(r.n)), document.createTextNode(` ${r.label}`));
        kids.push(sp);
      }
    }
    $("session-ends").replaceChildren(...kids);
  }

  function renderSide(s, clusters) {
    const t = s.traffic || {};
    const slots = clusters.reduce((a, c) => a + (c.slots || 0), 0);
    const busy = clusters.reduce((a, c) => a + (c.requests_active || 0), 0);
    setText("n-slots", `${busy}/${slots}`);
    gauge("g-slots", slots ? busy / slots : 0, "out");
    tween("n-out", t.tokens_per_sec || 0, fmt.rate);
    tween("n-rpm", t.requests_per_min || 0, (v) => fmt.num(v, v && v < 10 ? 1 : 0));
    tween("n-in", Number.isFinite(t.prompt_tokens_per_sec) ? t.prompt_tokens_per_sec : NaN, fmt.rate);
  }

  // --- loading ----------------------------------------------------------------------------
  const PHASE_TEXT = { downloading: "downloading", ready: "has the model", starting: "loading into memory", waiting: "waiting", stopped: "stopped", failed: "failed" };
  function renderLoading(s) {
    const p = loadProgress(s);
    const c = (s.clusters || []).find((x) => x.state !== "serving");
    setText("load-window", c ? splitModel(c.model_name || c.model_id).name : T("now"));
    if (p.total) {
      setText("load-done", fmt.gib(p.done));
      setText("load-of", T("of {total} GiB downloaded by the machines still fetching · {pct}% · {n} of {count} have the model", { total: fmt.gib(p.total), pct: fmt.num((100 * p.done) / p.total, 0), n: p.ready, count: p.rows.length }));
      $("load-bar").style.width = `${Math.min(100, (100 * p.done) / p.total)}%`;
    } else {
      setText("load-done", "");
      setText("load-of", T("Download progress is not published by this hub yet."));
      $("load-bar").style.width = "0";
    }
    $("load-rows").replaceChildren(
      ...p.rows.map((r) => {
        const li = el("li", `load-row ${r.phase === "ready" ? "done" : ""}`);
        const who = el("span", "who", publicAlias(r.id));
        who.append(el("small", "", `${T(r.role || "member")} · ${HW_TEXT[r.accelerator] ? T(HW_TEXT[r.accelerator]) : r.accelerator || ""}`));
        const m = el("div", "meter");
        const i = el("i");
        i.style.width = r.total ? `${Math.min(100, (100 * r.done) / r.total)}%` : "0";
        m.append(i);
        li.append(who, m, el("span", "what", r.phase === "downloading" ? `${fmt.gib(r.done)} / ${fmt.gib(r.total)} GiB` : PHASE_TEXT[r.phase] ? T(PHASE_TEXT[r.phase]) : r.phase));
        return li;
      }),
    );
  }

  // --- the model -----------------------------------------------------------------------------
  function renderModels(clusters, nodes, s) {
    const body = $("model-body");
    if (!clusters.length) {
      const w = s.waiting;
      const d = el("div", "waiting-msg");
      if (w) {
        const missing = Math.max(0, (w.footprint_bytes || 0) - (w.lent_bytes || 0));
        d.append(
          el("h3", "", T("Next: {model}", { model: splitModel(w.model_name).name })),
          el("p", "", T("It needs {need} GiB on at least {min} machines; {n} lend {lent} GiB now.", { need: fmt.gib(w.footprint_bytes), min: w.min_members, n: w.nodes_lending, lent: fmt.gib(w.lent_bytes) }) + (missing ? " " + T("{gib} GiB more and the network forms it on its own.", { gib: fmt.gib(missing) }) : "")),
        );
      } else d.append(el("h3", "", T("No model is loaded")), el("p", "", T("The network loads one when enough machines lend memory for it.")));
      body.replaceChildren(d);
      return;
    }
    const byCluster = new Map();
    for (const n of nodes) {
      if (!n.cluster) continue;
      if (!byCluster.has(n.cluster)) byCluster.set(n.cluster, []);
      byCluster.get(n.cluster).push(n);
    }
    const primary = s.model || null;
    const mainId = (clusters.find((c) => c.state === "serving") || clusters[0]).model_id;
    const list = clusters.filter((c) => c.model_id === mainId);
    const m = splitModel(list[0].model_name || mainId);
    const kids = [el("h3", "model-name", m.name)];
    const q = el("p", "model-quant");
    if (m.quant) q.append(el("code", "", m.quant));
    q.append(document.createTextNode(quantNote(m.quant)));
    kids.push(q);
    const qual = qualityFor(mainId);
    if (qual) {
      const ql = el("div", "quality");
      ql.append(el("span", "qv", `${qual.matched}/${qual.of}`));
      const p = el("p", "", T("{what}, on real tasks. ", { what: T(qual.what) }));
      const a = el("a", "", T("How it was measured"));
      a.href = qual.source;
      p.append(a);
      ql.append(p);
      kids.push(ql);
    }
    const facts = el("dl", "model-facts");
    const fact = (k, v, unit, tip) => {
      const d = el("div");
      const dt = el("dt");
      const lab = el("span", "tip", k);
      lab.dataset.tip = tip;
      lab.tabIndex = 0;
      dt.append(lab);
      const dd = el("dd");
      dd.append(el("span", "num", v));
      if (unit) dd.append(el("span", "unit", unit));
      d.append(dt, dd);
      facts.append(d);
    };
    const info = primary && primary.id === mainId ? primary : null;
    // TODO(stats-api): context and parameters are published for the main model only.
    fact(T("Context"), info ? fmt.compact(info.context) : "–", info ? "tokens" : "", T("How much text the model can read at once, question and answer together."));
    fact(T("Parameters"), info ? fmt.num(info.params_total_b) : "–", info ? (info.params_active_b && info.params_active_b < info.params_total_b ? T("B · {n}B active", { n: fmt.num(info.params_active_b) }) : "B") : "", T("The model's size. Mixture-of-experts models use only part of it per token."));
    fact(T("Per copy"), fmt.gib(list[0].footprint_bytes), "GiB", T("Memory one complete copy of the model takes across its machines."));
    fact(T("Copies"), String(list.length), list.length === 1 ? T("cluster") : T("clusters"), T("Each copy is a cluster: the whole model split over several machines. More copies answer more requests at once."));
    fact(T("Slots"), String(list.reduce((a, c) => a + (c.slots || 0), 0)), "", T("Requests all copies can answer at the same time."));
    const others = clusters.filter((c) => c.model_id !== mainId).length;
    fact(T("Other copies"), String(others), others === 1 ? T("of another model") : T("of other models"), T("Clusters serving a different model."));
    kids.push(facts);
    const reps = el("div", `replicas ${list.length > 2 ? "many" : ""}`);
    for (const c of list) reps.append(replica(c, (byCluster.get(c.generation) || []).sort((a, b) => (a.role === "head" ? -1 : b.role === "head" ? 1 : (b.share_bytes || 0) - (a.share_bytes || 0)))));
    kids.push(reps);
    body.replaceChildren(...kids);
  }

  /** One copy: the landing's "split by layers across machines". */
  function replica(c, members) {
    const rep = el("div", "replica");
    const head = el("p", "replica-head");
    const left = el("span");
    left.append(el("span", "rid", clusterLabel(c.generation)), el("span", c.state === "serving" ? "ok" : "", `${c.state === "serving" ? "● " : "○ "}${STATE_TEXT[c.state] ? T(STATE_TEXT[c.state]) : c.state}`));
    const right = el("span");
    if (c.local_network) left.append(el("span", "lan", T("one local network")));
    right.append(el("b", "", `${c.requests_active || 0}/${c.slots || 0}`), document.createTextNode(T(" busy · ")), el("b", "t-out", c.single_stream_tps ? fmt.rate(c.single_stream_tps) : "–"), document.createTextNode(T(" tok/s per request")));
    head.append(left, right);
    const bar = el("div", "split-bar");
    bar.setAttribute("role", "img");
    bar.setAttribute("aria-label", T("The model's layers split over {n} machines", { n: c.machines }));
    const wires = el("div", "wires");
    wires.setAttribute("aria-hidden", "true");
    const row = el("div", "split-nodes");
    const colour = (x, i) => (x.role === "head" ? "var(--amber)" : i % 2 ? "var(--blue-2)" : "var(--blue)");
    const add = (flex, col, b, sub, title, cls) => {
      const seg = el("i");
      seg.style.flex = flex;
      seg.style.background = col;
      if (title) seg.title = title;
      bar.append(seg);
      const w = el("span");
      w.style.flex = flex;
      wires.append(w);
      const card = el("div", `split-node ${cls || ""}`);
      card.style.setProperty("--c", col);
      card.style.flex = flex;
      card.append(el("b", "", b), el("span", "", sub));
      if (title) card.title = title;
      row.append(card);
    };
    members.forEach((x, i) => {
      const lat = x.role === "head" ? T("engine") : x.link && x.link.ms_per_wait ? `${fmt.num(x.link.ms_per_wait, 0)} ms` : x.link ? x.link.path : "";
      add(`${Math.max(1, x.share_bytes || 1)} 1 0`, colour(x, i), `${fmt.gib(x.share_bytes)} GiB`, `${x.role === "head" ? T("head") : T("worker")} · ${lat}`, `${publicAlias(x.id)} · ${hardwareText(x)} · ${T("{gib} GiB of the model", { gib: fmt.gib(x.share_bytes) })}${x.link && x.link.ms_per_wait ? " · " + T("{ms} ms waited per round trip: network and its compute ({net})", { ms: fmt.num(x.link.ms_per_wait, 0), net: x.link.net || x.link.path }) : ""}`);
    });
    const missing = (c.machines || 0) - members.length;
    if (missing > 0) {
      const avg = members.length ? members.reduce((a, x) => a + (x.share_bytes || 0), 0) / members.length : 1;
      add(`${Math.max(1, avg * missing)} 1 0`, "var(--line-2)", `+${missing}`, T("beyond the public list"), "", "more");
    }
    rep.append(head, bar, wires, row);
    return rep;
  }

  // --- machines -----------------------------------------------------------------------------
  $("node-filter").addEventListener("input", () => renderNodes());

  function capsDetail(n) {
    const caps = n.caps || {};
    const items = [];
    const add = (k, v, cls) => items.push([k, v, cls]);
    const cores = (k) => T("{n} cores", { n: k });
    if (n.why) add(T("Why it waits"), n.why, "txt");
    add(T("Connected for"), fmt.duration(n.online_secs), "txt");
    add(T("Chip / GPU"), caps.gpu || hardwareText(n), "txt");
    add("CPU", caps.cpu ? `${caps.cpu}${caps.cpu_cores ? ` · ${cores(caps.cpu_cores)}` : ""}` : caps.cpu_cores ? cores(caps.cpu_cores) : T("not reported"), "txt");
    add(T("System"), systemText(n), "txt");
    add(T("Memory"), `${fmt.gib(n.ram_bytes)} GiB RAM${n.vram_bytes ? ` · ${fmt.gib(n.vram_bytes)} GiB VRAM` : n.accelerator === "apple" ? T(" (unified)") : ""}`);
    add(T("Lent"), n.lending ? `${fmt.gib(n.budget_bytes)} GiB ${n.accelerator === "apple" ? T("unified") : "GPU"}${n.ram_budget_bytes ? ` + ${fmt.gib(n.ram_budget_bytes)} GiB RAM` : ""}` : T("not lending"));
    add(T("In the copy"), n.share_bytes ? `${fmt.gib(n.share_bytes)} GiB${n.share_ram_bytes ? " " + T("({gib} in RAM)", { gib: fmt.gib(n.share_ram_bytes) }) : ""} ${T("as {role}", { role: T(String(n.role)) })}` : "–");
    // POOL78: machines behind one router talk over the LAN, not the internet.
    add(T("Local network"), n.network ? T("network {n}, with the other machines marked {n}", { n: n.network }) : T("no other machine on it"), "txt");
    add(T("Free disk when it joined"), Number.isFinite(caps.disk_free_bytes) ? `${fmt.gib(caps.disk_free_bytes)} GiB` : T("not reported"));
    add(T("Link"), n.link ? `${n.link.net || n.link.path}${n.link.rtt_ms ? ` · RTT ${n.link.rtt_ms} ms` : ""}${n.link.ms_per_wait ? " · " + T("{ms} ms waited per round trip (network and its compute)", { ms: fmt.num(n.link.ms_per_wait, 0) }) : ""}` : n.role === "head" ? T("runs the engine") : "–");
    add(T("Version"), shortVersion(n.version) || T("unknown"));
    // POOL15: copies form only among nodes on one engine build; older nodes do not report it and run b12606.
    add(T("Engine"), caps.engine_build ? `llama.cpp b${caps.engine_build}` : "llama.cpp b12606 " + T("(not reported)"), "txt");
    const upd = updateLine(n);
    if (upd) add(T("Updates"), upd, "txt");
    // Credits: the hub ledger's account of this machine's key (1 credit = 1 token).
    const cr = n.credits;
    add(T("Credits earned"), cr ? T("{earned} · its clusters generated {tokens} tokens", { earned: fmt.num(cr.earned), tokens: fmt.compact(cr.tokens_served) }) : T("none yet"), "txt");
    if (cr && Number.isFinite(cr.balance)) {
      add(T("Credits granted"), fmt.num(cr.granted || 0));
      add(T("Credits spent"), `${fmt.num(cr.spent || 0)}`);
      add(T("Balance"), T("{n} credits", { n: fmt.num(cr.balance) }));
    }
    const dl = el("dl", "caps");
    for (const [k, v, cls] of items) {
      const d = el("div");
      d.append(el("dt", "", k), el("dd", cls || "", v));
      dl.append(d);
    }
    return dl;
  }

  function renderNodes() {
    if (!view) return;
    const all = view.nodes || [];
    const clusters = view.clusters || [];
    const total = view.nodes_total || all.length;
    const newest = newestVersion(all);
    show("node-filter", all.length > 12);
    const filtered = all.length > 12 ? filterNodes(all, $("node-filter").value, "", clusters) : all;
    const shown = sortNodes(filtered, "contrib", -1, clusters);
    const maxShared = Math.max(1, ...all.map((n) => (n.lending ? sharedBytes(n) : 0)));
    const td = (cls, text) => el("td", cls, text);
    const rows = [];
    for (const n of shown) {
      const st = nodeStatus(n, clusters);
      const isOpen = opened.has(n.id);
      const tr = el("tr", `row s-${st.group} ${isOpen ? "open" : ""}`);
      tr.tabIndex = 0;
      tr.setAttribute("aria-expanded", String(isOpen));
      const toggle = () => {
        if (opened.has(n.id)) opened.delete(n.id);
        else opened.add(n.id);
        renderNodes();
      };
      tr.addEventListener("click", toggle);
      tr.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          toggle();
        }
      });
      const id = td("nid");
      id.append(el("span", "caret", isOpen ? "▾" : "▸"), document.createTextNode(publicAlias(n.id)));
      if (updatePending(n, newest)) {
        const chip = el("span", "upd", T("update"));
        chip.title = T("Runs {v}; the network runs {newest}", { v: shortVersion(n.version), newest: shortVersion(newest) });
        id.append(chip);
      }
      const hw = td("hw", hardwareText(n));
      const caps = n.caps || {};
      const hwSub = [n.vram_bytes ? `${fmt.gib(n.vram_bytes)} GiB VRAM` : `${fmt.gib(n.ram_bytes)} GiB ${n.accelerator === "apple" ? T("unified") : "RAM"}`, caps.cpu_cores ? T("{n} cores", { n: caps.cpu_cores }) : ""].filter(Boolean).join(" · ");
      hw.append(el("small", "", hwSub));
      const os = td("os", systemText(n));
      if (n.network) {
        const tag = el("small", "", T("local network {n}", { n: n.network }));
        tag.title = T("On local network {n} with other machines in the pool", { n: n.network });
        os.append(tag);
      }
      const shared = n.lending ? sharedBytes(n) : 0;
      const memc = td("memc");
      const mc = el("div", "memcell");
      const mv = el("span", "mv");
      mv.append(el("b", "", fmt.gib(n.share_bytes || 0)), document.createTextNode(` / ${fmt.gib(shared)} GiB`));
      const bar = el("span", "bar");
      const lent = el("i");
      lent.style.width = `${(100 * shared) / maxShared}%`;
      const alloc = el("i", "alloc");
      alloc.style.width = `${(100 * (n.share_bytes || 0)) / maxShared}%`;
      bar.append(lent, alloc);
      mc.append(mv, bar);
      memc.append(mc);
      const role = td("role");
      role.append(el("span", `chip-role ${n.role || "standby"}`, T(n.role || "standby")));
      const c = contribution(n);
      const state = td("st");
      const dl = T("downloading model");
      const short = st.short || (st.text.startsWith(dl + " ") ? st.text.replace(/^\S+(?: \S+)*? (\d+%).*$/, (_, pct) => T("downloading {pct}", { pct })) : st.text);
      const sp = el("span", `state ${st.group}`);
      sp.append(el("i"), document.createTextNode(short));
      if (short !== st.text) sp.title = st.text;
      state.append(sp);
      tr.append(
        id,
        hw,
        os,
        memc,
        role,
        td("clu", n.cluster ? clusterLabel(n.cluster) : "–"),
        td("r num", fmt.duration(n.online_secs)),
        td(`r num ${c ? "" : "dim"}`, c ? fmt.compact(c) : "–"),
        state,
      );
      rows.push(tr);
      if (isOpen) {
        const dtr = el("tr", "detail");
        const cell = el("td");
        cell.colSpan = 9;
        cell.append(capsDetail(n));
        dtr.append(cell);
        rows.push(dtr);
      }
    }
    $("node-rows").replaceChildren(...rows);
    $("node-scroll").classList.toggle("tall", shown.length > 14);
    setText("node-count", all.length < total ? T("{n} of {total}", { n: fmt.num(all.length), total: fmt.num(total) }) : fmt.num(total));
    show("empty", all.length === 0);
    show("node-scroll", all.length > 0);
  }

  // --- history ----------------------------------------------------------------------------
  let windowName = "6h";
  const whenOf = (t) => (windowName === "1h" || windowName === "6h" ? fmt.clock(t) : fmt.dayTime(t));
  const charts = {};
  {
    const f = $("card-avail");
    const box = f.querySelector(".plot-box");
    charts.day = { svg: $("day"), tip: f.querySelector(".ctip"), data: null };
    box.addEventListener("pointermove", (e) => hover("day", e));
    box.addEventListener("pointerleave", () => hover("day", null));
  }
  for (const f of document.querySelectorAll("[data-chart]")) {
    const box = f.querySelector(".plot-box");
    charts[f.dataset.chart] = { svg: f.querySelector("svg"), tip: f.querySelector(".ctip"), data: null };
    box.addEventListener("pointermove", (e) => hover(f.dataset.chart, e));
    box.addEventListener("pointerleave", () => hover(f.dataset.chart, null));
  }

  function moveSeg() {
    const on = document.querySelector('#seg [aria-pressed="true"]');
    const bg = $("seg-bg");
    if (!on) return;
    bg.style.width = `${on.offsetWidth}px`;
    bg.style.transform = `translateX(${on.offsetLeft - 3}px)`;
  }

  function drawTokens(ts, up, down) {
    const c = charts.tokens;
    const W = Math.max(200, c.svg.clientWidth || 600), H = 230, mid = 126, top = 18, bottom = H - 4;
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const upH = mid - top, downH = bottom - mid;
    const maxUp = niceMax(Math.max(1, ...up.filter(Number.isFinite)));
    const maxDown = niceMax(Math.max(1, ...down.filter(Number.isFinite)));
    const n = ts.length;
    const bw = n ? W / n : W;
    const kids = [];
    const anyTok = up.concat(down).some((v) => v > 0);
    if (anyTok) {
      for (const f of [1, 0.5]) {
        const y = mid - upH * f;
        kids.push(svgEl("line", { x1: 0, x2: W, y1: y + 0.5, y2: y + 0.5, class: "ref" }));
        const t = svgEl("text", { x: 0, y: y - 4, class: "ref-t" });
        t.textContent = fmt.compact(maxUp * f);
        kids.push(t);
      }
      const yd = mid + downH;
      kids.push(svgEl("line", { x1: 0, x2: W, y1: yd - 0.5, y2: yd - 0.5, class: "ref" }));
      const td = svgEl("text", { x: 0, y: yd - 6, class: "ref-t" });
      td.textContent = fmt.compact(maxDown);
      kids.push(td);
    }
    up.forEach((v, i) => {
      if (!(v > 0)) return;
      const h = (v / maxUp) * upH;
      if (h < 0.75) return;
      kids.push(svgEl("rect", { x: (i * bw + bw * 0.15).toFixed(1), width: Math.max(1, bw * 0.7).toFixed(1), y: (mid - h).toFixed(1), height: h.toFixed(1), class: "b-out" }));
    });
    down.forEach((v, i) => {
      if (!(v > 0)) return;
      const h = (v / maxDown) * downH;
      if (h < 0.75) return;
      kids.push(svgEl("rect", { x: (i * bw + bw * 0.15).toFixed(1), width: Math.max(1, bw * 0.7).toFixed(1), y: (mid + 1).toFixed(1), height: h.toFixed(1), class: "b-in" }));
    });
    kids.push(svgEl("line", { x1: 0, x2: W, y1: mid + 0.5, y2: mid + 0.5, class: "zero" }));
    const z = svgEl("text", { x: W, y: mid + 4, class: "ref-t", "text-anchor": "end", dy: "0.35em" });
    z.textContent = "0";
    const a1 = svgEl("text", { x: W, y: top - 4, class: "axis-out", "text-anchor": "end" });
    a1.textContent = T("OUTPUT ↑");
    const a2 = svgEl("text", { x: W, y: bottom - 6, class: "axis-in", "text-anchor": "end" });
    a2.textContent = T("INPUT ↓");
    kids.push(z, a1, a2);
    if (!anyTok) {
      const e = svgEl("text", { x: W / 2, y: mid - 24, class: "empty", "text-anchor": "middle" });
      e.textContent = T("No tokens in this window.");
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, bars: true, cursor, rows: (i) => [[T("{n} out", { n: Number.isFinite(up[i]) ? fmt.compact(up[i]) : "–" }), "t-out"], [T("{n} in", { n: Number.isFinite(down[i]) ? fmt.compact(down[i]) : "–" }), "t-in"], [T("tokens per minute"), ""]] };
  }

  function drawRate(ts, mean, median) {
    const c = charts.rate;
    const W = Math.max(200, c.svg.clientWidth || 400), H = 230, top = 18;
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const max = niceMax(Math.max(1, ...mean.filter(Number.isFinite), ...median.filter(Number.isFinite)) * 1.02);
    const shift = (d) => d.replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + top).toFixed(1)}`);
    const lm = shift(linePath(mean, W, H - top - 1, max));
    const lp = shift(linePath(median, W, H - top - 1, max));
    const kids = [];
    const any = mean.some((v) => v > 0);
    if (any) {
      for (const f of [1, 0.5]) {
        const y = top + (H - top - 1) * (1 - f);
        kids.push(svgEl("line", { x1: 0, x2: W, y1: y + 0.5, y2: y + 0.5, class: "ref" }));
        const t = svgEl("text", { x: 0, y: y - 4, class: "ref-t" });
        t.textContent = `${fmt.compact(max * f)}${f === 1 ? " tok/s" : ""}`;
        kids.push(t);
      }
    }
    kids.push(svgEl("line", { x1: 0, x2: W, y1: H - 0.5, y2: H - 0.5, class: "zero" }));
    kids.push(svgEl("path", { d: areaTo(lm, H), class: "a-out" }), svgEl("path", { d: lp, class: "l-out-dim" }), svgEl("path", { d: lm, class: "l-out" }));
    if (!any) {
      const e = svgEl("text", { x: W / 2, y: H / 2, class: "empty", "text-anchor": "middle" });
      e.textContent = T("Nothing served in this window.");
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, bars: false, cursor, rows: (i) => [[T("{n} mean", { n: Number.isFinite(mean[i]) ? fmt.rate(mean[i]) : "–" }), "t-out"], [T("{n} median", { n: Number.isFinite(median[i]) ? fmt.rate(median[i]) : "–" }), ""], [T("tok/s while serving"), ""]] };
  }

  function hover(name, e) {
    const c = charts[name];
    const d = c && c.data;
    if (!d || !d.ts.length || !e) {
      if (c) c.tip.classList.remove("on");
      if (d) d.cursor.setAttribute("visibility", "hidden");
      return;
    }
    const r = c.svg.getBoundingClientRect();
    const x = ((e.clientX - r.left) / r.width) * d.W;
    const n = d.ts.length;
    const i = d.bars ? Math.max(0, Math.min(n - 1, Math.floor(x / (d.W / n)))) : Math.max(0, Math.min(n - 1, Math.round(x / (n > 1 ? d.W / (n - 1) : d.W))));
    const cx = d.bars ? (i + 0.5) * (d.W / n) : i * (n > 1 ? d.W / (n - 1) : d.W);
    d.cursor.setAttribute("x1", cx);
    d.cursor.setAttribute("x2", cx);
    d.cursor.setAttribute("visibility", "visible");
    const kids = [el("span", "w", whenOf(d.ts[i]))];
    for (const [text, cls] of d.rows(i)) kids.push(el("span", cls, text), document.createTextNode(" "));
    c.tip.replaceChildren(...kids);
    c.tip.classList.add("on");
    const px = (cx / d.W) * r.width;
    const w = c.tip.offsetWidth;
    c.tip.style.transform = `translate(${Math.round(px + 14 + w > r.width ? px - w - 14 : px + 14)}px, 8px)`;
  }

  /** A series inside its card, from its first bucket to now, with an area
   *  that fades to transparent. Constant: a straight line. */
  function spark(key, pts, values, cls, t1) {
    const svg = document.querySelector(`.spark[data-key="${key}"] svg.sp`);
    const W = Math.max(100, svg.clientWidth || 200), H = 52;
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const series = pts.map((b, i) => ({ t: b.t, v: values[i] })).filter((p) => Number.isFinite(p.v));
    if (series.length < 2) {
      const t = svgEl("text", { x: 0, y: H / 2, class: "empty" });
      t.textContent = T("Not enough data yet.");
      svg.replaceChildren(t);
      return;
    }
    const t0 = series[0].t;
    const lo = Math.min(...series.map((p) => p.v)), hi = Math.max(...series.map((p) => p.v));
    const pad = 6;
    if (hi === lo) {
      // Constant: a straight line, no filled block under it.
      svg.replaceChildren(svgEl("path", { d: `M0,${H / 2} L${W},${H / 2}`, class: `s-${cls}` }));
      return;
    }
    const pathPts = series.concat([{ t: t1, v: series[series.length - 1].v }]).map((p) => ({ t: p.t, v: p.v - lo }));
    const d = timePath(pathPts, t0, t1, W - 2, H - 2 * pad, hi - lo, Infinity).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${(Number(x) + 1).toFixed(1)},${(Number(y) + pad).toFixed(1)}`);
    // Counts and percentages are steps: a line reads them; only memory gets an area.
    svg.replaceChildren(...(cls === "mem" ? [svgEl("path", { d: areaTo(d, H), class: `f-${cls}` })] : []), svgEl("path", { d, class: `s-${cls}` }));
  }

  function renderHistory(h) {
    hist = h;
    const pts = h.points || [];
    const ts = pts.map((b) => b.t);
    const done = (b) => b.t + b.secs <= h.now;
    const perMin = (b, v) => (done(b) ? (v || 0) / Math.max(1, (b.secs || 60) / 60) : null);
    const seen = (b, v) => (b.observed_secs > 0 ? v : null);
    for (const e of document.querySelectorAll("[data-wlabel]")) setText(e, WINDOW_TEXT[windowName] ? T(WINDOW_TEXT[windowName]) : windowName);
    drawTokens(ts, pts.map((b) => perMin(b, b.tokens_out)), pts.map((b) => perMin(b, b.tokens_in)));
    drawRate(ts, pts.map((b) => (b.tps_n ? b.tps_avg : null)), pts.map((b) => (b.tps_n ? b.tps_p50 : null)));
    const from = ts.length ? whenOf(ts[0]) : "";
    for (const e of document.querySelectorAll(".from")) e.textContent = from;
    const t = h.totals || sumPoints(pts);
    setText("h-out", fmt.compact(t.tokens_out));
    setText("h-in", fmt.compact(t.tokens_in));
    setText("h-req", fmt.compact(t.head_requests));
    setText("h-rate", t.tps_n || t.avg_tps ? fmt.rate(t.avg_tps) : "–");

    const online = pts.map((b) => (b.online > 0 ? seen(b, b.online) : null));
    const clustersV = pts.map((b) => seen(b, b.clusters));
    const memV = pts.map((b) => (b.lent_bytes > 0 ? seen(b, b.lent_bytes / GIB) : null));
    const lastOf = (v) => {
      const f = v.filter(Number.isFinite);
      return f.length ? f[f.length - 1] : NaN;
    };
    const since = ts.length ? " " + T("since {when}", { when: whenOf(ts[0]) }) : "";
    const signed = (v, f) => (Number.isFinite(lastOf(v)) ? (windowDelta(v) ? fmt.signed(windowDelta(v), f) + since : T("no change")) : "");
    tween("s-online", lastOf(online), (v) => fmt.num(v));
    setText("s-online-d", signed(online, (v) => fmt.num(v)));
    tween("s-clusters", lastOf(clustersV), (v) => fmt.num(v));
    setText("s-clusters-d", signed(clustersV, (v) => fmt.num(v)));
    tween("s-mem", lastOf(memV), (v) => fmt.num(v, v >= 100 ? 0 : 1));
    setText("s-mem-d", signed(memV, (v) => fmt.num(v, 1)));
    spark("online", pts, online, "grey", h.now);
    spark("clusters", pts, clustersV, "grey", h.now);
    spark("mem", pts, memV, "mem", h.now);

    const e = errorSplit(pts);
    const kids = [];
    const total = e.failed + e.rejected;
    const big = el("span", `big ${e.failed ? "err" : ""}`, fmt.num(total));
    kids.push(big);
    if (!total) kids.push(el("span", "none", T("No failed or rejected requests.")));
    else {
      const item = (n, label, isErr) => {
        const sp = el("span", isErr && n ? "err" : "");
        sp.append(el("b", "", fmt.num(n)), document.createTextNode(` ${label}`));
        return sp;
      };
      kids.push(item(e.server, T("server error"), true), item(e.notServing, T("no cluster serving"), true), item(e.queue, T("queue full"), true), item(e.rejected, T("rejected: bad request or key"), false));
    }
    if (e.expected) kids.push(el("span", "exp", T("{n} turned away while no copy was serving (expected while a model loads; not counted)", { n: fmt.num(e.expected) })));
    $("incidents").replaceChildren(...kids);

    const avail = availableWindows(h);
    for (const b of document.querySelectorAll("[data-window]")) {
      b.disabled = !avail.includes(b.dataset.window) && b.dataset.window !== windowName;
      b.title = b.disabled ? T("Not enough history yet") : "";
    }
    moveSeg();
    allTotals = h.totals_all || allTotals;
    renderTotals();
  }

  function sumPoints(pts) {
    const t = { head_requests: 0, tokens_in: 0, tokens_out: 0, observed_secs: 0, serving_secs: 0, tps_n: 0, avg_tps: 0, uptime_pct: 0 };
    let sum = 0;
    for (const b of pts) {
      t.head_requests += b.head_requests || 0;
      t.tokens_in += b.tokens_in || 0;
      t.tokens_out += b.tokens_out || 0;
      t.observed_secs += b.observed_secs || 0;
      t.serving_secs += b.serving_secs || 0;
      t.tps_n += b.tps_n || 0;
      sum += (b.tps_avg || 0) * (b.tps_n || 0);
    }
    t.avg_tps = t.tps_n ? sum / t.tps_n : 0;
    t.uptime_pct = t.observed_secs ? (100 * t.serving_secs) / t.observed_secs : 0;
    return t;
  }

  /** Availability over the last 24 h, by quarter hour, and the day's sums. */
  async function loadDay() {
    let h;
    try {
      const r = await fetch("/pool/v1/history?window=24h", { cache: "no-store" });
      if (!r.ok) throw new Error(String(r.status));
      h = await r.json();
    } catch {
      return;
    }
    allTotals = h.totals_all || allTotals;
    renderTotals();
    const pts = h.points || [];
    const t = h.totals || sumPoints(pts);
    tween("d-up", t.observed_secs ? t.uptime_pct : NaN, (v) => fmt.num(v, 1));
    gauge("g-day", t.observed_secs ? t.uptime_pct / 100 : 0, "ok");
    setText("d-req", fmt.compact(t.head_requests));
    setText("d-out", fmt.compact(t.tokens_out));
    setText("d-in", fmt.compact(t.tokens_in));
    setText("d-rate", t.tps_n || t.avg_tps ? fmt.rate(t.avg_tps) : "–");
    const lend = pts.map((b) => (b.observed_secs > 0 ? b.lending : null)).filter(Number.isFinite);
    const lo = Math.min(...lend), hi = Math.max(...lend);
    setText("d-lend", lend.length ? (lo === hi ? String(hi) : `${lo}–${hi}`) : "–");
    setText("d-lend-u", lend.length ? (lo === hi ? T("all day") : T("fewest–most")) : "");
    // The chart: share of each quarter hour with a copy serving.
    const svg = $("day");
    const W = Math.max(200, svg.clientWidth || 600), H = Math.max(100, svg.clientHeight || 150), top = 16;
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const up = pts.map((b) => (b.observed_secs > 0 ? (100 * b.serving_secs) / b.observed_secs : null));
    const kids = [];
    for (const f of [1, 0.5]) {
      const y = top + (H - top - 1) * (1 - f);
      kids.push(svgEl("line", { x1: 0, x2: W, y1: y + 0.5, y2: y + 0.5, class: "ref" }));
      const lab = svgEl("text", { x: 0, y: y - 4, class: "ref-t" });
      lab.textContent = `${100 * f}%`;
      kids.push(lab);
    }
    kids.push(svgEl("line", { x1: 0, x2: W, y1: H - 0.5, y2: H - 0.5, class: "zero" }));
    if (up.some(Number.isFinite)) {
      const d = linePath(up, W, H - top - 1, 100).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + top).toFixed(1)}`);
      kids.push(svgEl("path", { d: areaTo(d, H), class: "a-ok" }), svgEl("path", { d, class: "l-ok" }));
    } else {
      const e = svgEl("text", { x: W / 2, y: H / 2, class: "empty", "text-anchor": "middle" });
      e.textContent = T("No history yet.");
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    svg.replaceChildren(...kids);
    charts.day.data = { ts: pts.map((b) => b.t), W, bars: false, cursor, rows: (i) => [[Number.isFinite(up[i]) ? T("{pct}% serving", { pct: fmt.num(up[i], 1) }) : T("not observed"), "t-ok"]] };
    setText("day-from", pts.length ? fmt.dayTime(pts[0].t) : "");
  }

  async function loadHistory() {
    try {
      let r = await fetch(`/pool/v1/history?window=${windowName}`, { cache: "no-store" });
      if (r.status === 400 && windowName !== "6h") {
        windowName = "6h";
        press();
        r = await fetch(`/pool/v1/history?window=6h`, { cache: "no-store" });
      }
      if (!r.ok) throw new Error(String(r.status));
      renderHistory(await r.json());
      setText("history-note", "");
    } catch {
      setText("history-note", T("History unavailable. Showing the last loaded."));
    }
  }
  function press() {
    for (const o of document.querySelectorAll("[data-window]")) o.setAttribute("aria-pressed", String(o.dataset.window === windowName));
    moveSeg();
  }
  for (const b of document.querySelectorAll("[data-window]")) {
    b.addEventListener("click", () => {
      if (b.disabled) return;
      windowName = b.dataset.window;
      press();
      loadHistory();
    });
  }
  press();
  loadHistory();
  loadDay();
  setInterval(() => {
    loadHistory();
    loadDay();
  }, 60000);

  let resizeTimer = null;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (view) render(view);
      if (hist) renderHistory(hist);
    }, 150);
  });

  const feed = createFeed({
    url: "/pool/v1/events",
    pollUrl: "/pool/v1/stats",
    EventSource: window.EventSource,
    fetch: (u, i) => fetch(u, i),
    now: () => Date.now(),
    random: Math.random,
    setTimeout: (f, ms) => setTimeout(f, ms),
    setInterval: (f, ms) => setInterval(f, ms),
    clearInterval: (t) => clearInterval(t),
    onFrame(data) {
      const next = mergeFrame(view, data);
      if (!next) return;
      view = next;
      try {
        render(view);
      } catch (e) {
        console.warn("render failed", e);
      }
    },
    onStatus(s) {
      feedStatus = s;
      if (view) {
        try {
          render(view);
        } catch {
          /* keep the last drawing */
        }
      } else if (s === "offline") {
        $("status").className = "status bad";
        setText("status-text", T("Hub unreachable"));
        setText("sentence", T("The hub cannot be reached right now."));
      }
    },
  });
  feed.start();
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      feed.wake();
      loadHistory();
    }
  });
  window.addEventListener("online", () => feed.wake());
}

if (typeof module === "object" && module.exports) {
  module.exports = {
    mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending, updateLine, downloadText, diskText, SETTLE_SECS,
    publicAlias, clusterLabel, splitModel, nodeStatus, sortNodes, filterNodes, availableWindows, niceMax, timePath,
    heroSentence, heroParts, quantNote, qualityFor, contribution, windowDelta, pageState, loadProgress, errorSplit, sessionEnds, hardwareText, systemText,
  };
} else {
  boot();
}

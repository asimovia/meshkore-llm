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
  const how = { app: "self-updates (app)", headless: "self-updates (headless)", source: "source build, updated by hand" }[u.mode] || u.mode;
  const secs = Math.max(0, u.checked_secs_ago | 0);
  const ago = secs < 90 ? "just now" : secs < 5400 ? `${Math.round(secs / 60)} min ago` : `${Math.round(secs / 3600)} h ago`;
  const state = (u.state || "").replace(/_/g, " ");
  return `${how} · checked ${ago}${state ? " · " + state : ""}`;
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
function nodeStatus(n, clusters) {
  const c = n.cluster ? (clusters || []).find((x) => x.generation === n.cluster) : null;
  if (n.engine === "failed") return { group: "error", text: "engine failed" };
  if (c) {
    if (n.engine === "downloading") return { group: "standby", text: "downloading model" };
    if (n.engine === "starting") return { group: "standby", text: "starting engine" };
    if (n.engine === "stopped") return { group: "unavailable", text: "engine stopped" };
    if (c.state === "serving") return { group: "active", text: "serving" };
    return { group: "standby", text: "loading" };
  }
  if (n.paused) return { group: "unavailable", text: PAUSE_TEXT[n.paused] || "paused" };
  if (n.lending) return { group: "standby", text: "standby" };
  return { group: "unavailable", text: "not lending" };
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
    const hay = [publicAlias(n.id), n.id, HW_TEXT[n.accelerator] || n.accelerator, OS_TEXT[n.os] || n.os, clusterLabel(n.cluster), n.role || "", shortVersion(n.version), st.text]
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

/** GiB lent × hours connected in this session: what a machine has given
 *  the network so far, from data the feed carries. The hub keeps no
 *  per-node history, so it restarts with each session.
 *  TODO(stats-api): cumulative uptime and tokens served per node. */
function contribution(n) {
  if (!n || !n.lending) return 0;
  return (sharedBytes(n) / GIB) * ((n.online_secs || 0) / 3600);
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
  return hit ? hit[1] : "";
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

/** The hero sentence, from the data. */
function heroSentence(s) {
  const clusters = (s && s.clusters) || [];
  const serving = clusters.filter((c) => c.state === "serving");
  const t = (s && s.traffic) || {};
  const nodes = (s && (s.nodes_total || s.nodes_online)) || 0;
  const machines = (n) => `${n} machine${n === 1 ? "" : "s"}`;
  if (serving.length) {
    const members = serving.reduce((a, c) => a + (c.machines || 0), 0);
    const models = [...new Set(serving.map((c) => splitModel(c.model_name || c.model_id).name))];
    const speeds = serving.map((c) => c.single_stream_tps || 0).filter((v) => v > 0);
    const speed = speeds.length ? Math.max(...speeds) : t.single_stream_tps || 0;
    const what = models.length === 1 ? models[0] : `${models.length} models`;
    const copies = serving.length > 1 ? ` in ${serving.length} clusters` : "";
    const upTo = new Set(speeds.map((v) => fmtRate(v))).size > 1 ? "up to " : "";
    const tail = speed ? `, answering at ${upTo}${fmtRate(speed)} tok/s per request.` : ".";
    return `${machines(members)} holding ${what} between them${copies}${tail}`;
  }
  if (clusters.length) {
    const c = clusters[0];
    return `${machines(clusters.reduce((a, x) => a + (x.machines || 0), 0))} loading ${splitModel(c.model_name || c.model_id).name}. Answers start when it is in memory.`;
  }
  if (s && s.waiting) {
    const w = s.waiting;
    const have = w.nodes_lending ? `${machines(w.nodes_lending)} lending ${fmtGib(w.lent_bytes)} GiB.` : "No machine is lending yet.";
    return `${have} ${splitModel(w.model_name).name} needs ${fmtGib(w.footprint_bytes)} GiB on at least ${w.min_members}.`;
  }
  return nodes ? `${machines(nodes)} connected. No model is loaded yet.` : "No machine is connected yet.";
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
  return Number(n || 0).toLocaleString("en-US", { maximumFractionDigits: digits, minimumFractionDigits: digits });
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

// Small line icons: hardware and operating system, no brand marks.
const ICONS = {
  apple: '<path d="M7 3h10v18H7z"/><path d="M10 7h4M10 17h4"/>',
  cuda: '<rect x="3" y="7" width="18" height="10" rx="1"/><circle cx="9" cy="12" r="2.2"/><circle cx="15.5" cy="12" r="2.2"/><path d="M5 17v2M19 17v2"/>',
  cpu: '<rect x="6" y="6" width="12" height="12" rx="1"/><rect x="9.5" y="9.5" width="5" height="5"/><path d="M9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3"/>',
  macos: '<rect x="4" y="5" width="16" height="11" rx="1"/><path d="M2 19h20"/>',
  windows: '<rect x="4" y="4" width="7" height="7"/><rect x="13" y="4" width="7" height="7"/><rect x="4" y="13" width="7" height="7"/><rect x="13" y="13" width="7" height="7"/>',
  linux: '<path d="M4 6l5 5-5 5"/><path d="M12 18h8"/>',
};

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
  const icon = (key, label) => {
    const span = el("span", "ic");
    span.title = label;
    span.setAttribute("role", "img");
    span.setAttribute("aria-label", label);
    const svg = svgEl("svg", { viewBox: "0 0 24 24" });
    // Fixed markup from ICONS above, never from data.
    svg.innerHTML = ICONS[key] || ICONS.cpu;
    span.append(svg);
    return span;
  };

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

  let view = null;
  let hist = null;
  let feedStatus = "connecting";
  let lastReqs = null;

  // --- header ------------------------------------------------------------------
  for (const b of document.querySelectorAll("[data-copy]")) {
    b.addEventListener("click", async () => {
      const text = b.dataset.copy === "url" ? $("agent-url").textContent : AGENT_PROMPT;
      const was = b.textContent;
      try {
        await navigator.clipboard.writeText(text);
        b.textContent = "Copied";
      } catch {
        b.textContent = "Copy failed";
      }
      setTimeout(() => (b.textContent = was), 1500);
    });
  }
  document.addEventListener("click", (e) => {
    const m = $("docs-menu");
    if (m.open && !m.contains(e.target)) m.open = false;
  });

  // --- A. state -------------------------------------------------------------------
  function status(s) {
    if (feedStatus === "offline") return { cls: "bad", text: "Hub unreachable" };
    const clusters = s.clusters || [];
    const serving = clusters.filter((c) => c.state === "serving").length;
    if (serving && serving === clusters.length) return { cls: "ok", text: "Operational" };
    if (serving) return { cls: "ok", text: `${serving} of ${clusters.length} clusters serving` };
    if (clusters.length) return { cls: "warn", text: "Loading a model" };
    if (s.waiting) return { cls: "warn", text: "Forming" };
    return { cls: "", text: "Idle" };
  }

  function render(s) {
    const t = s.traffic || {};
    const clusters = s.clusters || [];
    const st = status(s);
    const box = $("status");
    box.className = `status ${st.cls}`;
    setText("status-text", st.text);
    // A request came in or finished: one soft pulse, from the data itself.
    const reqs = (t.requests_total || 0) + (t.requests_active || 0) * 1e-3;
    if (lastReqs !== null && reqs > lastReqs && st.cls === "ok" && !reduce) {
      box.classList.remove("pulse");
      void box.offsetWidth;
      box.classList.add("pulse");
    }
    lastReqs = reqs;
    setText("sentence", heroSentence(s));
    setText("note", [s._note, FEED_TEXT[feedStatus] || ""].filter(Boolean).join(" "));

    const speeds = clusters.filter((c) => c.single_stream_tps > 0).map((c) => c.single_stream_tps);
    tween("f-speed", speeds.length ? Math.max(...speeds) : NaN, fmt.rate);
    tween("f-mem", (s.lent_bytes || 0) / GIB, (v) => fmt.num(v, v >= 100 ? 0 : 1));
    const used = clusters.reduce((a, c) => a + (c.footprint_bytes || 0), 0);
    setText("f-mem-sub", `${fmt.gib(used)} GiB holding models now`);
    tween("f-nodes", s.nodes_total || s.nodes_online || 0, (v) => fmt.num(v));
    setText("f-nodes-sub", `${fmt.num(s.nodes_lending)} lending · ${fmt.num(s.members)} in clusters`);
    renderServed();

    renderLive(s);
    renderSide(s, clusters);
    renderModels(clusters, s.nodes || [], s);
    renderNodes();
    if (s.hub) setText("hub", `hub ${s.hub.version} · protocol ${s.hub.protocol} · up ${fmt.duration(s.hub.uptime_secs)}`);
  }

  /** The one place the page shows total tokens: the history's all-time
   *  totals (kept across hub restarts), else the hub's own counters. */
  function renderServed() {
    const a = hist && hist.totals_all;
    if (a && a.since) {
      tween("f-tok", (a.tokens_in || 0) + (a.tokens_out || 0), fmt.compact);
      setText("f-tok-since", `since ${fmt.day(a.since)}`);
      setText("f-tok-sub", `${fmt.compact(a.tokens_in)} in · ${fmt.compact(a.tokens_out)} out`);
    } else if (view) {
      const t = view.traffic || {};
      tween("f-tok", (t.tokens_total || 0) + (t.prompt_tokens_total || 0), fmt.compact);
      setText("f-tok-since", "since the hub started");
      setText("f-tok-sub", `${fmt.compact(t.prompt_tokens_total)} in · ${fmt.compact(t.tokens_total)} out`);
    }
  }

  // --- B. right now ---------------------------------------------------------------------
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

  function renderLive(s) {
    const t = s.traffic || {};
    const svg = $("live");
    const W = Math.max(200, svg.clientWidth || 800), H = 240, mid = Math.round(H * 0.62), top = 22, bottom = H - 8;
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const samples = (s.history || []).filter((h) => Number.isFinite(h.t));
    const end = samples.length ? Math.max(...samples.map((h) => h.t)) : Math.floor(Date.now() / 1000);
    const recent = samples.filter((h) => h.t >= end - LIVE_SECS);
    const out = recent.map((h) => ({ t: h.t, v: h.tokens_per_sec }));
    const hasIn = recent.some((h) => Number.isFinite(h.prompt_tokens_per_sec));
    const inp = hasIn ? recent.map((h) => ({ t: h.t, v: h.prompt_tokens_per_sec })) : [];
    const outMax = niceMax(Math.max(1, ...out.map((p) => p.v || 0)) * 1.1);
    const inMax = niceMax(Math.max(1, ...inp.map((p) => p.v || 0)) * 1.1);
    const labW = 130;
    const plotW = W - labW;
    // Output grows up from the line, input down from it; each its own scale.
    const lo = timePath(out, end - LIVE_SECS, end, plotW, mid - top, outMax, 30).replace(/([ML])([\d.]+),([\d.]+)/g, (_, c, x, y) => `${c}${x},${(Number(y) + top).toFixed(1)}`);
    const li = hasIn
      ? timePath(inp, end - LIVE_SECS, end, plotW, bottom - mid, inMax, 30).replace(/([ML])([\d.]+),([\d.]+)/g, (_, c, x, y) => `${c}${x},${(mid + (bottom - mid) - Number(y)).toFixed(1)}`)
      : "";
    $("live-out").setAttribute("d", lo);
    $("live-out-a").setAttribute("d", areaTo(lo, mid));
    $("live-in").setAttribute("d", li);
    $("live-in-a").setAttribute("d", areaTo(li, mid));
    const z = $("live-zero");
    z.setAttribute("x1", 0);
    z.setAttribute("x2", plotW);
    z.setAttribute("y1", mid + 0.5);
    z.setAttribute("y2", mid + 0.5);
    const po = lastPoint(lo) || [plotW, mid];
    const pi = lastPoint(li) || [plotW, mid];
    const lab = (id, p, text, dy) => {
      const e = $(id);
      e.setAttribute("x", W);
      e.setAttribute("y", Math.max(12, Math.min(H - 2, p[1] + dy)));
      setText(e, text);
    };
    lab("live-out-t", [po[0], Math.min(po[1], mid)], `${fmt.rate(t.tokens_per_sec)} tok/s out`, -6);
    lab("live-in-t", [pi[0], Math.max(pi[1], mid)], hasIn ? `${fmt.rate(t.prompt_tokens_per_sec)} tok/s in` : "", 16);
    const empty = $("live-empty");
    empty.setAttribute("x", plotW / 2);
    empty.setAttribute("y", mid - 20);
    setText(empty, recent.length > 1 ? "" : "Waiting for the first measurements.");
  }

  function renderSide(s, clusters) {
    const t = s.traffic || {};
    const slots = clusters.reduce((a, c) => a + (c.slots || 0), 0);
    const busy = clusters.reduce((a, c) => a + (c.requests_active || 0), 0);
    setText("n-slots", `${busy}/${slots}`);
    const pips = $("n-pips");
    if (slots <= 24) {
      const kids = [];
      for (let i = 0; i < slots; i++) kids.push(el("i", i < busy ? "on" : ""));
      pips.replaceChildren(...kids);
    } else pips.replaceChildren();
    tween("n-out", t.tokens_per_sec || 0, fmt.rate);
    tween("n-cap", t.capacity_tps || 0, fmt.rate);
    tween("n-rpm", t.requests_per_min || 0, (v) => fmt.num(v, v && v < 10 ? 1 : 0));
    // Transport details.
    const paths = {};
    let waits = 0, waitMs = 0;
    for (const n of s.nodes || []) {
      if (!n.link) continue;
      paths[n.link.path] = (paths[n.link.path] || 0) + 1;
      waits += n.link.waits || 0;
      waitMs += n.link.wait_ms || 0;
    }
    setText("t-links", ["direct", "relay", "hub"].filter((p) => paths[p]).map((p) => `${paths[p]} ${p}`).join(" · ") || "–");
    setText("t-wait", waits ? `${fmt.num(waitMs / waits, 0)} ms` : "–");
    setText("t-relay", `${fmt.bytes(t.relay_bytes)} · ${fmt.num(t.links_active)} open`);
    setText("t-reqs", fmt.num(t.requests_total));
    if (s.hub) setText("t-hub", `${s.hub.version} · protocol ${s.hub.protocol} · up ${fmt.duration(s.hub.uptime_secs)}`);
  }

  // --- C. the model ------------------------------------------------------------------------
  function renderModels(clusters, nodes, s) {
    const box = $("model-cards");
    if (!clusters.length) {
      const w = s.waiting;
      const card = el("div", "waiting");
      if (w) {
        card.append(
          el("h3", "", `Next: ${splitModel(w.model_name).name}`),
          el("p", "", `It needs ${fmt.gib(w.footprint_bytes)} GiB on at least ${w.min_members} machines. ${w.nodes_lending} machine${w.nodes_lending === 1 ? "" : "s"} lend ${fmt.gib(w.lent_bytes)} GiB now. The network forms the cluster on its own once the memory is there.`),
        );
        const m = el("div", "meter");
        const i = el("i");
        i.style.width = `${w.footprint_bytes ? Math.min(100, (100 * w.lent_bytes) / w.footprint_bytes) : 0}%`;
        m.append(i);
        card.append(m);
      } else {
        card.append(el("h3", "", "No model is loaded"), el("p", "", "The network loads one when enough machines lend memory for it."));
      }
      box.replaceChildren(card);
      return;
    }
    const byCluster = new Map();
    for (const n of nodes) {
      if (!n.cluster) continue;
      if (!byCluster.has(n.cluster)) byCluster.set(n.cluster, []);
      byCluster.get(n.cluster).push(n);
    }
    const byModel = new Map();
    for (const c of clusters) {
      if (!byModel.has(c.model_id)) byModel.set(c.model_id, []);
      byModel.get(c.model_id).push(c);
    }
    const primary = s.model || null;
    const cards = [];
    for (const [modelId, list] of byModel) {
      const m = splitModel(list[0].model_name || modelId);
      const card = el("article", "model");
      const idBox = el("div", "model-id");
      idBox.append(el("h3", "", m.name));
      const q = el("p", "quant");
      if (m.quant) q.append(el("span", "mono", m.quant));
      q.append(document.createTextNode(quantNote(m.quant)));
      idBox.append(q);
      const facts = el("dl", "facts");
      const fact = (k, v, unit, tip) => {
        const d = el("div", tip ? "tip" : "");
        if (tip) {
          d.dataset.tip = tip;
          d.tabIndex = 0;
        }
        const dd = el("dd");
        dd.append(el("span", "num", v));
        if (unit) dd.append(el("span", "unit", unit));
        d.append(el("dt", "", k), dd);
        facts.append(d);
      };
      const info = primary && primary.id === modelId ? primary : null;
      // TODO(stats-api): context and parameters are published for the main model only.
      fact("Context", info ? fmt.compact(info.context) : "–", info ? "tokens" : "", "How much text the model can read at once, question and answer together.");
      if (info) fact("Parameters", fmt.num(info.params_total_b), info.params_active_b && info.params_active_b < info.params_total_b ? `B · ${fmt.num(info.params_active_b)}B active` : "B", "The model's size. Mixture-of-experts models use only part of it per token.");
      fact("Memory", fmt.gib(list[0].footprint_bytes), "GiB per copy", "What one complete copy of the model takes across its machines.");
      fact("Copies", String(list.length), list.length === 1 ? "cluster" : "clusters", "Each copy is a cluster: the whole model split over several machines. More copies answer more requests at once.");
      idBox.append(facts);
      const qual = qualityFor(modelId);
      const ql = el("p", "quality");
      if (qual) {
        ql.append(el("span", "num", `${qual.matched}/${qual.of}`));
        const a = el("a", "", qual.what);
        a.href = qual.source;
        ql.append(a);
      } else {
        ql.append(el("span", "", "No published quality check for this model yet."));
      }
      idBox.append(ql);

      const reps = el("div", `replicas ${list.length > 6 ? "many" : ""}`);
      for (const c of list) {
        const members = (byCluster.get(c.generation) || []).sort((a, b) => (a.role === "head" ? -1 : b.role === "head" ? 1 : (b.share_bytes || 0) - (a.share_bytes || 0)));
        const rep = el("div", "replica");
        const head = el("div", "replica-head");
        const left = el("span");
        left.append(el("span", "rid", clusterLabel(c.generation)), el("span", `rstate ${c.state === "serving" ? "ok" : ""}`, `${c.state === "serving" ? "● " : "○ "}${STATE_TEXT[c.state] || c.state}`), document.createTextNode(` · ${c.machines} machines`));
        const stats = el("span", "rstats");
        const stat = (label, value, cls) => {
          const sp = el("span");
          sp.append(el("b", cls || "", value), document.createTextNode(` ${label}`));
          return sp;
        };
        stats.append(
          stat("slots busy", `${c.requests_active || 0}/${c.slots || 0}`),
          stat("tok/s out now", Number.isFinite(c.tokens_per_sec) ? fmt.rate(c.tokens_per_sec) : "–", "t-out"),
          stat("tok/s per request", c.single_stream_tps ? fmt.rate(c.single_stream_tps) : "–"),
        );
        head.append(left, stats);
        const split = el("div", "split");
        split.setAttribute("role", "img");
        split.setAttribute("aria-label", `Layers split over ${c.machines} machines`);
        for (const x of members) {
          const seg = el("span", x.role === "head" ? "head" : "worker");
          seg.style.flex = `${Math.max(1, x.share_bytes || 1)} 1 0`;
          const lat = x.role === "head" ? "engine" : x.link && x.link.ms_per_wait ? `${fmt.num(x.link.ms_per_wait, 0)} ms` : x.link ? x.link.path : "";
          seg.append(el("b", "", `${fmt.gib(x.share_bytes)} GiB`), el("small", "", `${publicAlias(x.id).slice(5)} · ${lat}`));
          seg.title = `${publicAlias(x.id)} · ${x.role} · ${HW_TEXT[x.accelerator] || x.accelerator} · ${fmt.gib(x.share_bytes)} GiB of layers${x.link && x.link.ms_per_wait ? ` · ${fmt.num(x.link.ms_per_wait, 0)} ms per round trip (${x.link.path})` : ""}`;
          split.append(seg);
        }
        const missing = (c.machines || 0) - members.length;
        if (missing > 0) {
          const seg = el("span", "unknown", `+${missing}`);
          seg.style.flex = `${members.length ? members.reduce((a, x) => a + (x.share_bytes || 0), 0) / members.length * missing : 1} 1 0`;
          seg.title = `${missing} machine${missing === 1 ? "" : "s"} beyond the public list`;
          split.append(seg);
        }
        rep.append(head, split);
        reps.append(rep);
      }
      const key = el("p", "split-key");
      key.append(el("i"), document.createTextNode("head: runs the engine"), el("i"), document.createTextNode("worker: holds layers · width is GiB of the model · ms is the wait per round trip"));
      key.children[0].style.background = "var(--mem)";
      key.children[1].style.background = "var(--mem-2)";
      reps.append(key);
      card.append(idBox, reps);
      cards.push(card);
    }
    box.replaceChildren(...cards);
  }

  // --- E. machines ----------------------------------------------------------------------------
  let sortKey = "contrib";
  for (const b of document.querySelectorAll("[data-sort]")) {
    b.addEventListener("click", () => {
      sortKey = b.dataset.sort;
      for (const o of document.querySelectorAll("[data-sort]")) o.setAttribute("aria-pressed", String(o === b));
      renderNodes();
    });
  }
  $("node-filter").addEventListener("input", () => renderNodes());

  function renderNodes() {
    if (!view) return;
    const all = view.nodes || [];
    const clusters = view.clusters || [];
    const total = view.nodes_total || all.length;
    const newest = newestVersion(all);
    $("node-filter").classList.toggle("hidden", all.length <= 12);
    const filtered = all.length > 12 ? filterNodes(all, $("node-filter").value, "", clusters) : all;
    const shown = sortNodes(filtered, sortKey, -1, clusters);
    const maxShared = Math.max(1, ...all.map((n) => sharedBytes(n)));
    const rows = shown.map((n, i) => {
      const st = nodeStatus(n, clusters);
      const li = el("li", `row s-${st.group}`);
      const id = el("span", "nid", publicAlias(n.id));
      if (updatePending(n, newest)) {
        const chip = el("span", "chip", "update");
        chip.title = `Runs ${shortVersion(n.version)}; the network runs ${shortVersion(newest)}`;
        id.append(chip);
      }
      const upd = updateLine(n);
      id.title = `version ${shortVersion(n.version) || "unknown"}` + (upd ? `\n${upd}` : "");
      const icons = el("span", "icons");
      icons.append(icon(n.accelerator, HW_TEXT[n.accelerator] || n.accelerator || "unknown hardware"), icon(n.os, OS_TEXT[n.os] || n.os || "unknown system"));
      const mem = el("span", "membar");
      const shared = n.lending ? sharedBytes(n) : 0;
      const label = el("span");
      label.append(el("b", "", `${fmt.gib(n.share_bytes || 0)}`), document.createTextNode(` of ${fmt.gib(shared)} GiB lent in use`));
      const bar = el("span", "bar");
      const lent = el("i");
      lent.style.width = `${(100 * shared) / maxShared}%`;
      const alloc = el("i", "alloc");
      alloc.style.width = `${(100 * (n.share_bytes || 0)) / maxShared}%`;
      bar.append(lent, alloc);
      mem.append(label, bar);
      mem.title = `${fmt.gib(n.ram_bytes)} GiB in the machine · ${fmt.gib(shared)} GiB lent · ${fmt.gib(n.share_bytes || 0)} GiB holding model layers`;
      const role = el("span", "role");
      role.append(el("b", "", n.role ? n.role : "standby"), document.createTextNode(n.cluster ? ` · ${clusterLabel(n.cluster)}` : ""));
      const up = el("span", "c-uptime tip");
      up.tabIndex = 0;
      up.dataset.tip = "Time connected in this session. The total across sessions is not published yet.";
      // TODO(stats-api): cumulative uptime per node; the feed only has this session's.
      up.append(el("span", "cell-k", "Online"), el("span", "cell-v", fmt.duration(n.online_secs)));
      const ct = el("span", "c-contrib tip");
      ct.tabIndex = 0;
      ct.dataset.tip = "Memory lent times hours connected, this session. Tokens served per machine are not published yet.";
      // TODO(stats-api): tokens served per node, cumulative.
      const c = contribution(n);
      ct.append(el("span", "cell-k", "GiB·h lent"), el("span", `cell-v ${c ? "" : "dim"}`, c ? fmt.num(c, c < 10 ? 1 : 0) : "–"));
      const state = el("span", `c-state state ${st.group}`);
      state.append(el("i"), document.createTextNode(st.text));
      li.append(el("span", "rank", String(i + 1)), id, icons, mem, role, up, ct, state);
      return li;
    });
    $("node-list").replaceChildren(...rows);
    $("node-list").classList.toggle("tall", shown.length > 14);
    setText("node-count", all.length < total ? `${fmt.num(all.length)} of ${fmt.num(total)}` : fmt.num(total));
    $("empty").classList.toggle("hidden", all.length > 0);
  }

  // --- D. history ----------------------------------------------------------------------------
  let windowName = "6h";
  const big = {};
  for (const f of document.querySelectorAll("[data-chart]")) {
    big[f.dataset.chart] = { fig: f, svg: f.querySelector("svg"), hover: f.querySelector(".hover"), from: f.querySelector(".from"), data: null };
    const svg = f.querySelector("svg");
    svg.addEventListener("mousemove", (e) => hoverBig(f.dataset.chart, e));
    svg.addEventListener("mouseleave", () => hoverBig(f.dataset.chart, null));
  }

  function moveSeg() {
    const on = document.querySelector('#seg [aria-pressed="true"]');
    const bg = $("seg-bg");
    if (!on) return;
    bg.style.width = `${on.offsetWidth}px`;
    bg.style.transform = `translateX(${on.offsetLeft}px)`;
  }

  /** Diverging chart: `up` above the line, `down` below, each its own scale. */
  function drawTokens(ts, up, down) {
    const c = big.tokens;
    const W = Math.max(200, c.svg.clientWidth || 600), H = 220, mid = 120;
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const maxUp = niceMax(Math.max(1, ...up.filter(Number.isFinite)));
    const maxDown = niceMax(Math.max(1, ...down.filter(Number.isFinite)));
    const lu = linePath(up, W, mid - 6, maxUp).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + 6).toFixed(1)}`);
    const ld = linePath(down, W, H - mid - 4, maxDown).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(mid + (H - mid - 4) - Number(y)).toFixed(1)}`);
    const kids = [
      svgEl("path", { d: areaTo(lu, mid), class: "a-out" }),
      svgEl("path", { d: lu, class: "l-out" }),
      svgEl("line", { x1: 0, x2: W, y1: mid + 0.5, y2: mid + 0.5, class: "zero" }),
      svgEl("path", { d: areaTo(ld, mid), class: "a-in" }),
      svgEl("path", { d: ld, class: "l-in" }),
    ];
    const t1 = svgEl("text", { x: 0, y: 12, class: "scale" });
    t1.textContent = `${fmt.compact(maxUp)} out/min`;
    const t2 = svgEl("text", { x: 0, y: H - 6, class: "scale" });
    t2.textContent = `${fmt.compact(maxDown)} in/min`;
    const anyTok = up.concat(down).some((v) => v > 0);
    if (anyTok) kids.push(t1, t2);
    if (!anyTok) {
      const e = svgEl("text", { x: W / 2, y: mid - 16, class: "empty", "text-anchor": "middle" });
      e.textContent = "No tokens in this window.";
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, cursor, text: (i) => `${Number.isFinite(up[i]) ? fmt.compact(up[i]) : "–"} out · ${Number.isFinite(down[i]) ? fmt.compact(down[i]) : "–"} in /min` };
  }

  function drawRate(ts, mean, median) {
    const c = big.rate;
    const W = Math.max(200, c.svg.clientWidth || 400), H = 220;
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const max = niceMax(Math.max(1, ...mean.filter(Number.isFinite), ...median.filter(Number.isFinite)) * 1.05);
    const lm = linePath(mean, W, H - 18, max).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + 18).toFixed(1)}`);
    const lp = linePath(median, W, H - 18, max).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + 18).toFixed(1)}`);
    const kids = [svgEl("path", { d: areaTo(lm, H), class: "a-out" }), svgEl("path", { d: lp, class: "l-out-dim" }), svgEl("path", { d: lm, class: "l-out" })];
    const t = svgEl("text", { x: 0, y: 12, class: "scale" });
    t.textContent = `${fmt.compact(max)} tok/s`;
    if (mean.some((v) => v > 0)) kids.push(t);
    if (!mean.some((v) => v > 0)) {
      const e = svgEl("text", { x: W / 2, y: H / 2, class: "empty", "text-anchor": "middle" });
      e.textContent = "Nothing served in this window.";
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, cursor, text: (i) => `${Number.isFinite(mean[i]) ? fmt.rate(mean[i]) : "–"} mean · ${Number.isFinite(median[i]) ? fmt.rate(median[i]) : "–"} median tok/s` };
  }

  function hoverBig(name, e) {
    const c = big[name];
    const d = c.data;
    if (!d || !d.ts.length) return;
    if (!e) {
      c.hover.textContent = "";
      d.cursor.setAttribute("visibility", "hidden");
      return;
    }
    const r = c.svg.getBoundingClientRect();
    const x = ((e.clientX - r.left) / r.width) * d.W;
    const step = d.ts.length > 1 ? d.W / (d.ts.length - 1) : d.W;
    const i = Math.max(0, Math.min(d.ts.length - 1, Math.round(x / step)));
    d.cursor.setAttribute("x1", i * step);
    d.cursor.setAttribute("x2", i * step);
    d.cursor.setAttribute("visibility", "visible");
    const when = windowName === "1h" || windowName === "6h" ? fmt.clock(d.ts[i]) : fmt.dayTime(d.ts[i]);
    c.hover.textContent = `${when} · ${d.text(i)}`;
  }

  function spark(key, values, cls) {
    const svg = document.querySelector(`.spark[data-key="${key}"] svg`);
    const W = Math.max(100, svg.clientWidth || 200), H = 44;
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const fin = values.filter(Number.isFinite);
    const lo = Math.min(0, ...fin), hi = Math.max(1e-9, ...fin);
    const line = linePath(values.map((v) => (Number.isFinite(v) ? v - lo : v)), W, H - 2, (hi - lo) * 1.1 || 1).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + 2).toFixed(1)}`);
    svg.replaceChildren(svgEl("path", { d: areaTo(line, H), class: `f-${cls}` }), svgEl("path", { d: line, class: `s-${cls}` }));
  }

  function renderHistory(h) {
    hist = h;
    const pts = h.points || [];
    const ts = pts.map((b) => b.t);
    const done = (b) => b.t + b.secs <= h.now;
    const perMin = (b, v) => (done(b) ? (v || 0) / Math.max(1, (b.secs || 60) / 60) : null);
    const seen = (b, v) => (b.observed_secs > 0 ? v : null);
    for (const e of document.querySelectorAll("[data-wlabel]")) setText(e, WINDOW_TEXT[windowName] || windowName);

    drawTokens(ts, pts.map((b) => perMin(b, b.tokens_out)), pts.map((b) => perMin(b, b.tokens_in)));
    drawRate(ts, pts.map((b) => (b.tps_n ? b.tps_avg : null)), pts.map((b) => (b.tps_n ? b.tps_p50 : null)));
    const from = ts.length ? (windowName === "1h" || windowName === "6h" ? fmt.clock(ts[0]) : fmt.dayTime(ts[0])) : "";
    for (const c of Object.values(big)) c.from.textContent = from;

    // The window's totals from the hub; summed from the points for an older hub.
    const t = h.totals || sumPoints(pts);
    setText("h-out", fmt.compact(t.tokens_out));
    setText("h-in", fmt.compact(t.tokens_in));
    setText("h-req", fmt.compact(t.head_requests));
    setText("h-rate", t.tps_n || t.avg_tps ? fmt.rate(t.avg_tps) : "–");

    const online = pts.map((b) => (b.online > 0 ? seen(b, b.online) : null));
    const clustersV = pts.map((b) => seen(b, b.clusters));
    const memV = pts.map((b) => (b.lent_bytes > 0 ? seen(b, b.lent_bytes / GIB) : null));
    const upV = pts.map((b) => (b.observed_secs > 0 ? (100 * b.serving_secs) / b.observed_secs : null));
    const lastOf = (v) => {
      const f = v.filter(Number.isFinite);
      return f.length ? f[f.length - 1] : NaN;
    };
    const since = ts.length ? ` since ${windowName === "1h" || windowName === "6h" ? fmt.clock(ts[0]) : fmt.day(ts[0])}` : "";
    tween("s-online", lastOf(online), (v) => fmt.num(v));
    setText("s-online-d", Number.isFinite(lastOf(online)) ? fmt.signed(windowDelta(online), (v) => fmt.num(v)) + since : "");
    tween("s-clusters", lastOf(clustersV), (v) => fmt.num(v));
    setText("s-clusters-d", Number.isFinite(lastOf(clustersV)) ? fmt.signed(windowDelta(clustersV), (v) => fmt.num(v)) + since : "");
    tween("s-mem", lastOf(memV), (v) => fmt.num(v, v >= 100 ? 0 : 1));
    setText("s-mem-d", Number.isFinite(lastOf(memV)) ? fmt.signed(windowDelta(memV), (v) => fmt.num(v, 1)) + since : "");
    tween("s-up", t.observed_secs ? t.uptime_pct : NaN, (v) => fmt.num(v, 1));
    spark("online", online, "grey");
    spark("clusters", clustersV, "grey");
    spark("mem", memV, "mem");
    spark("up", upV, "ok");

    // Incidents: the front door's failures by cause.
    const count = (outcomes) => pts.reduce((a, b) => {
      for (const plan of Object.values(b.requests || {})) for (const o of outcomes) a += plan[o] || 0;
      return a;
    }, 0);
    const c5 = count(["5xx"]), cns = count(["not_serving"]), cq = count(["queue_full"]), c4 = count(["4xx"]);
    const box = $("incidents");
    const kids = [el("span", "k", `Errors · ${WINDOW_TEXT[windowName] || windowName}`)];
    const item = (n, label, isErr) => {
      const sp = el("span", isErr && n ? "err" : "");
      sp.append(el("b", "", fmt.num(n)), document.createTextNode(` ${label}`));
      return sp;
    };
    if (c5 + cns + cq + c4 === 0) kids.push(el("span", "none", "No failed or rejected requests."));
    else {
      kids.push(
        item(c5 + cns + cq, "failed", true),
        el("span", "", `${fmt.num(c5)} server error · ${fmt.num(cns)} no cluster serving · ${fmt.num(cq)} queue full`),
        item(c4, "rejected", false),
        el("span", "", "bad request or key"),
      );
    }
    box.replaceChildren(...kids);

    const avail = availableWindows(h);
    for (const b of document.querySelectorAll("[data-window]")) {
      b.disabled = !avail.includes(b.dataset.window) && b.dataset.window !== windowName;
      b.title = b.disabled ? "Not enough history yet" : "";
    }
    moveSeg();
    renderServed();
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
      setText("history-note", "History unavailable. Showing the last loaded.");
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
  setInterval(loadHistory, 60000);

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
        setText("status-text", "Hub unreachable");
        setText("sentence", "The hub cannot be reached right now.");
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
    mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending, updateLine, SETTLE_SECS,
    publicAlias, clusterLabel, splitModel, nodeStatus, sortNodes, filterNodes, availableWindows, niceMax, timePath,
    heroSentence, quantNote, qualityFor, contribution, windowDelta,
  };
} else {
  boot();
}

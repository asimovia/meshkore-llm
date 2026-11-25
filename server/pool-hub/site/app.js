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
/** "needs 86.0 GB free on C:" when a node's disk cannot hold its model. */
function diskText(d) {
  if (!d || !(d.needs_free_bytes > 0)) return null;
  const gb = (b) => (b / 1e9).toFixed(1);
  const free = typeof d.free_bytes === "number" ? `, ${gb(d.free_bytes)} GB free now` : "";
  return `needs ${gb(d.needs_free_bytes)} GB free on ${d.volume || "its disk"}${free}`;
}

function nodeStatus(n, clusters) {
  const c = n.cluster ? (clusters || []).find((x) => x.generation === n.cluster) : null;
  if (n.engine === "failed") return { group: "error", text: "engine failed" };
  const disk = diskText(n.disk_short);
  if (disk) return { group: "error", text: disk };
  if (c) {
    if (n.engine === "downloading") return { group: "standby", text: downloadText(n.download) };
    if (n.engine === "starting") return { group: "standby", text: "starting engine" };
    if (n.engine === "stopped") return { group: "unavailable", text: "engine stopped" };
    if (c.state === "serving") return { group: "active", text: "serving" };
    return { group: "standby", text: "loading" };
  }
  if (n.paused) return { group: "unavailable", text: PAUSE_TEXT[n.paused] || "paused" };
  if (n.lending) return { group: "standby", text: "standby" };
  return { group: "unavailable", text: "not lending" };
}

/** "downloading model 36% (30.0 of 83.6 GB)", or without numbers when the
 *  hub does not send them (before the progress field). */
function downloadText(d) {
  if (!d || !(d.total_bytes > 0)) return "downloading model";
  const pct = Math.min(100, Math.floor((100 * d.done_bytes) / d.total_bytes));
  const gb = (b) => (b / 1e9).toFixed(1);
  return `downloading model ${pct}% (${gb(d.done_bytes)} of ${gb(d.total_bytes)} GB)`;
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

/** The hero sentence as parts; `kw` parts are the key words (the model and
 *  the speed), drawn in the landing's gradient. */
function heroParts(s) {
  const clusters = (s && s.clusters) || [];
  const serving = clusters.filter((c) => c.state === "serving");
  const t = (s && s.traffic) || {};
  const nodes = (s && (s.nodes_total || s.nodes_online)) || 0;
  const machines = (n) => `${n} machine${n === 1 ? "" : "s"}`;
  const P = (text, kw) => ({ text, kw: !!kw });
  if (serving.length) {
    const members = serving.reduce((a, c) => a + (c.machines || 0), 0);
    const models = [...new Set(serving.map((c) => splitModel(c.model_name || c.model_id).name))];
    const speeds = serving.map((c) => c.single_stream_tps || 0).filter((v) => v > 0);
    const speed = speeds.length ? Math.max(...speeds) : t.single_stream_tps || 0;
    const what = models.length === 1 ? models[0] : `${models.length} models`;
    const copies = serving.length > 1 ? ` in ${serving.length} clusters` : "";
    const upTo = new Set(speeds.map((v) => fmtRate(v))).size > 1 ? "up to " : "";
    const parts = [P(`${machines(members)} holding `), P(what, true), P(` between them${copies}`)];
    if (speed) parts.push(P(`, answering at ${upTo}`), P(`${fmtRate(speed)} tok/s`, true), P(" per request."));
    else parts.push(P("."));
    return parts;
  }
  if (clusters.length) {
    const c = clusters[0];
    return [P(`${machines(clusters.reduce((a, x) => a + (x.machines || 0), 0))} loading `), P(splitModel(c.model_name || c.model_id).name, true), P(". Answers start when it is in memory.")];
  }
  if (s && s.waiting) {
    const w = s.waiting;
    const have = w.nodes_lending ? `${machines(w.nodes_lending)} lending ${fmtGib(w.lent_bytes)} GiB. ` : "No machine is lending yet. ";
    return [P(have), P(splitModel(w.model_name).name, true), P(` needs ${fmtGib(w.footprint_bytes)} GiB on at least ${w.min_members} machines.`)];
  }
  return [P(nodes ? `${machines(nodes)} connected. No model is loaded yet.` : "No machine is connected yet.")];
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


/** Which of the three page states the Now view shows: `serving` (a copy
 *  answers), `loading` (a copy is forming: download and start-up), or
 *  `idle` (no copy: waiting for machines, or nothing to run). */
function pageState(s) {
  const clusters = (s && s.clusters) || [];
  if (clusters.some((c) => c.state === "serving")) return "serving";
  if (clusters.length) return "loading";
  return "idle";
}

/** Download progress of the forming copies, from what each member reports.
 *  `total` is null when no member reports byte counts (an older hub). */
function loadProgress(s) {
  const forming = new Set(((s && s.clusters) || []).filter((c) => c.state !== "serving").map((c) => c.generation));
  const rows = [];
  let done = 0, total = 0, counted = false;
  for (const n of (s && s.nodes) || []) {
    if (!forming.has(n.cluster)) continue;
    const d = n.download;
    const share = n.share_bytes || 0;
    let row;
    if (d && d.total_bytes > 0) {
      row = { id: n.id, role: n.role, accelerator: n.accelerator, phase: "downloading", done: d.done_bytes, total: d.total_bytes };
    } else if (n.engine === "ready") {
      row = { id: n.id, role: n.role, accelerator: n.accelerator, phase: "ready", done: share, total: share };
    } else if (n.engine === "starting") {
      row = { id: n.id, role: n.role, accelerator: n.accelerator, phase: "starting", done: share, total: share };
    } else {
      row = { id: n.id, role: n.role, accelerator: n.accelerator, phase: n.engine || "waiting", done: 0, total: 0 };
    }
    if (row.total > 0) {
      counted = true;
      done += Math.min(row.done, row.total);
      total += row.total;
    }
    rows.push(row);
  }
  return { rows, done, total: counted ? total : null };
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
  let hour = null;
  let feedStatus = "connecting";
  let lastReqs = null;

  // --- tabs -------------------------------------------------------------------------
  let tab = "now";
  function setTab(name) {
    tab = ["now", "history", "details"].includes(name) ? name : "now";
    for (const v of document.querySelectorAll(".view")) v.classList.toggle("hidden", v.dataset.view !== tab);
    for (const a of document.querySelectorAll("[data-tab]")) {
      if (a.dataset.tab === tab) a.setAttribute("aria-current", "page");
      else a.removeAttribute("aria-current");
    }
    if (tab === "history") {
      loadHistory();
      requestAnimationFrame(moveSeg);
    }
    if (view) render(view);
  }
  window.addEventListener("hashchange", () => setTab(location.hash.slice(1)));

  // --- header -------------------------------------------------------------------------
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

  // --- 1. state ----------------------------------------------------------------------------
  function status(s) {
    if (feedStatus === "offline") return { cls: "bad", text: "Hub unreachable" };
    const clusters = s.clusters || [];
    const serving = clusters.filter((c) => c.state === "serving").length;
    if (serving && serving === clusters.length) return { cls: "ok", text: "Operational" };
    if (serving) return { cls: "ok", text: `${serving} of ${clusters.length} clusters serving` };
    if (clusters.length) return { cls: "warn", text: "Loading a model" };
    if (s.waiting) return { cls: "warn", text: "Waiting for machines" };
    return { cls: "", text: "Idle" };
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
    setText("note", [s._note, FEED_TEXT[feedStatus] || ""].filter(Boolean).join(" "));

    // The one figure: speed per request, only while a copy serves and has measured it.
    const speeds = clusters.filter((c) => c.state === "serving" && c.single_stream_tps > 0).map((c) => c.single_stream_tps);
    const hasSpeed = state === "serving" && speeds.length > 0;
    show("speed", hasSpeed);
    if (hasSpeed) tween("f-speed", Math.max(...speeds), fmt.rate);
    let why = "";
    if (state === "serving" && !hasSpeed) why = "The speed shows after the first answer.";
    else if (state === "idle" && s.waiting) why = waitingWhy(s.waiting);
    else if (state === "idle") why = "Machines that lend memory form a copy of a model on their own; nothing is needed from you.";
    setText("speed-why", why);
    show("speed-why", !!why);

    show("loading", state === "loading");
    show("model", state === "serving");
    show("activity", state === "serving");
    if (state === "loading") renderLoading(s);
    if (state === "serving") {
      renderModels(clusters, s.nodes || [], s);
      drawActivity();
    }
    renderNodes();
    if (tab === "details") renderDetails(s);
    if (s.hub) setText("hub", `hub ${s.hub.version} · protocol ${s.hub.protocol} · up ${fmt.duration(s.hub.uptime_secs)}`);
  }

  function waitingWhy(w) {
    const missing = Math.max(0, (w.footprint_bytes || 0) - (w.lent_bytes || 0));
    const more = missing > 0 ? `${fmt.gib(missing)} GiB more lent memory` : `${Math.max(0, w.min_members - w.nodes_lending)} more lending machines`;
    return `To serve again the network needs ${more}. It forms the copy on its own once it has it.`;
  }

  // --- loading -------------------------------------------------------------------------
  const PHASE_TEXT = { downloading: "downloading", ready: "has the model", starting: "loading into memory", waiting: "waiting", stopped: "stopped", failed: "failed" };
  function renderLoading(s) {
    const p = loadProgress(s);
    if (p.total) {
      setText("load-done", fmt.gib(p.done));
      setText("load-of", `of ${fmt.gib(p.total)} GiB in place · ${fmt.num((100 * p.done) / p.total, 0)}%`);
      $("load-bar").style.width = `${Math.min(100, (100 * p.done) / p.total)}%`;
    } else {
      // TODO(stats-api): older hubs do not publish download bytes.
      setText("load-done", "");
      setText("load-of", "Download progress is not published by this hub yet.");
      $("load-bar").style.width = "0";
    }
    const rows = p.rows.map((r) => {
      const li = el("li", `load-row ${r.phase === "ready" ? "done" : ""}`);
      const who = el("span", "who", publicAlias(r.id));
      who.append(el("small", "", `${r.role || "member"} · ${HW_TEXT[r.accelerator] || r.accelerator || ""}`));
      const m = el("div", "meter");
      const i = el("i");
      i.style.width = r.total ? `${Math.min(100, (100 * r.done) / r.total)}%` : "0";
      m.append(i);
      const what = el("span", "what", r.phase === "downloading" ? `${fmt.gib(r.done)} / ${fmt.gib(r.total)} GiB` : PHASE_TEXT[r.phase] || r.phase);
      li.append(who, m, what);
      return li;
    });
    $("load-rows").replaceChildren(...rows);
  }

  // --- 2. the model ------------------------------------------------------------------------
  function renderModels(clusters, nodes, s) {
    const serving = clusters.filter((c) => c.state === "serving");
    const byCluster = new Map();
    for (const n of nodes) {
      if (!n.cluster) continue;
      if (!byCluster.has(n.cluster)) byCluster.set(n.cluster, []);
      byCluster.get(n.cluster).push(n);
    }
    const byModel = new Map();
    for (const c of serving) {
      if (!byModel.has(c.model_id)) byModel.set(c.model_id, []);
      byModel.get(c.model_id).push(c);
    }
    const primary = s.model || null;
    const cards = [];
    for (const [modelId, list] of byModel) {
      const m = splitModel(list[0].model_name || modelId);
      const card = el("article", "card model");
      const top = el("div", "model-top");
      const id = el("div");
      id.append(el("h3", "model-name", m.name));
      const q = el("p", "model-quant");
      if (m.quant) q.append(el("code", "", m.quant));
      q.append(document.createTextNode(quantNote(m.quant)));
      id.append(q);
      top.append(id);
      const qual = qualityFor(modelId);
      if (qual) {
        const ql = el("div", "quality");
        ql.append(el("span", "qv", `${qual.matched}/${qual.of}`));
        const p = el("p", "", `${qual.what}, on real tasks.`);
        p.append(el("br"));
        const a = el("a", "", "How it was measured");
        a.href = qual.source;
        p.append(a);
        ql.append(p);
        top.append(ql);
      }
      const facts = el("dl", "model-facts two");
      const fact = (k, v, unit, tip) => {
        const d = el("div");
        const dt = el("dt");
        const label = el("span", "tip", k);
        label.dataset.tip = tip;
        label.tabIndex = 0;
        dt.append(label);
        const dd = el("dd");
        dd.append(el("span", "num", v));
        if (unit) dd.append(el("span", "unit", unit));
        d.append(dt, dd);
        facts.append(d);
      };
      const info = primary && primary.id === modelId ? primary : null;
      // TODO(stats-api): context is published for the main model only.
      if (info) fact("Context", fmt.compact(info.context), "tokens", "How much text the model can read at once, question and answer together.");
      fact("Memory per copy", fmt.gib(list[0].footprint_bytes), "GiB", "What one complete copy of the model takes across its machines.");
      const reps = el("div", `replicas ${list.length > 3 ? "many" : ""}`);
      for (const c of list) reps.append(replica(c, (byCluster.get(c.generation) || []).sort((a, b) => (a.role === "head" ? -1 : b.role === "head" ? 1 : (b.share_bytes || 0) - (a.share_bytes || 0)))));
      card.append(top, facts, reps);
      cards.push(card);
    }
    $("model-cards").replaceChildren(...cards);
  }

  /** One copy of the model: the landing's "split by layers across machines". */
  function replica(c, members) {
    const rep = el("div", "replica");
    const head = el("p", "replica-head");
    head.append(el("span", "rid", clusterLabel(c.generation)), document.createTextNode(`${c.machines} machines, one copy of the model`));
    const bar = el("div", "split-bar");
    bar.setAttribute("role", "img");
    bar.setAttribute("aria-label", `The model's layers split over ${c.machines} machines`);
    const wires = el("div", "wires");
    wires.setAttribute("aria-hidden", "true");
    const cardsRow = el("div", "split-nodes");
    const colour = (x, i) => (x.role === "head" ? "var(--amber)" : i % 2 ? "var(--blue-2)" : "var(--blue)");
    const add = (flex, colourValue, title, b, sub, cls) => {
      const seg = el("i");
      seg.style.flex = flex;
      seg.style.background = colourValue;
      if (title) seg.title = title;
      bar.append(seg);
      const w = el("span");
      w.style.flex = flex;
      wires.append(w);
      const card = el("div", `split-node ${cls || ""}`);
      card.style.setProperty("--c", colourValue);
      card.style.flex = flex;
      card.append(el("b", "", b), el("span", "", sub));
      if (title) card.title = title;
      cardsRow.append(card);
    };
    members.forEach((x, i) => {
      const lat = x.link && x.link.ms_per_wait ? ` · ${fmt.num(x.link.ms_per_wait, 0)} ms per round trip (${x.link.path})` : "";
      add(`${Math.max(1, x.share_bytes || 1)} 1 0`, colour(x, i), `${publicAlias(x.id)} · ${fmt.gib(x.share_bytes)} GiB of the model${lat}`, `${fmt.gib(x.share_bytes)} GiB`, `${x.role === "head" ? "Head" : "Worker"} · ${HW_TEXT[x.accelerator] || x.accelerator}`);
    });
    const missing = (c.machines || 0) - members.length;
    if (missing > 0) {
      const avg = members.length ? members.reduce((a, x) => a + (x.share_bytes || 0), 0) / members.length : 1;
      add(`${Math.max(1, avg * missing)} 1 0`, "var(--line-2)", "", `+${missing}`, "beyond the public list", "more");
    }
    rep.append(head, bar, wires, cardsRow);
    return rep;
  }

  // --- 3. activity ------------------------------------------------------------------------
  const charts = {};
  function chartOf(name, root) {
    if (!charts[name]) {
      const box = root.querySelector(".plot-box");
      charts[name] = { svg: root.querySelector("svg"), tip: root.querySelector(".ctip"), data: null };
      box.addEventListener("pointermove", (e) => hover(name, e));
      box.addEventListener("pointerleave", () => hover(name, null));
    }
    return charts[name];
  }

  /** Output tokens per minute over the last hour: one series, one colour,
   *  two reference lines. */
  function drawActivity() {
    const c = chartOf("act", $("activity"));
    const pts = (hour && hour.points) || [];
    const done = pts.filter((b) => b.t + b.secs <= hour.now);
    const W = Math.max(200, c.svg.clientWidth || 800), H = 200, top = 18;
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const values = done.map((b) => (b.tokens_out || 0) / Math.max(1, b.secs / 60));
    const kids = [];
    if (!values.some((v) => v > 0)) {
      const e = svgEl("text", { x: W / 2, y: H / 2, class: "empty", "text-anchor": "middle" });
      e.textContent = done.length ? "No answers in the last hour." : "Collecting the first minutes.";
      kids.push(e);
      c.svg.replaceChildren(...kids);
      c.data = null;
      setText("act-from", "");
      return;
    }
    const max = niceMax(Math.max(...values) * 1.02);
    for (const f of [1, 0.5]) {
      const y = top + (H - top - 1) * (1 - f);
      kids.push(svgEl("line", { x1: 0, x2: W, y1: y + 0.5, y2: y + 0.5, class: "ref" }));
      const t = svgEl("text", { x: 0, y: y - 4, class: "ref-t" });
      t.textContent = `${fmt.compact(max * f)}${f === 1 ? " tokens/min" : ""}`;
      kids.push(t);
    }
    kids.push(svgEl("line", { x1: 0, x2: W, y1: H - 0.5, y2: H - 0.5, class: "zero" }));
    const d = linePath(values, W, H - top - 1, max).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${x},${(Number(y) + top).toFixed(1)}`);
    kids.push(svgEl("path", { d: areaTo(d, H), class: "a-out" }), svgEl("path", { d, class: "l-out" }));
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts: done.map((b) => b.t), W, bars: false, cursor, rows: (i) => [[`${fmt.compact(values[i])} out`, "t-out"], ["tokens per minute", ""]] };
    setText("act-from", done.length ? fmt.clock(done[0].t) : "");
  }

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

  /** The value under the pointer, in a tooltip; nothing stays drawn after. */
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

  // --- 4. machines ------------------------------------------------------------------------
  $("node-filter").addEventListener("input", () => renderNodes());

  function renderNodes() {
    if (!view) return;
    const all = view.nodes || [];
    const clusters = view.clusters || [];
    const total = view.nodes_total || all.length;
    show("node-filter", all.length > 12);
    const filtered = all.length > 12 ? filterNodes(all, $("node-filter").value, "", clusters) : all;
    const shown = sortNodes(filtered, "status", 1, clusters);
    const td = (cls, text) => el("td", cls, text);
    const rows = shown.map((n) => {
      const st = nodeStatus(n, clusters);
      const tr = el("tr", `s-${st.group}`);
      const id = td("nid", publicAlias(n.id));
      const upd = updateLine(n);
      id.title = `version ${shortVersion(n.version) || "unknown"}` + (upd ? `\n${upd}` : "");
      const role = td("role");
      role.append(el("span", `chip-role ${n.role || "standby"}`, n.role || "standby"));
      const state = td("st");
      // The long download line ("downloading model 36% (30.0 of 83.6 GB)")
      // is shortened in the table; the full line is its tooltip.
      const short = st.text.replace(/^downloading model (\d+%).*$/, "downloading $1");
      const sp = el("span", `state ${st.group}`);
      sp.append(el("i"), document.createTextNode(short));
      if (short !== st.text) sp.title = st.text;
      state.append(sp);
      tr.append(
        id,
        td("hw", HW_TEXT[n.accelerator] || n.accelerator || "–"),
        td("mem r num", n.lending ? `${fmt.gib(sharedBytes(n))} GiB` : "–"),
        role,
        td("up r num", fmt.duration(n.online_secs)),
        state,
      );
      return tr;
    });
    $("node-rows").replaceChildren(...rows);
    $("node-scroll").classList.toggle("tall", shown.length > 14);
    setText("node-count", all.length < total ? `${fmt.num(all.length)} of ${fmt.num(total)}` : fmt.num(total));
    show("empty", all.length === 0);
    show("node-scroll", all.length > 0);
  }

  // --- details ------------------------------------------------------------------------------
  function renderDetails(s) {
    const t = s.traffic || {};
    const clusters = s.clusters || [];
    const slots = clusters.reduce((a, c) => a + (c.slots || 0), 0);
    const busy = clusters.reduce((a, c) => a + (c.requests_active || 0), 0);
    const paths = {};
    let waits = 0, waitMs = 0;
    for (const n of s.nodes || []) {
      if (!n.link) continue;
      paths[n.link.path] = (paths[n.link.path] || 0) + 1;
      waits += n.link.waits || 0;
      waitMs += n.link.wait_ms || 0;
    }
    const m = s.model;
    const items = [
      ["Output now", `${fmt.rate(t.tokens_per_sec)}`, "tok/s"],
      ["Input now", Number.isFinite(t.prompt_tokens_per_sec) ? fmt.rate(t.prompt_tokens_per_sec) : "–", "tok/s"],
      ["Capacity, estimated", fmt.rate(t.capacity_tps), "tok/s"],
      ["Requests", fmt.num(t.requests_per_min, t.requests_per_min && t.requests_per_min < 10 ? 1 : 0), "/min"],
      ["Slots busy", `${busy}/${slots}`, ""],
      ["Network memory", fmt.gib(s.lent_bytes), "GiB lent"],
      ["Machines", `${fmt.num(s.nodes_total || s.nodes_online)}`, `${fmt.num(s.nodes_lending)} lending`],
      ["Parameters", m ? fmt.num(m.params_total_b) : "–", m ? (m.params_active_b && m.params_active_b < m.params_total_b ? `B, ${fmt.num(m.params_active_b)}B active` : "B") : ""],
      ["Copies", String(clusters.length), clusters.length === 1 ? "cluster" : "clusters"],
      ["Model links", ["direct", "relay", "hub"].filter((p) => paths[p]).map((p) => `${paths[p]} ${p}`).join(" · ") || "–", ""],
      ["Wait per round trip", waits ? fmt.num(waitMs / waits, 0) : "–", waits ? "ms" : ""],
      ["Hub relay traffic", fmt.bytes(t.relay_bytes), `${fmt.num(t.links_active)} open`],
      ["Requests since the hub started", fmt.num(t.requests_total), ""],
      // TODO(stats-api): the queue length is only in the authenticated /metrics.
      ["Queue at the front door", "not published", ""],
      ["Hub", s.hub ? `${s.hub.version}` : "–", s.hub ? `protocol ${s.hub.protocol} · up ${fmt.duration(s.hub.uptime_secs)}` : ""],
    ];
    $("details").replaceChildren(
      ...items.map(([k, v, u]) => {
        const d = el("div");
        const dd = el("dd", v === "not published" ? "txt" : "", v);
        if (u) dd.append(el("span", "unit", u));
        d.append(el("dt", "", k), dd);
        return d;
      }),
    );
    $("detail-clusters").replaceChildren(
      ...(clusters.length
        ? clusters.map((c) => {
            const r = el("div", "cl-row");
            const kv = (k, v) => {
              const sp = el("span");
              sp.append(el("b", "", v), document.createTextNode(` ${k}`));
              return sp;
            };
            r.append(
              el("b", "", clusterLabel(c.generation)),
              el("span", "", `${splitModel(c.model_name).name} · ${STATE_TEXT[c.state] || c.state}`),
              kv("machines", String(c.machines)),
              kv("slots busy", `${c.requests_active || 0}/${c.slots || 0}`),
              kv("tok/s out now", Number.isFinite(c.tokens_per_sec) ? fmt.rate(c.tokens_per_sec) : "–"),
              kv("tok/s per request", c.single_stream_tps ? fmt.rate(c.single_stream_tps) : "–"),
              kv("GiB used of", `${fmt.gib(c.footprint_bytes)}`),
              kv("GiB lent", fmt.gib(c.lent_bytes)),
            );
            return r;
          })
        : [el("p", "note", "No cluster is running.")]),
    );
    $("detail-nodes").replaceChildren(
      ...(s.nodes || []).map((n) => {
        const tr = el("tr");
        const td = (cls, text) => el("td", cls, text);
        tr.append(
          td("nid", publicAlias(n.id)),
          td("os", OS_TEXT[n.os] || n.os || "–"),
          td("r num", `${fmt.gib(n.ram_bytes)} GiB`),
          td("r num", n.lending ? `${fmt.gib(sharedBytes(n))} GiB` : "–"),
          td("r num", n.share_bytes ? `${fmt.gib(n.share_bytes)} GiB` : "–"),
          td("clu", n.cluster ? clusterLabel(n.cluster) : "–"),
          td("", n.link ? `${n.link.path}${n.link.ms_per_wait ? ` · ${fmt.num(n.link.ms_per_wait, 0)} ms` : ""}` : n.role === "head" ? "engine" : "–"),
          td("num", shortVersion(n.version) || "–"),
        );
        return tr;
      }),
    );
  }

  // --- history tab ------------------------------------------------------------------------
  let windowName = "6h";
  const whenOf = (t) => (windowName === "1h" || windowName === "6h" || tab === "now" ? fmt.clock(t) : fmt.dayTime(t));

  function moveSeg() {
    const on = document.querySelector('#seg [aria-pressed="true"]');
    const bg = $("seg-bg");
    if (!on) return;
    bg.style.width = `${on.offsetWidth}px`;
    bg.style.transform = `translateX(${on.offsetLeft - 3}px)`;
  }

  function drawTokens(ts, up, down) {
    const c = chartOf("tokens", document.querySelector('[data-chart="tokens"]'));
    const W = Math.max(200, c.svg.clientWidth || 600), H = 240, mid = 132, top = 18, bottom = H - 4;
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
    a1.textContent = "OUTPUT ↑";
    const a2 = svgEl("text", { x: W, y: bottom - 6, class: "axis-in", "text-anchor": "end" });
    a2.textContent = "INPUT ↓";
    kids.push(z, a1, a2);
    if (!anyTok) {
      const e = svgEl("text", { x: W / 2, y: mid - 24, class: "empty", "text-anchor": "middle" });
      e.textContent = "No tokens in this window.";
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, bars: true, cursor, rows: (i) => [[`${Number.isFinite(up[i]) ? fmt.compact(up[i]) : "–"} out`, "t-out"], [`${Number.isFinite(down[i]) ? fmt.compact(down[i]) : "–"} in`, "t-in"], ["tokens per minute", ""]] };
  }

  function drawRate(ts, mean, median) {
    const c = chartOf("rate", document.querySelector('[data-chart="rate"]'));
    const W = Math.max(200, c.svg.clientWidth || 400), H = 240, top = 18;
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
      e.textContent = "Nothing served in this window.";
      kids.push(e);
    }
    const cursor = svgEl("line", { x1: 0, x2: 0, y1: 0, y2: H, class: "cursor", visibility: "hidden" });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, W, bars: false, cursor, rows: (i) => [[`${Number.isFinite(mean[i]) ? fmt.rate(mean[i]) : "–"} mean`, "t-out"], [`${Number.isFinite(median[i]) ? fmt.rate(median[i]) : "–"} median`, ""], ["tok/s while serving", ""]] };
  }

  /** A step series inside its tile, from the first bucket to now. */
  function spark(key, pts, values, cls, t1) {
    const svg = document.querySelector(`.spark[data-key="${key}"] svg`);
    const W = Math.max(100, svg.clientWidth || 200), H = 56;
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const series = pts.map((b, i) => ({ t: b.t, v: values[i] })).filter((p) => Number.isFinite(p.v));
    if (series.length < 2) {
      const t = svgEl("text", { x: 0, y: H / 2, class: "empty" });
      t.textContent = "Not enough data yet.";
      svg.replaceChildren(t);
      return;
    }
    const t0 = series[0].t;
    const lo = Math.min(...series.map((p) => p.v)), hi = Math.max(...series.map((p) => p.v));
    const pad = 8;
    let d;
    if (hi === lo) d = `M0,${H / 2} L${W},${H / 2}`;
    else {
      const pathPts = series.concat([{ t: t1, v: series[series.length - 1].v }]).map((p) => ({ t: p.t, v: p.v - lo }));
      d = timePath(pathPts, t0, t1, W - 2, H - 2 * pad, hi - lo, Infinity).replace(/([ML])([\d.]+),([\d.]+)/g, (_, k, x, y) => `${k}${(Number(x) + 1).toFixed(1)},${(Number(y) + pad).toFixed(1)}`);
    }
    svg.replaceChildren(svgEl("path", { d, class: `s-${cls}` }));
  }

  function renderHistory(h) {
    hist = h;
    renderServedNote();
    if (tab !== "history") return;
    const pts = h.points || [];
    const ts = pts.map((b) => b.t);
    const done = (b) => b.t + b.secs <= h.now;
    const perMin = (b, v) => (done(b) ? (v || 0) / Math.max(1, (b.secs || 60) / 60) : null);
    const seen = (b, v) => (b.observed_secs > 0 ? v : null);
    for (const e of document.querySelectorAll("[data-wlabel]")) setText(e, WINDOW_TEXT[windowName] || windowName);
    drawTokens(ts, pts.map((b) => perMin(b, b.tokens_out)), pts.map((b) => perMin(b, b.tokens_in)));
    drawRate(ts, pts.map((b) => (b.tps_n ? b.tps_avg : null)), pts.map((b) => (b.tps_n ? b.tps_p50 : null)));
    const from = ts.length ? whenOf(ts[0]) : "";
    for (const e of document.querySelectorAll("#view-history .from")) e.textContent = from;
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
    const signed = (v, f) => (Number.isFinite(lastOf(v)) ? (windowDelta(v) ? fmt.signed(windowDelta(v), f) : "no change") : "");
    tween("s-online", lastOf(online), (v) => fmt.num(v));
    setText("s-online-d", signed(online, (v) => fmt.num(v)));
    tween("s-clusters", lastOf(clustersV), (v) => fmt.num(v));
    setText("s-clusters-d", signed(clustersV, (v) => fmt.num(v)));
    tween("s-mem", lastOf(memV), (v) => fmt.num(v, v >= 100 ? 0 : 1));
    setText("s-mem-d", signed(memV, (v) => fmt.num(v, 1)));
    tween("s-up", t.observed_secs ? t.uptime_pct : NaN, (v) => fmt.num(v, 1));
    setText("s-up-d", t.observed_secs ? "of the time" : "");
    spark("online", pts, online, "grey", h.now);
    spark("clusters", pts, clustersV, "grey", h.now);
    spark("mem", pts, memV, "mem", h.now);
    spark("up", pts, upV, "ok", h.now);
    setText("spark-range", ts.length ? `· from ${whenOf(ts[0])} to now, change over that span` : "");

    const e = errorSplit(pts);
    const box = $("incidents");
    const kids = [el("span", "k", `Errors · ${WINDOW_TEXT[windowName] || windowName}`)];
    const item = (n, label, isErr) => {
      const sp = el("span", isErr && n ? "err" : "");
      sp.append(el("b", "", fmt.num(n)), document.createTextNode(` ${label}`));
      return sp;
    };
    if (e.failed + e.rejected === 0) kids.push(el("span", "none", "No failed or rejected requests."));
    else {
      kids.push(item(e.failed, "failed", true));
      if (e.failed) kids.push(el("span", "", `${fmt.num(e.server)} server error · ${fmt.num(e.notServing)} no cluster serving · ${fmt.num(e.queue)} queue full`));
      kids.push(item(e.rejected, "rejected (bad request or key)", false));
    }
    if (e.expected) kids.push(el("span", "exp", `${fmt.num(e.expected)} turned away while no copy was serving (expected while a model loads)`));
    box.replaceChildren(...kids);

    const a = h.totals_all || {};
    const tot = $("totals");
    if (a.since) {
      tot.replaceChildren(
        document.createTextNode(`Since ${fmt.day(a.since)}: `),
        el("b", "", fmt.compact((a.tokens_in || 0) + (a.tokens_out || 0))),
        document.createTextNode(" tokens served, "),
        el("b", "", fmt.compact(a.head_requests)),
        document.createTextNode(" requests."),
      );
    } else tot.replaceChildren();

    const avail = availableWindows(h);
    for (const b of document.querySelectorAll("[data-window]")) {
      b.disabled = !avail.includes(b.dataset.window) && b.dataset.window !== windowName;
      b.title = b.disabled ? "Not enough history yet" : "";
    }
    moveSeg();
  }
  function renderServedNote() {}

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

  async function fetchHistory(w) {
    const r = await fetch(`/pool/v1/history?window=${w}`, { cache: "no-store" });
    if (!r.ok) throw new Error(String(r.status));
    return r.json();
  }
  async function loadHour() {
    try {
      hour = await fetchHistory("1h");
    } catch {
      try {
        // An older hub has no 1h window: the last hour of its 6h one.
        const h = await fetchHistory("6h");
        h.points = (h.points || []).filter((b) => b.t >= h.now - 3600);
        hour = h;
      } catch {
        return;
      }
    }
    if (view && pageState(view) === "serving") drawActivity();
  }
  async function loadHistory() {
    if (tab !== "history") return;
    try {
      let h;
      try {
        h = await fetchHistory(windowName);
      } catch (e) {
        if (windowName === "6h") throw e;
        windowName = "6h";
        press();
        h = await fetchHistory("6h");
      }
      renderHistory(h);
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
  loadHour();
  setInterval(() => {
    loadHour();
    loadHistory();
  }, 60000);

  let resizeTimer = null;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (view) render(view);
      if (hist && tab === "history") renderHistory(hist);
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
  setTab(location.hash.slice(1));
  feed.start();
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      feed.wake();
      loadHour();
      loadHistory();
    }
  });
  window.addEventListener("online", () => feed.wake());
}

if (typeof module === "object" && module.exports) {
  module.exports = {
    mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending, updateLine, downloadText, diskText, SETTLE_SECS,
    publicAlias, clusterLabel, splitModel, nodeStatus, sortNodes, filterNodes, availableWindows, niceMax, timePath,
    heroSentence, heroParts, quantNote, qualityFor, contribution, windowDelta, pageState, loadProgress, errorSplit,
  };
} else {
  boot();
}

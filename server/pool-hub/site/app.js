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

// --- page --------------------------------------------------------------------

const GIB = 1024 ** 3;

const fmt = {
  num(n, digits = 0) {
    return Number(n || 0).toLocaleString("en-US", { maximumFractionDigits: digits, minimumFractionDigits: digits });
  },
  /** One decimal below 10, none above: 2.4, 36, 1,204. */
  rate(n) {
    n = Number(n || 0);
    return fmt.num(n, n > 0 && n < 10 ? 1 : 0);
  },
  gib(bytes) {
    const g = (bytes || 0) / GIB;
    return fmt.num(g, g >= 100 ? 0 : 1);
  },
  bytes(b) {
    b = Number(b || 0);
    if (b >= GIB) return `${fmt.num(b / GIB, 1)} GiB`;
    if (b >= 1024 ** 2) return `${fmt.num(b / 1024 ** 2, 1)} MiB`;
    return `${fmt.num(b / 1024, 0)} KiB`;
  },
  compact(n) {
    n = Number(n || 0);
    if (n >= 1e12) return fmt.num(n / 1e12, 2) + "T";
    if (n >= 1e9) return fmt.num(n / 1e9, 2) + "B";
    if (n >= 1e6) return fmt.num(n / 1e6, 2) + "M";
    if (n >= 1e4) return fmt.num(n / 1e3, 1) + "k";
    return fmt.num(n);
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
  year(unix) {
    return new Date(unix * 1000).toLocaleDateString([], { year: "numeric", month: "short", day: "numeric" });
  },
};

const STATE_TEXT = { serving: "serving", forming: "loading model", draining: "draining", idle: "idle", waiting: "waiting for machines" };
const FEED_TEXT = { live: "", polling: "live updates paused; refreshing every 5 s", stale: "connection went quiet; reconnecting", reconnecting: "reconnecting", offline: "hub unreachable; showing the last data" };
const AGENT_PROMPT =
  "Read https://llm.meshkore.com/llms.txt and follow it. It explains how to join the MeshKore LLM network from this machine " +
  "with one signed installer (https://llm.meshkore.com/join) and how to call the shared model. Set up the node, confirm it shows " +
  "in https://llm.meshkore.com/pool/v1/stats, then use the OpenAI-compatible endpoint it opens at http://127.0.0.1:17080/v1.";
const SVG = "http://www.w3.org/2000/svg";
const LIVE_SECS = 600;

function boot() {
  const $ = (id) => document.getElementById(id);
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
    const e = document.createElementNS(SVG, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    return e;
  };
  let view = null;
  let hist = null;
  let feedStatus = "connecting";

  // --- header ----------------------------------------------------------------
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

  function globalState(s) {
    if (feedStatus === "offline") return { cls: "bad", text: "hub unreachable" };
    const clusters = s.clusters || [];
    const serving = clusters.filter((c) => c.state === "serving").length;
    if (serving) return { cls: "ok", text: serving === clusters.length ? "operational" : `${serving} of ${clusters.length} clusters serving` };
    if (clusters.length) return { cls: "warn", text: "loading model" };
    if (s.waiting) return { cls: "warn", text: "waiting for machines" };
    return { cls: "", text: STATE_TEXT[s.state] || "idle" };
  }

  // --- live frame -------------------------------------------------------------
  function render(s) {
    const t = s.traffic || {};
    const clusters = s.clusters || [];
    const nodes = s.nodes || [];
    const g = globalState(s);
    $("net-status").className = `net-status ${g.cls}`;
    setText("net-status-text", g.cls === "ok" ? "Network operational" : g.text);
    $("state").className = `pill ${g.cls}`;
    setText("state", g.text);
    setText("note", [s._note, FEED_TEXT[feedStatus] || ""].filter(Boolean).join(" · "));

    const total = s.nodes_total || s.nodes_online || 0;
    setText("k-nodes", fmt.num(total));
    setText("k-nodes-s", `${fmt.num(s.nodes_lending)} lending · ${fmt.num(s.members)} in clusters`);
    const serving = clusters.filter((c) => c.state === "serving").length;
    const models = new Set(clusters.map((c) => c.model_id)).size;
    setText("k-clusters", fmt.num(clusters.length));
    setText("k-clusters-s", clusters.length ? `${serving} serving · ${models} model${models === 1 ? "" : "s"}` : s.waiting ? "forming when enough memory is lent" : "none");
    setText("k-mem", fmt.gib(s.lent_bytes));
    const used = clusters.reduce((a, c) => a + (c.footprint_bytes || 0), 0);
    setText("k-mem-s", `${fmt.gib(used)} GiB holding models`);
    setText("k-cap", fmt.rate(t.capacity_tps));
    const slots = clusters.reduce((a, c) => a + (c.slots || 0), 0);
    setText("k-cap-s", t.capacity_tps ? `per-request speed × ${slots} slots` : "measured after the first request");
    setText("k-tps", fmt.rate(t.tokens_per_sec));
    setText("k-tps-s", Number.isFinite(t.prompt_tokens_per_sec) ? `${fmt.rate(t.prompt_tokens_per_sec)} tok/s in · 1-min average` : "generated, 1-min average");
    setText("k-rpm", fmt.num(t.requests_per_min, t.requests_per_min && t.requests_per_min < 10 ? 1 : 0));
    setText("k-rpm-s", `${fmt.num(t.requests_active)} in progress`);
    renderServed();

    renderLive(s);
    renderFacts(s, nodes, clusters);
    renderClusters(clusters, nodes, s.waiting);
    renderNodes();
    if (s.hub) setText("hub", `hub ${s.hub.version} · protocol ${s.hub.protocol} · up ${fmt.duration(s.hub.uptime_secs)}`);
    const dot = $("net-status").querySelector(".dot");
    dot.classList.add("tick");
    setTimeout(() => dot.classList.remove("tick"), 300);
  }

  /** Total tokens: the history's all-time totals (kept across hub
   *  restarts); the hub's own counters until the history has loaded. */
  function renderServed() {
    const a = hist && hist.totals_all;
    if (a && a.since) {
      setText("k-tok", fmt.compact((a.tokens_in || 0) + (a.tokens_out || 0)));
      setText("k-tok-s", `${fmt.compact(a.tokens_in)} in · ${fmt.compact(a.tokens_out)} out`);
      $("k-tok-s").title = `input and output tokens since ${fmt.year(a.since)}`;
    } else if (view) {
      const t = view.traffic || {};
      setText("k-tok", fmt.compact((t.tokens_total || 0) + (t.prompt_tokens_total || 0)));
      setText("k-tok-s", `${fmt.compact(t.prompt_tokens_total)} in · ${fmt.compact(t.tokens_total)} out`);
      $("k-tok-s").title = "input and output tokens since the hub started";
    }
  }

  // Live chart: persistent paths, only their `d` changes (no flicker).
  const live = {};
  function liveSvg(id, h) {
    const svg = $(id);
    if (!live[id]) {
      live[id] = {
        grid: svgEl("g", {}),
        fill: svgEl("path", { class: id === "live-out" ? "fill-yellow" : "fill-violet" }),
        ref: svgEl("path", { class: "ref" }),
        line: svgEl("path", { class: id === "live-out" ? "yellow" : "violet" }),
      };
      svg.append(live[id].grid, live[id].fill, live[id].ref, live[id].line);
    }
    const w = Math.max(100, svg.clientWidth || 600);
    svg.setAttribute("viewBox", `0 0 ${w} ${h}`);
    return { parts: live[id], w };
  }

  function grid(g, w, h, max, unit, lines) {
    const kids = [];
    for (let i = 0; i <= lines; i++) {
      const y = Math.round((h * i) / lines) + 0.5;
      kids.push(svgEl("line", { class: "grid", x1: 0, x2: w, y1: y, y2: y }));
      const v = max * (1 - i / lines);
      if (i < lines) {
        const lab = svgEl("text", { class: "ylab", x: 2, y: y + 11 });
        lab.textContent = `${v < 10 && v % 1 ? fmt.num(v, 2).replace(/0$/, "") : fmt.compact(v)}${i === 0 && unit ? " " + unit : ""}`;
        kids.push(lab);
      }
    }
    g.replaceChildren(...kids);
  }

  function renderLive(s) {
    const t = s.traffic || {};
    const samples = (s.history || []).filter((h) => Number.isFinite(h.t));
    const end = samples.length ? Math.max(...samples.map((h) => h.t)) : Math.floor(Date.now() / 1000);
    const t0 = end - LIVE_SECS;
    const recent = samples.filter((h) => h.t >= t0);
    const out = recent.map((h) => ({ t: h.t, v: h.tokens_per_sec }));
    const hasIn = recent.some((h) => Number.isFinite(h.prompt_tokens_per_sec));
    const inp = hasIn ? recent.map((h) => ({ t: h.t, v: h.prompt_tokens_per_sec })) : [];
    const outPeak = Math.max(0, ...out.map((p) => p.v || 0));
    const inPeak = Math.max(0, ...inp.map((p) => p.v || 0));
    setText("l-out", fmt.rate(t.tokens_per_sec));
    setText("l-out-peak", fmt.rate(outPeak));
    setText("l-cap", t.capacity_tps ? fmt.rate(t.capacity_tps) : "-");
    setText("l-in", hasIn ? fmt.rate(t.prompt_tokens_per_sec) : "-");
    setText("l-in-peak", hasIn ? fmt.rate(inPeak) : "-");

    const H1 = 210, H2 = 72;
    const a = liveSvg("live-out", H1);
    const max1 = niceMax(Math.max(outPeak, t.capacity_tps || 0, 1) * 1.08);
    grid(a.parts.grid, a.w, H1, max1, "tok/s", 4);
    const line = timePath(out, t0, end, a.w, H1, max1, 30);
    a.parts.line.setAttribute("d", line);
    a.parts.fill.setAttribute("d", areaFrom(line, H1));
    const capY = t.capacity_tps ? (H1 - (t.capacity_tps / max1) * H1).toFixed(1) : null;
    a.parts.ref.setAttribute("d", capY ? `M0,${capY} L${a.w},${capY}` : "");

    const b = liveSvg("live-in", H2);
    const max2 = niceMax(Math.max(inPeak, 1) * 1.08);
    grid(b.parts.grid, b.w, H2, max2, "tok/s in", 2);
    const line2 = hasIn ? timePath(inp, t0, end, b.w, H2, max2, 30) : "";
    b.parts.line.setAttribute("d", line2);
    b.parts.fill.setAttribute("d", areaFrom(line2, H2));
    b.parts.ref.setAttribute("d", "");
  }

  /** Close each run of a line path down to the baseline. */
  function areaFrom(line, h) {
    if (!line) return "";
    return line
      .split(/(?=M)/)
      .map((run) => {
        const pts = run.match(/[ML]([\d.]+),/g) || [];
        if (pts.length < 2) return "";
        const x0 = pts[0].slice(1, -1), x1 = pts[pts.length - 1].slice(1, -1);
        return `${run.trim()} L${x1},${h} L${x0},${h} Z`;
      })
      .join(" ");
  }

  function renderFacts(s, nodes, clusters) {
    const t = s.traffic || {};
    const slots = clusters.reduce((a, c) => a + (c.slots || 0), 0);
    const busy = clusters.reduce((a, c) => a + (c.requests_active || 0), 0);
    setText("f-slots", `${fmt.num(busy)} / ${fmt.num(slots)}`);
    $("f-slots-bar").style.width = slots ? `${Math.min(100, (100 * busy) / slots)}%` : "0";
    const speeds = clusters.filter((c) => c.single_stream_tps > 0);
    const sp = speeds.map((c) => c.single_stream_tps);
    const lo = Math.min(...sp), hi = Math.max(...sp);
    setText("f-single", !sp.length ? "measured on first request" : lo === hi ? `${fmt.rate(lo)} tok/s` : `${fmt.rate(lo)} – ${fmt.rate(hi)} tok/s`);
    setText("f-reqs", fmt.num(t.requests_total));
    const paths = {};
    let waits = 0, waitMs = 0;
    for (const n of nodes) {
      if (!n.link) continue;
      paths[n.link.path] = (paths[n.link.path] || 0) + 1;
      waits += n.link.waits || 0;
      waitMs += n.link.wait_ms || 0;
    }
    const order = ["direct", "relay", "hub"];
    const linkText = order.filter((p) => paths[p]).map((p) => `${paths[p]} ${p}`).join(" · ");
    setText("f-links", linkText || (clusters.length ? "single machine or not measured" : "-"));
    setText("f-wait", waits ? `${fmt.num(waitMs / waits, 0)} ms` : "-");
    setText("f-relay", `${fmt.bytes(t.relay_bytes)} · ${fmt.num(t.links_active)} open`);
  }

  // --- clusters ------------------------------------------------------------------
  function renderClusters(clusters, nodes, waiting) {
    const newest = newestVersion(nodes);
    const byCluster = new Map();
    for (const n of nodes) {
      if (!n.cluster) continue;
      if (!byCluster.has(n.cluster)) byCluster.set(n.cluster, []);
      byCluster.get(n.cluster).push(n);
    }
    const models = new Map();
    for (const c of clusters) models.set(c.model_id, (models.get(c.model_id) || 0) + 1);
    const machines = clusters.reduce((a, c) => a + (c.machines || 0), 0);
    setText(
      "clusters-sum",
      clusters.length
        ? `${clusters.length} cluster${clusters.length === 1 ? "" : "s"} · ${machines} machines · ` +
            [...models.entries()].map(([id, n]) => `${splitModel((clusters.find((c) => c.model_id === id) || {}).model_name || id).name} ×${n}`).join(", ")
        : "",
    );
    const expand = clusters.length <= 4;
    const rows = [];
    for (const c of clusters) {
      const list = (byCluster.get(c.generation) || []).sort((a, b) => (a.role === "head" ? -1 : b.role === "head" ? 1 : (b.share_bytes || 0) - (a.share_bytes || 0)));
      const row = el("div", "crow");
      row.setAttribute("role", "row");
      const ok = c.state === "serving";
      const id = el("span", `cid ${ok ? "ok" : "warn"}`);
      id.append(el("i", "dot"), el("span", "", clusterLabel(c.generation)));
      id.title = STATE_TEXT[c.state] || c.state;
      const m = splitModel(c.model_name || c.model_id);
      const model = el("span", "cmodel");
      const q = el("span", "q", m.quant || "");
      q.append(el("span", `st ${ok ? "t-green" : ""}`, STATE_TEXT[c.state] || c.state));
      model.append(el("strong", "", m.name), q);
      const mem = el("span", "meter");
      const bar = el("span", "bar");
      const fill = el("i", "blue");
      fill.style.width = c.lent_bytes ? `${Math.min(100, (100 * c.footprint_bytes) / c.lent_bytes)}%` : "0";
      bar.append(fill);
      mem.append(el("span", "", `${fmt.gib(c.footprint_bytes)} / ${fmt.gib(c.lent_bytes)} GiB`), bar);
      mem.title = "Used: the model's footprint. Assigned: memory its machines lend.";
      const slots = el("span", "slots");
      const n = c.slots || 0;
      if (n <= 16) for (let i = 0; i < n; i++) slots.append(el("i", i < (c.requests_active || 0) ? "on" : ""));
      slots.append(el("span", "", `${c.requests_active || 0}/${n}`));
      slots.title = "Requests in progress / engine slots";
      const now = el("span", "cnum t-yellow", Number.isFinite(c.tokens_per_sec) ? fmt.rate(c.tokens_per_sec) : "-");
      now.append(el("small", "", " tok/s"));
      const per = el("span", "cnum", c.single_stream_tps ? fmt.rate(c.single_stream_tps) : "-");
      per.append(el("small", "", c.single_stream_tps ? " tok/s" : ""));
      per.title = "Generation speed of one request, as the head's engine measures it";
      const comp = el("span", "comp");
      const total = list.reduce((a, x) => a + (x.share_bytes || 0), 0);
      for (const x of list) {
        const seg = el("span", x.role === "head" ? "head" : "worker", `${x.role === "head" ? "H" : "W"} ${fmt.gib(x.share_bytes)}`);
        seg.style.flex = `${Math.max(1, x.share_bytes || 1)} 1 0`;
        seg.title = `${publicAlias(x.id)} · ${x.role} · ${HW_TEXT[x.accelerator] || x.accelerator} · ${fmt.gib(x.share_bytes)} GiB allocated`;
        comp.append(seg);
      }
      const missing = (c.machines || 0) - list.length;
      if (missing > 0) {
        const seg = el("span", "unknown", `+${missing}`);
        seg.style.flex = `${total ? (total / Math.max(1, list.length)) * missing : 1} 1 0`;
        seg.title = `${missing} machine${missing === 1 ? "" : "s"} not in the public node list`;
        comp.append(seg);
      }
      row.append(id, model, el("span", "cnum", String(c.machines || 0)), mem, slots, now, per, comp);
      rows.push(row);
      if (expand && list.length) {
        const mem2 = el("div", "members");
        for (const x of list) {
          const old = updatePending(x, newest);
          const card = el("div", `member ${x.role === "head" ? "head" : ""} ${old ? "old" : ""}`);
          const res = el("span", "mres");
          const link = x.link ? ` · ${x.link.path}${x.link.ms_per_wait ? ` ${fmt.num(x.link.ms_per_wait, 0)} ms/wait` : ""}` : "";
          res.append(el("b", "", `${fmt.gib(x.share_bytes)} GiB`), document.createTextNode(` of ${fmt.gib(sharedBytes(x))} lent · ${HW_TEXT[x.accelerator] || x.accelerator}${link}`));
          card.append(el("span", "mid", publicAlias(x.id)), el("span", "mrole", x.role === "head" ? "head · engine" : "worker · layers"), res);
          mem2.append(card);
        }
        rows.push(mem2);
      }
    }
    if (!clusters.length) rows.push(el("div", "no-clusters", waiting ? "No cluster yet: the network forms one as soon as the lent memory holds a full copy of a model." : "No cluster is running."));
    $("cluster-rows").replaceChildren(...rows);
    $("cluster-rows").classList.toggle("tall", clusters.length > 12);
    document.querySelector(".chead").classList.toggle("hidden", !clusters.length);

    const w = $("waiting");
    w.classList.toggle("hidden", !waiting || clusters.length > 0);
    if (waiting && !clusters.length) {
      const pct = waiting.footprint_bytes ? Math.min(100, (100 * waiting.lent_bytes) / waiting.footprint_bytes) : 0;
      const bar = el("span", "bar");
      const fill = el("i", "blue");
      fill.style.width = `${pct}%`;
      bar.append(fill);
      w.replaceChildren(
        el("span", "", `Next cluster: ${waiting.model_name} needs ${fmt.gib(waiting.footprint_bytes)} GiB on at least ${waiting.min_members} machines.`),
        bar,
        el("span", "muted", `${fmt.gib(waiting.lent_bytes)} GiB lent by ${waiting.nodes_lending} machine${waiting.nodes_lending === 1 ? "" : "s"} so far.`),
      );
    }
  }

  // --- nodes ------------------------------------------------------------------------
  let sortKey = "", sortDir = 1;
  for (const th of document.querySelectorAll("th[data-sort]")) {
    th.addEventListener("click", () => {
      const k = th.dataset.sort;
      if (sortKey === k) sortDir = -sortDir;
      else {
        sortKey = k;
        sortDir = ["ram", "shared", "alloc", "online", "version"].includes(k) ? -1 : 1;
      }
      for (const o of document.querySelectorAll("th[data-sort]")) o.removeAttribute("aria-sort");
      th.setAttribute("aria-sort", sortDir === 1 ? "ascending" : "descending");
      renderNodes();
    });
  }
  $("node-filter").addEventListener("input", () => renderNodes());
  $("node-status").addEventListener("change", () => renderNodes());

  function cell(text, cls) {
    return el("td", cls, text);
  }

  function renderNodes() {
    if (!view) return;
    const all = view.nodes || [];
    const clusters = view.clusters || [];
    const total = view.nodes_total || all.length;
    const newest = newestVersion(all);
    const tools = all.length > 12;
    $("node-tools").classList.toggle("hidden", !tools);
    const shown = sortNodes(tools ? filterNodes(all, $("node-filter").value, $("node-status").value, clusters) : all, sortKey, sortDir, clusters);
    const rows = shown.map((n) => {
      const st = nodeStatus(n, clusters);
      const tr = el("tr", `s-${st.group}`);
      const old = updatePending(n, newest);
      const ver = cell(shortVersion(n.version) || "-", old ? "id ver-old" : "id");
      if (old) {
        ver.title = `update pending: the network runs ${shortVersion(newest)}`;
        ver.append(el("span", "pending", "update"));
      }
      const status = el("td", "status");
      const s = el("span", "status");
      s.append(el("i", "dot"), document.createTextNode(st.text));
      status.append(s);
      const shared = sharedBytes(n);
      const sharedCell = cell(n.lending && shared ? fmt.gib(shared) + " GiB" : "-", "num");
      if (n.ram_budget_bytes) sharedCell.title = `${fmt.gib(n.budget_bytes)} GiB accelerator + ${fmt.gib(n.ram_budget_bytes)} GiB system RAM`;
      const link = n.link ? `${n.link.path}${n.link.ms_per_wait ? ` · ${fmt.num(n.link.ms_per_wait, 0)} ms` : ""}` : n.role === "head" ? "engine" : "-";
      tr.append(
        cell(publicAlias(n.id), "id"),
        cell(HW_TEXT[n.accelerator] || n.accelerator || "-"),
        cell(OS_TEXT[n.os] || n.os || "-"),
        cell(`${fmt.gib(n.ram_bytes)} GiB`, "num"),
        sharedCell,
        cell(n.share_bytes ? `${fmt.gib(n.share_bytes)} GiB` : "-", "num"),
        cell(n.cluster ? clusterLabel(n.cluster) : "-", "id"),
        cell(n.role || "-", n.role ? `role-${n.role}` : ""),
        cell(link),
        ver,
        cell(fmt.duration(n.online_secs), "num"),
        status,
      );
      return tr;
    });
    $("node-rows").replaceChildren(...rows);
    $("node-scroll").classList.toggle("tall", shown.length > 20);
    const listed = all.length < total ? `${fmt.num(all.length)} listed of ${fmt.num(total)} · cluster members first, then the largest lenders` : `${fmt.num(total)}`;
    setText("node-count", shown.length !== all.length ? `${fmt.num(shown.length)} shown · ${listed}` : listed);
    $("empty").classList.toggle("hidden", all.length > 0);
  }

  // --- history ------------------------------------------------------------------------
  let windowName = "6h";
  const charts = {};
  for (const f of document.querySelectorAll("[data-chart]")) {
    charts[f.dataset.chart] = { fig: f, svg: f.querySelector("svg"), hover: f.querySelector(".hover"), from: f.querySelector(".from"), data: null };
    f.querySelector("svg").addEventListener("mousemove", (e) => hoverChart(f.dataset.chart, e));
    f.querySelector("svg").addEventListener("mouseleave", () => hoverChart(f.dataset.chart, null));
  }

  /** Draw a chart: `series` of `{values, cls, kind: line|area|bars, base}`
   *  over buckets `ts`; `fmtv` formats a value for the axis and hover. */
  function drawChart(name, ts, series, opts) {
    const c = charts[name];
    const H = 132;
    const W = Math.max(100, c.svg.clientWidth || 300);
    c.svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    const n = ts.length;
    let peak = opts.fixedMax || 0;
    if (!opts.fixedMax) {
      for (const s of series) {
        s.values.forEach((v, i) => {
          if (Number.isFinite(v)) peak = Math.max(peak, v + (s.base ? s.base[i] : 0));
        });
      }
    }
    const max = opts.fixedMax || (opts.integer ? Math.max(4, Math.ceil(peak / 4) * 4) : niceMax(peak * 1.05));
    const kids = [];
    const g = svgEl("g", {});
    grid(g, W, H, max, opts.unit || "", 4);
    kids.push(g);
    const any = series.some((s) => s.values.some((v) => Number.isFinite(v) && v > 0));
    const step = n > 1 ? W / (n - 1) : W;
    const bw = n ? W / n : W;
    for (const s of series) {
      if (s.kind === "bars") {
        s.values.forEach((v, i) => {
          if (!v) return;
          const base = s.base ? s.base[i] : 0;
          kids.push(svgEl("rect", {
            x: (i * bw + bw * 0.12).toFixed(1),
            width: Math.max(0.8, bw * 0.76).toFixed(1),
            y: (H - ((base + v) / max) * H).toFixed(1),
            height: Math.max(0.8, (v / max) * H).toFixed(1),
            class: s.cls,
          }));
        });
      } else {
        const d = linePath(s.values, W, H, max);
        if (s.kind === "area") kids.push(svgEl("path", { d: areaFrom(d, H), class: `fill-${s.cls}` }));
        kids.push(svgEl("path", { d, class: s.cls }));
      }
    }
    if (!any && !opts.keepEmpty) {
      const t = svgEl("text", { class: "empty", x: W / 2, y: H / 2, "text-anchor": "middle" });
      t.textContent = "no activity in this window";
      kids.push(t);
    }
    const cursor = svgEl("line", { class: "cursor hidden", x1: 0, x2: 0, y1: 0, y2: H });
    kids.push(cursor);
    c.svg.replaceChildren(...kids);
    c.data = { ts, series, fmtv: opts.fmtv || ((v) => fmt.compact(v)), W, step, bw, bars: series.some((s) => s.kind === "bars"), cursor };
    c.from.textContent = ts.length ? (windowName === "1h" || windowName === "6h" ? fmt.clock(ts[0]) : windowName === "all" ? fmt.year(ts[0]) : fmt.dayTime(ts[0])) : "";
    c.hover.textContent = "";
  }

  function hoverChart(name, e) {
    const c = charts[name];
    const d = c.data;
    if (!d || !d.ts.length) return;
    if (!e) {
      c.hover.textContent = "";
      d.cursor.classList.add("hidden");
      return;
    }
    const r = c.svg.getBoundingClientRect();
    const x = ((e.clientX - r.left) / r.width) * d.W;
    const i = Math.max(0, Math.min(d.ts.length - 1, d.bars ? Math.floor(x / d.bw) : Math.round(x / d.step)));
    const cx = d.bars ? i * d.bw + d.bw / 2 : i * d.step;
    d.cursor.setAttribute("x1", cx);
    d.cursor.setAttribute("x2", cx);
    d.cursor.classList.remove("hidden");
    const vals = d.series.map((s) => s.values[i]).map((v) => (Number.isFinite(v) ? d.fmtv(v) : "-"));
    const when = windowName === "1h" || windowName === "6h" ? fmt.clock(d.ts[i]) : fmt.dayTime(d.ts[i]);
    c.hover.textContent = `${when} · ${vals.join(" / ")}`;
  }

  function renderHistory(h) {
    hist = h;
    const pts = h.points || [];
    const ts = pts.map((b) => b.t);
    const done = (b) => b.t + b.secs <= h.now;
    // Tokens per minute: the bucket still open has only part of its
    // tokens, left out instead of drawn as a drop.
    const perMin = (b, v) => (done(b) ? (v || 0) / Math.max(1, (b.secs || 60) / 60) : null);
    const seen = (b, v) => (b.observed_secs > 0 ? v : null);
    const types = pts.map(requestTypes);
    const served = pts.map((b) => b.head_requests || 0);
    drawChart("requests", ts, [
      { values: served, kind: "bars", cls: "yellow" },
      { values: types.map((t) => t.errors), base: served, kind: "bars", cls: "red" },
    ], { fmtv: (v) => fmt.num(v), integer: true });
    drawChart("out", ts, [{ values: pts.map((b) => perMin(b, b.tokens_out)), kind: "area", cls: "yellow" }], {});
    drawChart("in", ts, [{ values: pts.map((b) => perMin(b, b.tokens_in)), kind: "area", cls: "violet" }], {});
    drawChart("tps", ts, [
      { values: pts.map((b) => (b.tps_n ? b.tps_avg : null)), kind: "line", cls: "yellow" },
      { values: pts.map((b) => (b.tps_n ? b.tps_p50 : null)), kind: "line", cls: "yellow-dim" },
    ], { unit: "tok/s", fmtv: (v) => fmt.rate(v) });
    drawChart("up", ts, [
      { values: pts.map((b) => (b.observed_secs > 0 ? (100 * b.serving_secs) / b.observed_secs : null)), kind: "area", cls: "green" },
    ], { fixedMax: 100, unit: "%", fmtv: (v) => `${fmt.num(v, 1)}%`, keepEmpty: true });
    drawChart("nodes", ts, [
      { values: pts.map((b) => (Number.isFinite(b.online) && b.online > 0 ? seen(b, b.online) : null)), kind: "line", cls: "blue-dim" },
      { values: pts.map((b) => seen(b, b.lending)), kind: "line", cls: "blue" },
      { values: pts.map((b) => seen(b, b.members)), kind: "line", cls: "blue-light" },
    ], { fmtv: (v) => fmt.num(v), integer: true });
    drawChart("clusters", ts, [{ values: pts.map((b) => seen(b, b.clusters)), kind: "area", cls: "blue" }], { fmtv: (v) => fmt.num(v), integer: true });
    drawChart("mem", ts, [
      { values: pts.map((b) => (b.lent_bytes > 0 ? seen(b, b.lent_bytes / GIB) : null)), kind: "area", cls: "blue" },
    ], { unit: "GiB", fmtv: (v) => `${fmt.num(v, 1)} GiB` });

    // The window's totals: from the hub when it sends them, else summed
    // from the points (an older hub).
    const t = h.totals || sumPoints(pts);
    const errs = types.reduce((a, x) => a + x.errors, 0);
    // Requests the heads finished: the front door's and the members' own
    // endpoints, the same count as the all-time line below.
    setText("h-req", fmt.compact(t.head_requests));
    setText("h-in", fmt.compact(t.tokens_in));
    setText("h-out", fmt.compact(t.tokens_out));
    $("h-tps").replaceChildren(document.createTextNode(t.tps_n || t.avg_tps ? fmt.rate(t.avg_tps) : "-"), el("small", "", "tok/s"));
    setText("h-up", t.observed_secs ? `${fmt.num(t.uptime_pct, 1)}%` : "-");
    const failed = pts.reduce((a, b) => a + outcomeCount(b, ["5xx", "not_serving", "queue_full"]), 0);
    const rejected = pts.reduce((a, b) => a + outcomeCount(b, ["4xx"]), 0);
    $("h-err").className = failed ? "t-red" : "";
    $("h-err").replaceChildren(document.createTextNode(fmt.num(errs)), el("small", "", errs ? `${fmt.num(failed)} failed · ${fmt.num(rejected)} rejected` : ""));

    const a = h.totals_all || {};
    setText("a-since", a.since ? `· ${fmt.year(a.since)}` : "");
    setText("a-req", fmt.compact(a.head_requests));
    setText("a-in", fmt.compact(a.tokens_in));
    setText("a-out", fmt.compact(a.tokens_out));
    setText("a-up", a.observed_secs ? `${fmt.num(a.uptime_pct, 1)}%` : "-");

    const avail = availableWindows(h);
    for (const b of document.querySelectorAll("[data-window]")) {
      b.disabled = !avail.includes(b.dataset.window) && b.dataset.window !== windowName;
      b.title = b.disabled ? "Not enough history yet" : "";
    }
    renderServed();
  }

  function outcomeCount(b, outcomes) {
    let n = 0;
    for (const plan of Object.values(b.requests || {})) for (const o of outcomes) n += plan[o] || 0;
    return n;
  }

  function sumPoints(pts) {
    const t = { head_requests: 0, tokens_in: 0, tokens_out: 0, observed_secs: 0, serving_secs: 0, tps_n: 0, avg_tps: 0 };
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
        // An older hub knows only 6h, 24h and 7d.
        windowName = "6h";
        pressWindow();
        r = await fetch(`/pool/v1/history?window=6h`, { cache: "no-store" });
      }
      if (!r.ok) throw new Error(String(r.status));
      renderHistory(await r.json());
      setText("history-note", "");
    } catch {
      setText("history-note", "History unavailable; showing the last loaded.");
    }
  }
  function pressWindow() {
    for (const o of document.querySelectorAll("[data-window]")) o.setAttribute("aria-pressed", String(o.dataset.window === windowName));
  }
  for (const b of document.querySelectorAll("[data-window]")) {
    b.addEventListener("click", () => {
      if (b.disabled) return;
      windowName = b.dataset.window;
      pressWindow();
      loadHistory();
    });
  }
  loadHistory();
  setInterval(loadHistory, 60000);

  // Charts are drawn at their real pixel size: redraw when it changes.
  let resizeTimer = null;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (view) render(view);
      if (hist) renderHistory(hist);
    }, 120);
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
        // A frame we cannot draw leaves the last drawing in place.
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
        setText("state", "hub unreachable");
        $("state").className = "pill bad";
        setText("net-status-text", "hub unreachable");
        $("net-status").className = "net-status bad";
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
    mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending, SETTLE_SECS,
    publicAlias, clusterLabel, splitModel, nodeStatus, sortNodes, filterNodes, availableWindows, niceMax, timePath,
  };
} else {
  boot();
}

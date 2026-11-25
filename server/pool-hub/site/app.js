// Live dashboard.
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
// Node names come from strangers: everything is written with textContent.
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

// --- page --------------------------------------------------------------------

const GIB = 1024 ** 3;

const fmt = {
  num(n, digits = 0) {
    return Number(n || 0).toLocaleString("en-US", { maximumFractionDigits: digits, minimumFractionDigits: digits });
  },
  gib(bytes) {
    return fmt.num((bytes || 0) / GIB, 1);
  },
  compact(n) {
    n = Number(n || 0);
    if (n >= 1e9) return fmt.num(n / 1e9, 1) + "B";
    if (n >= 1e6) return fmt.num(n / 1e6, 1) + "M";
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
};

const STATE_TEXT = { serving: "serving", forming: "loading", draining: "draining", idle: "idle", waiting: "waiting for machines" };
const HW_TEXT = { apple: "Apple GPU", cuda: "GPU", cpu: "CPU" };
const PAUSE_TEXT = { on_battery: "paused: on battery", low_power: "paused: low power", memory_pressure: "paused: memory" };
const FEED_TEXT = { live: "", polling: "live updates paused; refreshing every 5 s", stale: "connection went quiet; reconnecting", reconnecting: "reconnecting", offline: "hub unreachable; showing the last data" };

function boot() {
  const $ = (id) => document.getElementById(id);
  const setText = (id, text) => {
    const el = $(id);
    if (el && el.textContent !== text) el.textContent = text;
  };
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  };
  let view = null;
  let feedStatus = "connecting";

  function render(s) {
    const t = s.traffic || {};
    const w = s.waiting;
    const state = w ? "waiting" : s.state || "idle";
    setText("model-name", s.model ? s.model.name : w ? w.model_name : "No model loaded");
    if (s.model) {
      const m = s.model;
      const active = m.params_active_b && m.params_active_b < m.params_total_b ? `, ${fmt.num(m.params_active_b)}B active` : "";
      setText("model-meta", `${fmt.num(m.params_total_b)}B parameters${active}. ${m.license}. Context ${fmt.compact(m.context)} tokens, ${m.parallel} parallel slots.`);
    } else if (w) {
      const machines = w.nodes_lending === 1 ? "1 machine" : `${w.nodes_lending} machines`;
      setText("model-meta", `Waiting for machines. This model needs ${fmt.gib(w.footprint_bytes)} GiB on at least ${w.min_members} machines; ${machines} lend ${fmt.gib(w.lent_bytes)} GiB now.`);
    } else {
      setText("model-meta", "Waiting for enough lent memory to hold a catalog model.");
    }
    const offline = feedStatus === "offline";
    $("state").className = "state " + (offline ? "offline" : state === "forming" ? "loading" : state);
    setText("state", offline ? "hub unreachable" : STATE_TEXT[state] || state);

    setText("tps", fmt.num(t.tokens_per_sec, 1));
    setText("capacity", fmt.num(t.capacity_tps, 0));
    setText("single", t.single_stream_tps ? `${fmt.num(t.single_stream_tps, 1)} tok/s per request` : "measured on first request");
    setText("rpm", fmt.num(t.requests_per_min, 1));
    setText("active", `${t.requests_active || 0} in progress`);
    setText("nodes", fmt.num(s.nodes_total || s.nodes_online));
    setText("lending", `${s.nodes_lending || 0} lending`);
    setText("lent", fmt.gib(s.lent_bytes));
    const nc = (s.clusters || []).length;
    setText("members", s.members ? `${s.members} machines in ${nc} cop${nc === 1 ? "y" : "ies"}` : "no copy running");
    setText("tokens", fmt.compact(t.tokens_total));
    setText("reqtotal", `${fmt.compact(t.requests_total)} requests since the hub started`);
    renderSpark(s.history || []);
    renderClusters(s.clusters || [], s.nodes || []);
    renderNodes(s.nodes || [], s.nodes_total);
    setText("note", [s._note, FEED_TEXT[feedStatus] || ""].filter(Boolean).join(" · "));
    if (s.hub) setText("hub", `hub ${s.hub.version}, protocol ${s.hub.protocol}, up ${fmt.duration(s.hub.uptime_secs)}`);
  }

  function renderSpark(history) {
    const pts = history.map((h) => h.tokens_per_sec || 0);
    setText("peak", pts.length ? `peak ${fmt.num(Math.max(0, ...pts), 1)} tok/s` : "");
    const line = pts.length > 1 ? linePath(pts, 600, 108, Math.max(1, ...pts)) : "";
    $("spark-line").setAttribute("d", line);
    $("spark-area").setAttribute("d", line ? `${line} L600,108 L0,108 Z` : "");
  }

  function renderClusters(clusters, nodes) {
    const newest = newestVersion(nodes);
    const byCluster = new Map();
    for (const n of nodes) {
      if (!n.cluster) continue;
      if (!byCluster.has(n.cluster)) byCluster.set(n.cluster, []);
      byCluster.get(n.cluster).push(n);
    }
    const cards = clusters.map((c) => {
      const card = el("article", "copy");
      const head = el("div", "copy-head");
      head.append(el("strong", "", c.model_name || c.model_id || "model"), el("span", `pill ${c.state === "serving" ? "ok" : "warn"}`, STATE_TEXT[c.state] || c.state));
      const meta = el("p", "muted", `copy ${c.generation} · ${c.machines} machines · ${fmt.gib(c.footprint_bytes)} of ${fmt.gib(c.lent_bytes)} GiB`);
      const stats = el("p", "copy-stats");
      stats.append(
        el("span", "", `${c.requests_active || 0}/${c.slots || 0} slots busy`),
        el("span", "", c.single_stream_tps ? `${fmt.num(c.single_stream_tps, 1)} tok/s per request` : "speed after first request"),
      );
      const members = el("div", "chips");
      const list = (byCluster.get(c.generation) || []).sort((a, b) => (a.role === "head" ? -1 : b.role === "head" ? 1 : 0));
      for (const n of list) {
        const link = n.link && n.link.ms_per_wait ? ` · ${fmt.num(n.link.ms_per_wait, 0)} ms/wait` : "";
        const ver = shortVersion(n.version);
        const old = updatePending(n, newest);
        const chip = el("span", `chip ${n.role === "head" ? "head" : ""} ${old ? "old" : ""}`.trim(), `${n.name || n.id} · ${n.role || "member"}${ver ? ` · ${ver}` : ""}${link}`);
        if (old) chip.title = `update pending: the pool runs ${shortVersion(newest)}`;
        members.append(chip);
      }
      if (!list.length) members.append(el("span", "chip", `head ${c.head}`));
      card.append(head, meta, stats, members);
      return card;
    });
    $("cluster-cards").replaceChildren(...cards);
    $("no-clusters").classList.toggle("hidden", clusters.length > 0);
  }

  function cell(text, cls) {
    return el("td", cls, text);
  }

  function renderNodes(nodes, total) {
    const newest = newestVersion(nodes);
    const rows = nodes.map((n) => {
      const tr = document.createElement("tr");
      const old = updatePending(n, newest);
      const ver = cell(shortVersion(n.version) || "-", old ? "id ver-old" : "id");
      if (old) {
        ver.title = `update pending: the pool runs ${shortVersion(newest)}`;
        ver.append(el("span", "pending", "update"));
      }
      tr.append(
        cell(n.id, "id"),
        cell(n.name || ""),
        cell(n.cluster ? String(n.cluster) : "-"),
        cell(`${HW_TEXT[n.accelerator] || n.accelerator}, ${fmt.gib(n.ram_bytes)} GiB, ${n.os}`),
        ver,
        cell(n.role || "standby", n.role === "head" ? "role-head" : ""),
        cell(n.share_bytes ? `${fmt.gib(n.share_bytes)} GiB` : "-"),
        cell(n.lending ? `${fmt.gib(n.budget_bytes)} GiB` : PAUSE_TEXT[n.paused] || "not lending"),
        cell(n.engine || "-", n.engine ? `engine-${n.engine}` : ""),
        cell(fmt.duration(n.online_secs)),
      );
      return tr;
    });
    $("node-rows").replaceChildren(...rows);
    $("node-scroll").classList.toggle("tall", nodes.length > 12);
    setText("node-count", total && total > nodes.length ? `showing ${nodes.length} of ${fmt.num(total)}` : "");
    $("empty").classList.toggle("hidden", nodes.length > 0);
  }

  // --- history --------------------------------------------------------------
  let windowName = "6h";
  const SVG = "http://www.w3.org/2000/svg";

  function chart(id, series, opts) {
    const svg = $(id);
    const W = 600, H = 120;
    const max = Math.max(1e-9, ...series.flatMap((s) => (s.stack ? [] : s.values.filter(Number.isFinite))), opts.stackMax || 0);
    const kids = [];
    for (const s of series) {
      if (s.bars) {
        const n = s.values.length;
        const bw = n ? W / n : W;
        s.values.forEach((v, i) => {
          if (!v) return;
          const base = s.base ? s.base[i] : 0;
          const r = document.createElementNS(SVG, "rect");
          r.setAttribute("x", (i * bw + bw * 0.1).toFixed(1));
          r.setAttribute("width", Math.max(0.5, bw * 0.8).toFixed(1));
          r.setAttribute("y", (H - ((base + v) / max) * H).toFixed(1));
          r.setAttribute("height", ((v / max) * H).toFixed(1));
          r.setAttribute("class", s.cls);
          kids.push(r);
        });
      } else {
        const p = document.createElementNS(SVG, "path");
        p.setAttribute("d", linePath(s.values, W, H, max));
        p.setAttribute("class", s.cls);
        kids.push(p);
      }
    }
    svg.replaceChildren(...kids);
    setText(`${id}-max`, opts.unit ? `max ${fmt.compact(max)} ${opts.unit}` : "");
  }

  function renderHistory(h) {
    const pts = h.points || [];
    const perMin = (b, v) => (v || 0) / Math.max(1, (b.secs || 60) / 60);
    // The minute still open has only part of its tokens: left out of the
    // per-minute rate instead of drawn as a drop.
    const done = (b) => b.t + b.secs <= h.now;
    chart("ch-tokens", [
      { values: pts.map((b) => (done(b) ? perMin(b, b.tokens_in) : null)), cls: "s1" },
      { values: pts.map((b) => (done(b) ? perMin(b, b.tokens_out) : null)), cls: "s2" },
    ], { unit: "tok/min" });
    const types = pts.map(requestTypes);
    const order = ["internal", "metered", "demo", "nodes", "errors"];
    const bases = types.map(() => 0);
    const stacks = order.map((k, idx) => {
      const values = types.map((t) => t[k]);
      const s = { values, base: bases.slice(), bars: true, stack: true, cls: `b${idx + 1}` };
      values.forEach((v, i) => (bases[i] += v));
      return s;
    });
    chart("ch-requests", stacks, { unit: "requests", stackMax: Math.max(0, ...bases) });
    const seen = (b, v) => (b.observed_secs > 0 ? v : null);
    chart("ch-tps", [
      { values: pts.map((b) => (b.tps_n ? b.tps_avg : null)), cls: "s1" },
      { values: pts.map((b) => (b.tps_n ? b.tps_p50 : null)), cls: "s3" },
    ], { unit: "tok/s" });
    chart("ch-machines", [
      { values: pts.map((b) => seen(b, b.lending)), cls: "s1" },
      { values: pts.map((b) => seen(b, b.members)), cls: "s2" },
      { values: pts.map((b) => seen(b, b.clusters)), cls: "s3" },
    ], { unit: "" });
    const span = pts.length ? [pts[0].t, h.now] : [h.now, h.now];
    const label = windowName === "7d" ? fmt.day : fmt.clock;
    for (const id of ["ch-tokens", "ch-requests", "ch-tps", "ch-machines"]) {
      setText(`${id}-from`, label(span[0]));
      setText(`${id}-to`, "now");
    }
    totals("t24", h.totals_24h);
    totals("tall", h.totals_all);
    setText("tall-since", h.totals_all && h.totals_all.since ? `since ${fmt.day(h.totals_all.since)}` : "");
  }

  function totals(prefix, t) {
    t = t || {};
    setText(`${prefix}-req`, fmt.compact(t.requests || t.head_requests));
    setText(`${prefix}-in`, fmt.compact(t.tokens_in));
    setText(`${prefix}-out`, fmt.compact(t.tokens_out));
    setText(`${prefix}-tps`, fmt.num(t.avg_tps, 1));
    setText(`${prefix}-up`, t.observed_secs ? `${fmt.num(t.uptime_pct, 1)}%` : "-");
  }

  let historyTimer = null;
  async function loadHistory() {
    try {
      const r = await fetch(`/pool/v1/history?window=${windowName}`, { cache: "no-store" });
      if (!r.ok) throw new Error(String(r.status));
      renderHistory(await r.json());
      setText("history-note", "");
    } catch {
      setText("history-note", "history unavailable; showing the last loaded");
    }
  }
  for (const b of document.querySelectorAll("[data-window]")) {
    b.addEventListener("click", () => {
      windowName = b.dataset.window;
      for (const o of document.querySelectorAll("[data-window]")) o.setAttribute("aria-pressed", String(o === b));
      loadHistory();
    });
  }
  loadHistory();
  historyTimer = setInterval(loadHistory, 60000);
  void historyTimer;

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
        $("state").className = "state offline";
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
  module.exports = { mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending, SETTLE_SECS };
} else {
  boot();
}

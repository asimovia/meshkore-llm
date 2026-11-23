// Live dashboard. Reads /pool/v1/events (server-sent events, one "stats"
// event every 2 s) and falls back to polling /pool/v1/stats.
// Node names come from strangers: everything is written with textContent.
"use strict";

const GIB = 1024 ** 3;
const $ = (id) => document.getElementById(id);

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
};

const STATE_TEXT = { serving: "serving", forming: "loading", idle: "idle", waiting: "waiting for machines" };
const HW_TEXT = { apple: "Apple GPU", cuda: "NVIDIA GPU", cpu: "CPU" };

function setText(id, text) {
  const el = $(id);
  if (el.textContent !== text) el.textContent = text;
}

function render(s) {
  const t = s.traffic || {};
  const w = s.waiting;
  const state = w ? "waiting" : s.state || "idle";

  setText("model-name", s.model ? s.model.name : w ? w.model_name : "No model loaded");
  if (s.model) {
    const m = s.model;
    const active = m.params_active_b && m.params_active_b < m.params_total_b ? `, ${fmt.num(m.params_active_b)}B active` : "";
    setText("model-meta", `${fmt.num(m.params_total_b)}B parameters${active}. ${m.license}. Context ${fmt.compact(m.context)} tokens, ${m.parallel} parallel slots. Generation ${s.generation}.`);
  } else if (w) {
    const machines = w.nodes_lending === 1 ? "1 machine" : `${w.nodes_lending} machines`;
    setText("model-meta", `Waiting for machines. This model needs ${fmt.gib(w.footprint_bytes)} GiB on at least ${w.min_members} machines; ${machines} lend ${fmt.gib(w.lent_bytes)} GiB now.`);
  } else {
    setText("model-meta", "Waiting for enough lent memory to hold a catalog model.");
  }
  const badge = $("state");
  badge.className = "state " + (state === "forming" ? "loading" : state);
  setText("state", STATE_TEXT[state] || state);

  setText("tps", fmt.num(t.tokens_per_sec, 1));
  setText("capacity", fmt.num(t.capacity_tps, 0));
  setText("single", t.single_stream_tps ? `${fmt.num(t.single_stream_tps, 1)} tok/s per request` : "measured on first request");
  setText("rpm", fmt.num(t.requests_per_min, 1));
  setText("active", `${t.requests_active || 0} in progress`);
  setText("nodes", fmt.num(s.nodes_online));
  setText("lending", `${s.nodes_lending || 0} lending`);
  setText("lent", fmt.gib(s.lent_bytes));
  const nc = (s.clusters || []).length;
  setText("members", s.members ? `${s.members} machines in ${nc} cluster${nc === 1 ? "" : "s"}` : "no cluster running");
  setText("tokens", fmt.compact(t.tokens_total));
  setText("reqtotal", `${fmt.compact(t.requests_total)} requests this generation`);

  renderChart(s.history || []);
  renderClusters(s.clusters || []);
  renderNodes(s.nodes || []);

  if (s.hub) setText("hub", `hub ${s.hub.version}, protocol ${s.hub.protocol}, up ${fmt.duration(s.hub.uptime_secs)}`);
}

function renderChart(history) {
  const W = 600, H = 120, pad = 6;
  const pts = history.map((h) => h.tokens_per_sec || 0);
  const peak = Math.max(1, ...pts);
  setText("peak", pts.length ? `peak ${fmt.num(Math.max(0, ...pts), 1)} tok/s` : "");
  if (pts.length < 2) {
    $("spark-line").setAttribute("d", "");
    $("spark-area").setAttribute("d", "");
    return;
  }
  const step = W / (pts.length - 1);
  const xy = pts.map((v, i) => [i * step, H - pad - (v / peak) * (H - pad * 2)]);
  const line = xy.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  $("spark-line").setAttribute("d", line);
  $("spark-area").setAttribute("d", `${line} L${W},${H} L0,${H} Z`);
}

function cell(text, cls) {
  const td = document.createElement("td");
  td.textContent = text;
  if (cls) td.className = cls;
  return td;
}

function renderClusters(clusters) {
  const body = $("cluster-rows");
  const rows = clusters.map((c) => {
    const tr = document.createElement("tr");
    tr.append(
      cell(String(c.generation), "id"),
      cell(c.model_name),
      cell(STATE_TEXT[c.state] || c.state, `engine-${c.state === "serving" ? "ready" : "starting"}`),
      cell(String(c.machines)),
      cell(`${fmt.gib(c.footprint_bytes)} of ${fmt.gib(c.lent_bytes)} GiB`),
      cell(`${c.requests_active} / ${c.slots}`),
      cell(c.single_stream_tps ? `${fmt.num(c.single_stream_tps, 1)} tok/s` : "-"),
      cell(c.head, "id"),
    );
    return tr;
  });
  body.replaceChildren(...rows);
  $("no-clusters").classList.toggle("hidden", clusters.length > 0);
}

// Why a node is not lending, when its power source paused it (POOL25).
const PAUSE_TEXT = { on_battery: "paused: on battery", low_power: "paused: low power" };

function renderNodes(nodes) {
  const body = $("node-rows");
  const rows = nodes.map((n) => {
    const tr = document.createElement("tr");
    tr.append(
      cell(n.id, "id"),
      cell(n.name || ""),
      cell(n.cluster ? String(n.cluster) : "-"),
      cell(`${HW_TEXT[n.accelerator] || n.accelerator}, ${fmt.gib(n.ram_bytes)} GiB, ${n.os}`),
      cell(n.role || "standby", n.role === "head" ? "role-head" : ""),
      cell(n.share_bytes ? `${fmt.gib(n.share_bytes)} GiB` : "-"),
      cell(n.lending ? `${fmt.gib(n.budget_bytes)} GiB` : PAUSE_TEXT[n.paused] || "paused"),
      cell(n.engine || "-", n.engine ? `engine-${n.engine}` : ""),
      cell(fmt.duration(n.online_secs)),
    );
    return tr;
  });
  body.replaceChildren(...rows);
  $("empty").classList.toggle("hidden", nodes.length > 0);
}

function offline() {
  const badge = $("state");
  badge.className = "state offline";
  setText("state", "hub unreachable");
}

let pollTimer = null;

async function poll() {
  try {
    const r = await fetch("/pool/v1/stats", { cache: "no-store" });
    if (!r.ok) throw new Error(r.status);
    render(await r.json());
  } catch {
    offline();
  }
}

function startPolling() {
  if (pollTimer) return;
  poll();
  pollTimer = setInterval(poll, 5000);
}

function connect() {
  if (!("EventSource" in window)) return startPolling();
  const es = new EventSource("/pool/v1/events");
  es.addEventListener("stats", (e) => {
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    try {
      render(JSON.parse(e.data));
    } catch {
      /* a malformed frame is skipped; the next one arrives in 2 s */
    }
  });
  // EventSource reconnects by itself; poll meanwhile so the page stays live.
  es.onerror = () => startPolling();
}

connect();

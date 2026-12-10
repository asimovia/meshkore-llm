// node --test server/pool-hub/site/test/
// The dashboard's logic without a browser: frame merging and the feed's
// watchdog, driven by a fake clock, fake timers and a fake EventSource.
"use strict";
const test = require("node:test");
const assert = require("node:assert");
// The page loads i18n.js first; here T is the English identity with placeholders.
globalThis.T ??= (s, v) => { let o = s; if (v) for (const k in v) o = o.split("{" + k + "}").join(String(v[k])); return o; };
const {
  mergeFrame, createFeed, linePath, requestTypes, shortVersion, compareVersions, newestVersion, updatePending,
  publicAlias, clusterLabel, splitModel, nodeStatus, sortNodes, filterNodes, availableWindows, niceMax, timePath,
  heroSentence, heroParts, quantNote, qualityFor, contribution, windowDelta,
} = require("../app.js");

const frame = (uptime, nodes, extra = {}) =>
  Object.assign({ hub: { uptime_secs: uptime }, nodes: Array.from({ length: nodes }, (_, i) => ({ id: "n" + i })), clusters: nodes ? [{ generation: 1 }] : [], nodes_online: nodes }, extra);

test("a frame without lists keeps the last ones (never blank)", () => {
  const a = mergeFrame(null, frame(500, 3));
  const b = mergeFrame(a, { hub: { uptime_secs: 502 }, state: "serving" });
  assert.strictEqual(b.nodes.length, 3);
  assert.strictEqual(b.clusters.length, 1);
  assert.match(b._note, /partial/);
  assert.strictEqual(mergeFrame(b, "garbage"), b, "garbage keeps the view");
  assert.strictEqual(mergeFrame(b, null), b);
});

test("a restarted hub's near-empty frames do not blank the page; real changes do show", () => {
  let v = mergeFrame(null, frame(3600, 3));
  v = mergeFrame(v, frame(2, 0)); // restart: uptime went back
  assert.strictEqual(v.nodes.length, 3, "kept while machines reconnect");
  assert.strictEqual(v.nodes_online, 3);
  assert.match(v._note, /restarted/);
  v = mergeFrame(v, frame(20, 1));
  assert.strictEqual(v.nodes.length, 3, "still settling");
  v = mergeFrame(v, frame(40, 3));
  assert.strictEqual(v._note, "", "back to full");
  // Negative control: on a hub that did not restart, a machine leaving shows.
  v = mergeFrame(v, frame(600, 2));
  assert.strictEqual(v.nodes.length, 2);
  // And a page opened fresh believes what it gets.
  assert.strictEqual(mergeFrame(null, frame(5, 0)).nodes.length, 0);
});

test("the capped feed keeps its total", () => {
  const v = mergeFrame(null, frame(100, 50, { nodes_total: 120 }));
  assert.strictEqual(v.nodes_total, 120);
  assert.strictEqual(mergeFrame(null, frame(100, 4)).nodes_total, 4);
});

function harness() {
  let now = 0;
  const timers = [];
  const sources = [];
  const statuses = [];
  const frames = [];
  let polls = 0;
  class FakeES {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      this.listeners = {};
      sources.push(this);
    }
    addEventListener(t, f) {
      this.listeners[t] = f;
    }
    close() {
      this.readyState = 2;
      this.closed = true;
    }
    emit(data) {
      this.listeners.stats({ data: JSON.stringify(data) });
    }
  }
  const env = {
    url: "/e",
    pollUrl: "/s",
    EventSource: FakeES,
    fetch: async () => {
      polls++;
      return { ok: true, json: async () => ({ polled: true }) };
    },
    now: () => now,
    random: () => 0,
    setTimeout: (f, ms) => timers.push({ at: now + ms, f, once: true }),
    setInterval: (f, ms) => {
      const t = { at: now + ms, f, every: ms };
      timers.push(t);
      return t;
    },
    clearInterval: (t) => {
      t.dead = true;
    },
    onFrame: (d) => frames.push(d),
    onStatus: (s) => statuses.push(s),
  };
  const advance = async (ms) => {
    const end = now + ms;
    for (;;) {
      const due = timers.filter((t) => !t.dead && t.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      now = due.at;
      if (due.once) due.dead = true;
      else due.at += due.every;
      due.f();
      await Promise.resolve();
    }
    now = end;
  };
  return { env, sources, statuses, frames, advance, polls: () => polls };
}

test("watchdog: a quiet stream is replaced, with polling meanwhile", async () => {
  const h = harness();
  const feed = createFeed(h.env);
  feed.start();
  h.sources[0].emit({ a: 1 });
  await h.advance(8000);
  assert.strictEqual(h.sources.length, 1, "8 s of quiet is not yet stale");
  assert.ok(!h.sources[0].closed);
  await h.advance(4000);
  assert.ok(h.sources[0].closed, "stale after 10 s: closed");
  assert.ok(h.statuses.includes("stale"));
  assert.ok(h.polls() >= 1, "polls while reconnecting");
  await h.advance(1000);
  assert.strictEqual(h.sources.length, 2, "reconnected after the backoff");
  h.sources[1].emit({ b: 2 });
  assert.strictEqual(h.statuses.at(-1), "live");
  assert.strictEqual(feed._state().polling, false, "polling stops once live");
});

test("watchdog: a live stream is left alone (negative control)", async () => {
  const h = harness();
  createFeed(h.env).start();
  for (let i = 0; i < 30; i++) {
    h.sources[0].emit({ i });
    await h.advance(2000);
  }
  assert.strictEqual(h.sources.length, 1);
  assert.ok(!h.sources[0].closed);
  assert.strictEqual(h.polls(), 0);
});

test("an EventSource closed for good (HTTP 502) is reopened with backoff", async () => {
  const h = harness();
  createFeed(h.env).start();
  for (let attempt = 0; attempt < 3; attempt++) {
    const es = h.sources.at(-1);
    es.readyState = 2;
    es.onerror();
    await h.advance(1000 * 2 ** attempt);
  }
  assert.strictEqual(h.sources.length, 4, "reopened after 1, 2 and 4 s");
  h.sources.at(-1).emit({ ok: 1 });
  assert.strictEqual(h.statuses.at(-1), "live");
});

test("charts helpers", () => {
  assert.strictEqual(linePath([], 600, 100, 1), "");
  assert.strictEqual(linePath([0, 10], 600, 100, 10), "M0.0,100.0 L600.0,0.0");
  assert.strictEqual(linePath([5, null, 5], 600, 100, 10), "M0.0,50.0 M600.0,50.0", "a gap, not a drop");
  const t = requestTypes({ requests: { internal: { ok: 3, "5xx": 1 }, demo: { ok: 1, queue_full: 2 } }, head_requests: 9 });
  assert.deepStrictEqual(t, { internal: 3, metered: 0, demo: 1, nodes: 5, errors: 3 });
});

test("versions: short form, newest, update pending", () => {
  assert.strictEqual(shortVersion("0.1.22"), "0.1.22");
  assert.strictEqual(shortVersion("0.1.22+93c3e00"), "0.1.22+93c3e00");
  assert.strictEqual(shortVersion("0.1.22+93c3e00abcdef.dirty"), "0.1.22+93c3e00*");
  assert.strictEqual(shortVersion(""), "");
  assert.strictEqual(shortVersion(undefined), "");
  assert.strictEqual(compareVersions("0.1.9", "0.1.10"), -1, "numeric, not text");
  assert.strictEqual(compareVersions("0.1.22+abc", "0.1.22"), 0, "build metadata ignored");
  const nodes = [{ version: "0.1.0" }, { version: "0.1.22+93c3e00" }, { version: "0.1.21" }, { version: null }];
  const newest = newestVersion(nodes);
  assert.strictEqual(compareVersions(newest, "0.1.22"), 0);
  assert.deepStrictEqual(nodes.map((n) => updatePending(n, newest)), [true, false, true, false]);
  // Negative control: a pool all on one release flags nobody.
  const same = [{ version: "0.1.22" }, { version: "0.1.22+abc" }];
  assert.ok(same.every((n) => !updatePending(n, newestVersion(same))));
});

test("privacy: a node shows by its key's alias, never by the name it sent", () => {
  assert.strictEqual(publicAlias("AB12CD34EF56"), "node-ab12cd");
  assert.strictEqual(publicAlias(undefined), "node-?");
  // Negative control: the host name an older hub sends is not what shows.
  const n = { id: "ab12cd34ef56", name: "DESKTOP-EXAMPLE1" };
  assert.ok(!publicAlias(n.id).includes("DESKTOP"));
  const hay = filterNodes([n], "desktop", "", []);
  assert.strictEqual(hay.length, 0, "the host name is not even searchable");
});

test("cluster labels and model names", () => {
  assert.strictEqual(clusterLabel(28392536), "C-GWJTK");
  assert.strictEqual(clusterLabel(null), "-");
  assert.deepStrictEqual(splitModel("Qwen3.6 35B-A3B (Q6_K)"), { name: "Qwen3.6 35B-A3B", quant: "Q6_K" });
  assert.deepStrictEqual(splitModel("plain"), { name: "plain", quant: "" });
});

test("node states: active, standby, unavailable, error", () => {
  const clusters = [{ generation: 1, state: "serving" }, { generation: 2, state: "forming" }];
  const st = (n) => nodeStatus(n, clusters).group;
  assert.strictEqual(st({ cluster: 1, engine: "ready", lending: true }), "active");
  assert.strictEqual(st({ cluster: 2, engine: "starting", lending: true }), "standby");
  assert.strictEqual(st({ cluster: 1, engine: "failed", lending: true }), "error");
  assert.strictEqual(st({ lending: true }), "standby");
  assert.strictEqual(st({ lending: false, paused: "on_battery" }), "unavailable");
  assert.strictEqual(st({ lending: false }), "unavailable");
});

test("nodes sort and filter", () => {
  const nodes = [
    { id: "aaa111", ram_bytes: 8, accelerator: "cpu", os: "linux", lending: true },
    { id: "bbb222", ram_bytes: 48, accelerator: "apple", os: "macos", lending: true, cluster: 1, role: "head", engine: "ready" },
    { id: "ccc333", ram_bytes: 32, accelerator: "cuda", os: "windows", lending: false },
  ];
  const cl = [{ generation: 1, state: "serving" }];
  assert.deepStrictEqual(sortNodes(nodes, "ram", -1, cl).map((n) => n.id), ["bbb222", "ccc333", "aaa111"]);
  assert.deepStrictEqual(sortNodes(nodes, "status", 1, cl).map((n) => n.id), ["bbb222", "aaa111", "ccc333"]);
  assert.deepStrictEqual(sortNodes(nodes, "", 1, cl), nodes, "no key keeps the hub's order");
  assert.deepStrictEqual(filterNodes(nodes, "nvidia", "", cl).map((n) => n.id), ["ccc333"]);
  assert.deepStrictEqual(filterNodes(nodes, "", "active", cl).map((n) => n.id), ["bbb222"]);
});

test("history windows and axes", () => {
  assert.deepStrictEqual(availableWindows({ available: ["1h", "6h", "24h"] }), ["1h", "6h", "24h"]);
  assert.deepStrictEqual(availableWindows({}), ["6h", "24h", "7d"], "an older hub");
  assert.deepStrictEqual(availableWindows({ available: [] }), ["1h", "6h"]);
  assert.strictEqual(niceMax(0), 1);
  assert.strictEqual(niceMax(7.3), 8);
  assert.strictEqual(niceMax(180), 200);
  assert.strictEqual(niceMax(2.1), 4);
  assert.strictEqual(niceMax(100), 100);
});

test("the live line follows time and breaks over gaps", () => {
  const pts = [{ t: 0, v: 1 }, { t: 5, v: 2 }, { t: 100, v: 2 }];
  const d = timePath(pts, 0, 100, 100, 10, 2, 30);
  assert.strictEqual((d.match(/M/g) || []).length, 2, "a 95 s gap starts a new run");
  assert.ok(d.startsWith("M0.0,5.0 L5.0,0.0"));
  assert.strictEqual(timePath([], 0, 1, 1, 1, 1, 1), "");
});

test("the hero sentence says what the network is doing, from the data", () => {
  const serving = {
    nodes_total: 3,
    traffic: { single_stream_tps: 3.42 },
    clusters: [{ state: "serving", machines: 2, model_name: "Qwen3.6 35B-A3B (Q6_K)", single_stream_tps: 3.42 }],
  };
  assert.strictEqual(heroSentence(serving), "The clusters currently run Qwen3.6 35B-A3B · 2 machines hold it between them, answering at 3.4 tok/s per request.");
  const two = { clusters: [serving.clusters[0], { ...serving.clusters[0], machines: 3 }], traffic: {} };
  assert.match(heroSentence(two), /^The clusters currently run Qwen3.6 35B-A3B · 5 machines hold it between them in 2 clusters, answering at 3\.4 tok\/s per request\.$/);
  const waiting = { clusters: [], waiting: { nodes_lending: 1, lent_bytes: 48 * 2 ** 30, model_name: "Big (Q4_K_M)", footprint_bytes: 120 * 2 ** 30, min_members: 2 } };
  assert.strictEqual(heroSentence(waiting), "1 machine lending 48.0 GiB. Big needs 120 GiB on at least 2 machines.");
  assert.strictEqual(heroSentence({ clusters: [], nodes_total: 0 }), "No machine is connected yet.");
  // Negative control: a host name in the feed never reaches the sentence.
  assert.ok(!heroSentence({ ...serving, nodes: [{ name: "DESKTOP-X" }] }).includes("DESKTOP"));
});

test("quantization notes, published quality, contribution, deltas", () => {
  assert.match(quantNote("Q6_K"), /^6-bit/);
  assert.match(quantNote("IQ3_XXS"), /^3-bit/);
  assert.strictEqual(quantNote("weird"), "");
  assert.strictEqual(qualityFor("qwen3.6-35b-a3b-q6").matched, 24);
  assert.strictEqual(qualityFor("qwen3.8-flash-next-iq3"), null, "no check published for another model");
  const g = 2 ** 30;
  assert.strictEqual(contribution({ credits: { earned: 750 } }), 750, "the ledger's credits");
  assert.strictEqual(contribution({ lending: true, budget_bytes: 10 * g, online_secs: 7200 }), 0, "no ledger entry, no contribution: nothing estimated in the browser");
  assert.strictEqual(windowDelta([null, 2, 3, null, 5]), 3);
  assert.strictEqual(windowDelta([4]), 0);
  const nodes = [
    { id: "a", credits: { earned: 10 } },
    { id: "b", credits: { earned: 80 } },
  ];
  assert.deepStrictEqual(sortNodes(nodes, "contrib", -1, []).map((n) => n.id), ["b", "a"], "a leaderboard by contribution");
});

test("the hero's key words are the model and the speed, nothing else", () => {
  const s = { traffic: {}, clusters: [{ state: "serving", machines: 2, model_name: "Qwen3.6 35B-A3B (Q6_K)", single_stream_tps: 3.8 }] };
  const kws = heroParts(s).filter((p) => p.kw).map((p) => p.text);
  assert.deepStrictEqual(kws, ["Qwen3.6 35B-A3B", "3.8 tok/s"]);
  // Negative control: with nothing to say about a model or a speed, no key word.
  assert.deepStrictEqual(heroParts({ clusters: [], nodes_total: 0 }).filter((p) => p.kw), []);
});

test("update line: how a node keeps current and when it last checked", () => {
  const { updateLine } = require("../app.js");
  assert.equal(updateLine({ version: "0.1.23" }), null, "nodes before 0.1.24 report nothing");
  assert.equal(
    updateLine({ update: { mode: "app", checked_secs_ago: 240, state: "up_to_date" } }),
    "self-updates (app) · checked 4 min ago · up to date",
  );
  assert.equal(
    updateLine({ update: { mode: "source", checked_secs_ago: 7200, state: "" } }),
    "source build, updated by hand · checked 2 h ago",
  );
});

test("page states: serving, loading, idle", () => {
  const { pageState } = require("../app.js");
  assert.strictEqual(pageState({ clusters: [{ state: "serving" }, { state: "forming" }] }), "serving");
  assert.strictEqual(pageState({ clusters: [{ state: "forming" }] }), "loading");
  assert.strictEqual(pageState({ clusters: [], waiting: {} }), "idle");
  assert.strictEqual(pageState(null), "idle");
});

test("load progress adds what each member reports; ready members count as done", () => {
  const { loadProgress } = require("../app.js");
  const g = 2 ** 30;
  const s = {
    clusters: [{ generation: 7, state: "forming" }, { generation: 9, state: "serving" }],
    nodes: [
      { id: "a", cluster: 7, engine: "downloading", download: { done_bytes: 10 * g, total_bytes: 40 * g }, share_bytes: 40 * g },
      { id: "b", cluster: 7, engine: "ready", share_bytes: 14 * g },
      { id: "c", cluster: 9, engine: "ready", share_bytes: 30 * g },
      { id: "d", engine: null },
    ],
  };
  const p = loadProgress(s);
  assert.deepStrictEqual(p.rows.map((r) => [r.id, r.phase]), [["a", "downloading"], ["b", "ready"]], "only members of a forming copy");
  assert.strictEqual(p.done, 10 * g, "bytes only from what downloads");
  assert.strictEqual(p.total, 40 * g, "a ready member's share is not added to file sizes");
  assert.strictEqual(p.ready, 1);
  // Negative control: an older hub without byte counts reports no total.
  assert.strictEqual(loadProgress({ clusters: [{ generation: 7, state: "forming" }], nodes: [{ id: "a", cluster: 7, engine: "downloading" }] }).total, null);
});

test("'no cluster serving' while nothing served is expected, not a failure", () => {
  const { errorSplit } = require("../app.js");
  const loading = { clusters: 0, observed_secs: 60, serving_secs: 0, requests: { demo: { not_serving: 34 } } };
  const serving = { clusters: 1, observed_secs: 60, serving_secs: 60, requests: { internal: { not_serving: 2, "5xx": 1, "4xx": 3 } } };
  const e = errorSplit([loading, serving]);
  assert.strictEqual(e.expected, 34);
  assert.strictEqual(e.failed, 3, "5xx plus not_serving while a copy was serving");
  assert.strictEqual(e.rejected, 3);
});

test("download text: percent and bytes while a node fetches the model", () => {
  const { downloadText } = require("../app.js");
  assert.equal(downloadText(undefined), "downloading model");
  assert.equal(downloadText({ done_bytes: 30e9, total_bytes: 83.6e9 }), "downloading model 35% (30.0 of 83.6 GB)");
  assert.equal(downloadText({ done_bytes: 0, total_bytes: 0 }), "downloading model");
});

test("disk text: what the owner has to free", () => {
  const { diskText } = require("../app.js");
  assert.equal(diskText(undefined), null);
  assert.equal(diskText({ needs_free_bytes: 86e9, free_bytes: 7.2e9, volume: "C:" }), "needs 86.0 GB free on C:, 7.2 GB free now");
  assert.equal(diskText({ needs_free_bytes: 86e9, volume: "/" }), "needs 86.0 GB free on /");
});

test("hardware and system read what the node reports, else the kind", () => {
  const { hardwareText, systemText } = require("../app.js");
  assert.strictEqual(hardwareText({ accelerator: "cuda", caps: { gpu: "NVIDIA GeForce RTX 4060" } }), "NVIDIA GeForce RTX 4060");
  assert.strictEqual(hardwareText({ accelerator: "apple" }), "Apple silicon", "an older node: the kind only");
  assert.strictEqual(systemText({ os: "windows", caps: { os_version: "Windows 11 (26100)" } }), "Windows 11 (26100)");
  assert.strictEqual(systemText({ os: "macos" }), "macOS");
});

test("disk text over the link is information, not a fault", () => {
  const { diskText, nodeStatus } = require("../app.js");
  const d = { needs_free_bytes: 87.4e9, free_bytes: 10e9, volume: "C:", over_link: true };
  assert.match(diskText(d), /^serving its share over the link; 87.4 GB free on C: would let it keep the full model/);
  const clusters = [{ generation: 1, state: "serving" }];
  assert.equal(nodeStatus({ cluster: 1, engine: "ready", disk_short: d }, clusters).group, "active");
  // Negative control: a node that cannot serve without the disk is a fault.
  assert.equal(nodeStatus({ cluster: 1, engine: "ready", disk_short: { ...d, over_link: false } }, clusters).group, "error");
});

test("session ends: drops apart from normal leaves, none invented", () => {
  const { sessionEnds } = require("../app.js");
  // An older hub publishes nothing: the block hides rather than show zeros.
  assert.equal(sessionEnds({}), null);
  assert.deepEqual(sessionEnds({ session_ends: {} }), { rows: [], drops: 0, total: 0 });
  const e = sessionEnds({ session_ends: { "closed by node": 5, silent: 2, "socket closed": 1, "read error": 0 } });
  assert.equal(e.drops, 3);
  assert.equal(e.total, 8);
  assert.deepEqual(e.rows.map((r) => r.cause), ["silent", "socket closed", "closed by node"]);
  // Negative control: a normal leave is never counted as a drop.
  assert.equal(sessionEnds({ session_ends: { "closed by node": 4 } }).drops, 0);
});

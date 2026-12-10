// Contributors section of the monitor: who is in, the pool in one box, and
// the rankings. Reads GET /pool/v1/contributors every 15 s. Every string
// that comes from the API is set with textContent; nothing is parsed as
// markup. When the endpoint fails the last data stays, with a small note.
(function () {
"use strict";

const REFRESH_MS = 15000;
const STRIP_LIMIT = 23; // people shown before "Show everyone"
const BOARD_SHORT = 5;
const BOARD_LONG = 15;

// --- pure helpers (tested in test/people.test.js) -----------------------------

/** 1234 -> "1,234"; 20810799 -> "20.8M"; 3523977304 -> "3.52B". */
function fmtCompact(v) {
  const n = Number(v);
  if (!Number.isFinite(n)) return "–";
  const a = Math.abs(n);
  if (a < 10000) return Math.round(n).toLocaleString("en-US");
  const units = [[1e12, "T"], [1e9, "B"], [1e6, "M"], [1e3, "K"]];
  for (const [size, unit] of units) {
    if (a >= size) {
      const x = n / size;
      const digits = Math.abs(x) >= 100 ? 0 : Math.abs(x) >= 10 ? 1 : 2;
      return x.toFixed(digits).replace(/\.0+$|(\.\d*[1-9])0+$/, "$1") + unit;
    }
  }
  return String(Math.round(n));
}

/** Bytes as decimal gigabytes: 81278480998 -> "81"; 3400000000 -> "3.4". */
function fmtGB(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return "0";
  const gb = n / 1e9;
  return gb >= 10 ? String(Math.round(gb)) : gb.toFixed(1).replace(/\.0$/, "");
}

/** Seconds as a length of time a person reads: "45 min", "4 h 12 min", "2 d 15 h". */
function fmtDuration(secs) {
  const s = Math.max(0, Math.round(Number(secs) || 0));
  if (s < 60) return s ? T("under a minute") : T("{m} min", { m: 0 });
  const m = Math.floor(s / 60);
  if (m < 60) return T("{m} min", { m: m });
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? T("{h} h {m} min", { h: h, m: m % 60 }) : T("{h} h", { h: h });
  const d = Math.floor(h / 24);
  return h % 24 ? T("{d} d {h} h", { d: d, h: h % 24 }) : T("{d} d", { d: d });
}

function fmtSpeed(tps) {
  const n = Number(tps);
  if (tps == null || !Number.isFinite(n) || n <= 0) return "–";
  return n >= 100 ? String(Math.round(n)) : n.toFixed(1);
}

/** "Qwen3.6 35B-A3B (Q8_0)" -> "Qwen3.6 35B": the name without build details. */
function shortModel(name) {
  if (typeof name !== "string") return "";
  return name.replace(/\s*\([^)]*\)/g, "").replace(/-A\d+(\.\d+)?B\b/i, "").trim();
}

/** The pool in one human sentence, with the colour of its state. */
function poolSummary(pool) {
  const p = pool || {};
  const online = Number(p.nodes_online) || 0;
  const lending = Number(p.nodes_lending) || online;
  const model = shortModel(p.model_name);
  const waiting = shortModel(p.waiting_model_name);
  if (p.state === "serving") {
    const n = Math.max(lending, 1);
    const m = model || T("the model");
    return { cls: "ok", label: T("Serving"), line: n === 1 ? T("1 machine is running {model} right now.", { model: m }) : T("{n} machines are running {model} right now.", { n: n, model: m }) };
  }
  if (p.state === "loading") {
    const n = Math.max(lending, 1);
    const m = model || waiting || T("the model");
    return { cls: "warn", label: T("Loading"), line: n === 1 ? T("1 machine is loading {model}. Answers start in a moment.", { model: m }) : T("{n} machines are loading {model}. Answers start in a moment.", { n: n, model: m }) };
  }
  if (!online) return { cls: "idle", label: T("Waiting"), line: T("No machine is online right now. The pool starts again as soon as people join.") };
  const w = waiting || T("a model");
  return {
    cls: "idle",
    label: T("Waiting"),
    line: online === 1 ? T("1 machine is online, waiting for more memory to run {model}.", { model: w }) : T("{n} machines are online, waiting for more memory to run {model}.", { n: online, model: w }),
  };
}

const METRICS = {
  time: { stat: "online_secs_30d", fmt: fmtDuration, what: T("How long each person kept a machine in the pool, last 30 days.") },
  earned: { stat: "earned", fmt: (v) => T("{n} credits", { n: fmtCompact(v) }), what: T("Credits earned by helping to answer other people's questions.") },
  tokens: { stat: "tokens_served", fmt: (v) => T("{n} tokens", { n: fmtCompact(v) }), what: T("Text their machines helped to read and write. A token is about three quarters of a word.") },
  spent: { stat: "spent", fmt: (v) => T("{n} credits", { n: fmtCompact(v) }), what: T("Credits used asking the model. One credit is one token.") },
};

const statOf = (c, key) => Number(c && c.stats && c.stats[key]) || 0;

/** Online first, then by credits earned, then by name: the strip's order. */
function sortContributors(list) {
  return (Array.isArray(list) ? list.filter((c) => c && typeof c.id === "string") : []).slice().sort((a, b) => {
    if (!!a.online !== !!b.online) return a.online ? -1 : 1;
    const d = statOf(b, "earned") - statOf(a, "earned");
    if (d) return d;
    return String(a.nickname || "").localeCompare(String(b.nickname || ""));
  });
}

/** The rows of one ranking: no zero rows, biggest first, `share` of the leader. */
function ranking(list, metric, limit) {
  const m = METRICS[metric];
  if (!m) return [];
  const rows = (Array.isArray(list) ? list : [])
    .filter((c) => c && typeof c.id === "string")
    .map((c) => ({ contributor: c, value: statOf(c, m.stat) }))
    .filter((r) => r.value > 0)
    .sort((a, b) => b.value - a.value || String(a.contributor.nickname || "").localeCompare(String(b.contributor.nickname || "")));
  const top = rows.length ? rows[0].value : 1;
  return rows.slice(0, limit || rows.length).map((r, i) => ({ ...r, rank: i + 1, share: r.value / top, text: m.fmt(r.value) }));
}

const shortId = (id) => String(id || "").replace(/^mkw_/, "").slice(0, 6);

/** The name shown for a contributor; a machine with no profile is "Anonymous". */
function displayName(c) {
  const nick = typeof c.nickname === "string" ? c.nickname.trim() : "";
  if (c.anonymous) return nick && nick.toLowerCase() !== "anonymous" ? nick : T("Anonymous {id}", { id: shortId(c.id) });
  return nick || T("Anonymous {id}", { id: shortId(c.id) });
}

const profileHref = (id) => `/wallet/${encodeURIComponent(String(id))}`;

function personState(c) {
  if (c.serving) return T("helping now");
  if (c.online) return T("online");
  return T("offline");
}

/** Offline stand-ins drawn after the real people while the pool is small:
 *  enough to fill `target` places, `max` at most. Never links, never "online". */
const STANDINS = [
  { nickname: "Sable", avatar: "face:sable" },
  { nickname: "Orbit", avatar: "face:orbit" },
  { nickname: "Lumen", avatar: "face:lumen" },
];
function standIns(people, target, max) {
  const n = Math.max(0, Math.min((target == null ? 7 : target) - (Math.floor(Number(people)) || 0), max == null ? STANDINS.length : max));
  return STANDINS.slice(0, n);
}

function agoText(secs) {
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return T("a moment ago");
  if (s < 3600) return T("{n} min ago", { n: Math.round(s / 60) });
  return T("{n} h ago", { n: Math.round(s / 3600) });
}

// --- the page ---------------------------------------------------------------

function bootPeople() {
  const $ = (id) => document.getElementById(id);
  const strip = $("pp-strip");
  if (!strip) return;
  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  };
  const set = (id, text) => {
    const e = $(id);
    if (e && e.textContent !== text) e.textContent = text;
  };
  const avatar = (c, px) => {
    const A = window.MKAvatar;
    if (!A) return el("span", "pp-skel-av");
    return A.ring(A.render(c.avatar, c.id, px), c.online);
  };
  let me = "";
  try {
    me = (localStorage.getItem("mk.me") || "").toLowerCase();
  } catch {
    /* private mode: nobody is "you" */
  }

  let data = null;
  let lastOk = 0;
  let metric = "time";
  let showAllPeople = false;
  let longBoard = false;
  let drawn = "";

  function drawPool(pool) {
    if (!$("pp-pool")) return;
    const s = poolSummary(pool);
    $("pp-line").className = `pp-line ${s.cls}`;
    set("pp-line-text", s.line);
    const state = $("pp-state");
    state.className = `pp-state ${s.cls}`;
    set("pp-state", s.label);
    const model = shortModel(pool.model_name) || (pool.waiting_model_name ? T("{model} (waiting)", { model: shortModel(pool.waiting_model_name) }) : T("None loaded"));
    set("pp-model", model);
    set("pp-machines", String(Number(pool.nodes_online) || 0));
    set("pp-memory", fmtGB(pool.lent_bytes));
    set("pp-speed", fmtSpeed(pool.out_tps));
    const total = Number(pool.tokens_served_total) || 0;
    set("pp-pool-foot", (total ? T("{n} tokens served so far.", { n: fmtCompact(total) }) + " " : "") + T("A token is a piece of text, about three quarters of a word."));
  }

  function personTile(c) {
    const li = el("li");
    const a = el("a", "pp-person" + (c.online ? " on" : " off"));
    a.href = profileHref(c.id);
    const name = displayName(c);
    const state = personState(c);
    a.setAttribute("aria-label", T("{name}, {state}. Open profile.", { name: name, state: state }));
    const box = el("span", "pp-av");
    box.append(avatar(c, 64));
    a.append(box, el("span", "pp-name", name));
    const st = el("span", "pp-st", state);
    a.append(st);
    if (me && String(c.id).toLowerCase() === me) a.append(el("span", "pp-you", T("you")));
    li.append(a);
    return li;
  }

  function standInTile(c) {
    const li = el("li");
    const d = el("div", "pp-person off pp-standin");
    d.setAttribute("aria-label", T("{name}, offline.", { name: c.nickname }));
    const box = el("span", "pp-av");
    if (window.MKAvatar) box.append(window.MKAvatar.ring(window.MKAvatar.render(c.avatar, c.nickname, 64), false));
    d.append(box, el("span", "pp-name", c.nickname), el("span", "pp-st", T("offline")));
    li.append(d);
    return li;
  }

  function seatTile() {
    const li = el("li");
    const a = el("a", "pp-person pp-seat");
    a.href = "/contribute";
    a.setAttribute("aria-label", T("Your place. Join."));
    const box = el("span", "pp-av");
    if (window.MKAvatar) box.append(window.MKAvatar.placeholder(64));
    a.append(box, el("span", "pp-name", T("You?")), el("span", "pp-join-chip", T("Join")));
    li.append(a);
    return li;
  }

  // The home shows a short row (data-limit); the people page shows everyone.
  const stripLimit = Number(strip.dataset.limit) || STRIP_LIMIT;
  function drawStrip(people) {
    const shown = showAllPeople ? people : people.slice(0, stripLimit);
    const nodes = shown.map(personTile);
    for (const c of standIns(people.length)) nodes.push(standInTile(c));
    nodes.push(seatTile()); // always one way in, last
    strip.replaceChildren(...nodes);
    const more = $("pp-strip-more");
    if (more) {
      more.classList.toggle("hidden", people.length <= stripLimit);
      more.textContent = showAllPeople ? T("Show fewer") : T("Show everyone ({n})", { n: people.length });
      more.setAttribute("aria-expanded", String(showAllPeople));
    }
    const online = people.filter((c) => c.online).length;
    set("pp-count", people.length ? String(people.length) : "");
    set("pp-online-count", people.length ? T("{n} online now", { n: online }) : T("Be the first."));
  }

  function drawBoard(people) {
    if (!$("pp-board-rows")) return;
    const all = ranking(people, metric);
    const rows = all.slice(0, longBoard ? BOARD_LONG : BOARD_SHORT);
    const list = $("pp-board-rows");
    list.className = `pp-board m-${metric}`;
    list.replaceChildren(
      ...rows.map((r) => {
        const c = r.contributor;
        const li = el("li");
        const a = el("a", "pp-row" + (r.rank <= 3 ? ` top${r.rank}` : ""));
        a.href = profileHref(c.id);
        const name = displayName(c);
        a.setAttribute("aria-label", T("Number {rank}: {name}, {value}. Open profile.", { rank: r.rank, name: name, value: r.text }));
        const bar = el("span", "pp-bar");
        const fill = el("i");
        fill.style.width = `${Math.max(2, Math.round(r.share * 100))}%`;
        bar.append(fill);
        const mid = el("span", "pp-row-mid");
        const top = el("span", "pp-row-top");
        top.append(el("span", "pp-row-name", name), el("span", "pp-row-val num", r.text));
        mid.append(top, bar);
        const av = el("span", "pp-av");
        av.append(avatar(c, 40));
        a.append(el("span", "pp-rank num", String(r.rank)), av, mid);
        li.append(a);
        return li;
      })
    );
    set("pp-board-what", METRICS[metric].what);
    $("pp-board-empty").classList.toggle("hidden", rows.length > 0);
    const more = $("pp-board-more");
    more.classList.toggle("hidden", all.length <= BOARD_SHORT);
    more.textContent = longBoard ? T("Show top {n}", { n: BOARD_SHORT }) : T("Show top {n}", { n: Math.min(all.length, BOARD_LONG) });
    more.setAttribute("aria-expanded", String(longBoard));
  }

  function draw() {
    if (!data) return;
    const people = sortContributors(data.contributors);
    drawPool(data.pool || {});
    // Rebuild the lists only when something they show has changed, so a
    // refresh does not steal the keyboard focus or restart a hover.
    const key = JSON.stringify([people, metric, showAllPeople, longBoard, !!window.MKAvatar]);
    if (key !== drawn) {
      drawn = key;
      drawStrip(people);
      drawBoard(people);
    }
    const mine = me && people.find((c) => String(c.id).toLowerCase() === me);
    const join = $("pp-join");
    if (mine && join) {
      join.textContent = T("Your profile");
      join.href = "/contribute";
    }
  }

  function note() {
    if (!$("pp-pool")) return;
    const stale = lastOk && Date.now() - lastOk > REFRESH_MS * 2.5;
    if (!lastOk) set("pp-note", "");
    else set("pp-note", stale ? T("Can't reach the pool right now. Showing what it looked like {ago}.", { ago: agoText((Date.now() - lastOk) / 1000) }) : "");
    $("pp-pool").classList.toggle("stale", !!stale);
  }

  let failures = 0;
  async function load() {
    try {
      const r = await fetch("/pool/v1/contributors", { cache: "no-store" });
      if (!r.ok) throw new Error(`HTTP ${r.status}`);
      const v = await r.json();
      if (!v || typeof v !== "object" || !Array.isArray(v.contributors)) throw new Error("unexpected answer");
      data = v;
      lastOk = Date.now();
      failures = 0;
      draw();
    } catch {
      failures += 1;
      if (!data && failures >= 2) {
        // Nothing to keep: say so, and leave the way in.
        if ($("pp-line")) {
          $("pp-line").className = "pp-line bad";
          set("pp-line-text", T("Can't reach the pool right now. Trying again every few seconds."));
          set("pp-state", T("Unknown"));
        }
        strip.replaceChildren(seatTile());
        set("pp-online-count", "");
      }
    }
    note();
  }

  // Tabs: click, or arrow keys as a tab list expects.
  const tabs = Array.from(document.querySelectorAll("#pp-tabs [role=tab]"));
  function selectTab(tab, focus) {
    metric = tab.dataset.metric;
    longBoard = false;
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute("aria-selected", String(on));
      t.tabIndex = on ? 0 : -1;
    }
    $("pp-board").setAttribute("aria-labelledby", tab.id);
    if (focus) tab.focus();
    draw();
    if (!data) set("pp-board-what", METRICS[metric].what);
  }
  tabs.forEach((tab, i) => {
    tab.addEventListener("click", () => selectTab(tab, false));
    tab.addEventListener("keydown", (e) => {
      const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
      if (!step && e.key !== "Home" && e.key !== "End") return;
      e.preventDefault();
      const next = e.key === "Home" ? 0 : e.key === "End" ? tabs.length - 1 : (i + step + tabs.length) % tabs.length;
      selectTab(tabs[next], true);
    });
  });
  if ($("pp-strip-more"))
    $("pp-strip-more").addEventListener("click", () => {
      showAllPeople = !showAllPeople;
      draw();
    });
  if ($("pp-board-more"))
    $("pp-board-more").addEventListener("click", () => {
      longBoard = !longBoard;
      draw();
    });

  load();
  setInterval(() => {
    if (!document.hidden) load();
    else note();
  }, REFRESH_MS);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) load();
  });
}

if (typeof module === "object" && module.exports) {
  module.exports = { fmtCompact, fmtGB, fmtDuration, fmtSpeed, shortModel, poolSummary, sortContributors, ranking, displayName, profileHref, standIns, personState, METRICS };
} else {
  bootPeople();
}
})();

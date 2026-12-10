// Balance page (pool-trust-and-balance A2): /node/<id> or /wallet/<mkw_…>,
// read from GET /pool/v1/balance/<id>. Text only: everything is set with
// textContent. Refreshes every 30 s.
(() => {
  const $ = (id) => document.getElementById(id);
  const set = (id, v) => { const el = $(id); if (el) el.textContent = v; };
  const n = (v) => MK_NUM(Number(v || 0));
  const raw = decodeURIComponent(location.pathname.split("/").filter(Boolean)[1] || "");
  const api = `/pool/v1/balance/${encodeURIComponent(raw)}`;
  $("api-link").href = api;

  const dur = (s) => {
    s = Math.max(0, Math.round(s || 0));
    if (s < 3600) return `${Math.round(s / 60)} min`;
    if (s < 86400 * 2) return `${(s / 3600).toFixed(1)} h`;
    return T("{n} days", { n: (s / 86400).toFixed(1) });
  };
  const ago = (t) => {
    const s = Math.max(0, Date.now() / 1000 - t);
    if (s < 90) return T("just now");
    if (s < 3600) return T("{n} min ago", { n: Math.round(s / 60) });
    if (s < 86400) return T("{n} h ago", { n: Math.round(s / 3600) });
    return new Date(t * 1000).toISOString().slice(0, 10);
  };

  function chart(days) {
    const svg = $("chart");
    svg.replaceChildren();
    const ns = "http://www.w3.org/2000/svg";
    // Thirty slots ending today, empty days included.
    const today = Math.floor(Date.now() / 86400000);
    const byDay = new Map(days.map((d) => [Math.floor(Date.parse(d.day) / 86400000), d]));
    const slots = Array.from({ length: 30 }, (_, i) => byDay.get(today - 29 + i) || { earned: 0, spent: 0, day: new Date((today - 29 + i) * 86400000).toISOString().slice(0, 10) });
    const max = Math.max(1, ...slots.map((d) => Math.max(d.earned, d.spent)));
    const w = 600 / 30;
    slots.forEach((d, i) => {
      for (const [k, cls, dx] of [["earned", "earn", 0.12], ["spent", "spend", 0.52]]) {
        const h = (d[k] / max) * 150;
        if (!h) continue;
        const r = document.createElementNS(ns, "rect");
        r.setAttribute("x", (i + dx) * w); r.setAttribute("width", w * 0.36);
        r.setAttribute("y", 158 - h); r.setAttribute("height", h);
        r.setAttribute("class", cls);
        const t = document.createElementNS(ns, "title");
        t.textContent = T("{day}: earned {e}, spent {s}", { day: d.day, e: n(d.earned), s: n(d.spent) });
        r.append(t);
        svg.append(r);
      }
    });
    const base = document.createElementNS(ns, "line");
    base.setAttribute("x1", 0); base.setAttribute("x2", 600); base.setAttribute("y1", 158.5); base.setAttribute("y2", 158.5);
    base.setAttribute("class", "base");
    svg.append(base);
    set("ax-from", slots[0].day); set("ax-to", T("today"));
  }

  function machine(m) {
    const box = document.createElement("div");
    box.className = "ac-m";
    const head = document.createElement("div");
    const dot = document.createElement("span");
    dot.className = "dot" + (m.connected && m.lending ? " on" : "");
    const name = document.createElement("b");
    name.textContent = m.name;
    const link = document.createElement("a");
    link.href = `/node/${m.id}`; link.textContent = " " + m.id.slice(0, 12);
    link.className = "mono";
    head.append(dot, name, link);
    const dl = document.createElement("dl");
    const row = (k, v) => { if (v == null || v === "") return; const dt = document.createElement("dt"); dt.textContent = k; const dd = document.createElement("dd"); dd.textContent = v; dl.append(dt, dd); };
    row(T("Now"), !m.connected ? T("offline") : m.serving ? T("serving ({role})", { role: m.role || T("member") }) : m.lending ? (m.why || T("lending, waiting")) : T("collaboration off"));
    if (m.connected) row(T("Connected for"), dur(m.connected_secs));
    row(T("Earned"), T("{n} credits", { n: n(m.earned) }));
    row(T("Tokens served"), n(m.tokens_served));
    if (m.disk) {
      const gb = (b) => `${(b / 1e9).toFixed(b < 1e10 ? 1 : 0)} GB`;
      const d = m.disk;
      row(T("Models on disk"), gb(d.models_bytes) + (d.limit_bytes ? T(" of {n} allowed", { n: gb(d.limit_bytes) }) : ""));
      if (d.free_bytes != null) row(T("Disk free"), gb(d.free_bytes));
    }
    const t = m.telemetry && m.telemetry.report;
    if (t) {
      if (t.state) row(T("Says"), t.state);
      row(T("Memory free"), `${(t.free_ram_bytes / 1e9).toFixed(1)} GB`);
      for (const md of t.models || []) {
        const what = md.complete ? T("complete, checked") : md.shard_tensors ? T("{n} tensors of its share", { n: n(md.shard_tensors) }) : T("partial");
        row(md.id, `${(md.bytes / 1e9).toFixed(1)} GB, ${what}`);
      }
      row(T("Report"), `${ago(Date.now() / 1000 - m.telemetry.secs_ago)}`);
    }
    if (m.version) row(T("App"), m.version);
    box.append(head, dl);
    return box;
  }

  function render(v) {
    const wallet = v.kind === "wallet";
    set("kind", wallet ? T("Wallet") : T("Machine"));
    document.title = wallet ? T("Wallet balance · MeshKore LLM") : T("Machine balance · MeshKore LLM");
    set("title", wallet ? T("Wallet {id}…", { id: v.id.slice(0, 16) }) : (v.machine && v.machine.name) || v.id.slice(0, 12));
    set("full-id", v.id);
    const c = v.credits, t = v.totals;
    set("t-balance", n(c.balance));
    $("t-balance").classList.toggle("neg", c.balance < 0);
    set("t-earned", n(c.earned + (c.merged_in || 0)));
    set("t-earned-today", T("{n} today", { n: n(t.earned_today) }));
    set("t-spent", n(c.spent));
    set("t-online", dur(t.online_secs_30d));
    set("t-served", T("{r} requests, {t} tokens served", { r: n(t.served_requests_30d), t: n(t.served_tokens_30d) }));
    let state = "";
    if (!wallet && v.machine) {
      const m = v.machine;
      state = !m.connected ? T("Offline now.") : m.serving ? T("Serving now, as {role} of a copy.", { role: m.role || T("member") }) : m.lending ? T("Lending, not in a copy: {why}.", { why: m.why || T("waiting") }) : T("Connected, collaboration off.");
      if (v.wallet) state += T(" Earns into wallet {w}….", { w: v.wallet.slice(0, 16) });
    } else if (wallet) {
      state = T("{n} machine(s) earn into this wallet.", { n: (v.machines || []).length });
    }
    if (c.granted) state += T(" Includes {n} welcome credits.", { n: n(c.granted) });
    if (c.pending) state += T(" {n} more credits wait for a check of the copy that earned them and are not spendable yet.", { n: n(c.pending) });
    set("state", state);
    chart(v.days || []);

    const body = $("recent");
    body.replaceChildren();
    if (!(v.recent || []).length) {
      const tr = document.createElement("tr");
      const td = document.createElement("td"); td.colSpan = 5; td.className = "muted"; td.textContent = T("Nothing yet.");
      tr.append(td); body.append(tr);
    }
    for (const a of v.recent || []) {
      const tr = document.createElement("tr");
      const served = a.kind.startsWith("served");
      const what = a.kind === "served_pending" ? T("Served, pending check") : served ? T("Served") : T("Asked");
      const cells = [ago(a.t), what, n(a.requests), n(a.tokens), (served ? "+" : "−") + n(a.credits)];
      cells.forEach((x, i) => {
        const td = document.createElement("td");
        td.textContent = x;
        if (i >= 2) td.className = "num";
        if (i === 1 || i === 4) td.classList.add(served ? "served" : "asked");
        tr.append(td);
      });
      body.append(tr);
    }

    const box = $("machines");
    box.replaceChildren();
    const ms = wallet ? v.machines || [] : v.machine ? [v.machine] : [];
    set("machines-label", wallet ? T("Machines earning into it") : T("This machine"));
    if (!ms.length) { const p = document.createElement("p"); p.className = "muted"; p.textContent = T("No machine earns into it yet."); box.append(p); }
    ms.forEach((m) => box.append(machine(m)));
  }

  // The person behind it, when they made a profile: avatar and nickname
  // from GET /pool/v1/profile/<id>. Absent or failing, the page stays as it
  // was. Text only (textContent); the avatar is drawn by avatars.js.
  let person = null;
  let personKey = "";
  function renderProfile(p) {
    const box = $("profile");
    if (!box) return;
    const ok = p && typeof p === "object" && typeof p.id === "string" && typeof p.nickname === "string" && p.nickname;
    person = ok ? p : null;
    box.classList.toggle("hidden", !ok);
    if (!ok) return;
    set("profile-nick", p.nickname);
    const n = (p.machines || []).filter((m) => m && m.online !== false).length;
    let state = p.serving ? T("Helping the pool right now") : p.online ? T("Online now") : T("Offline now");
    if (!p.anonymous && n > 1) state += T(" · {n} machines", { n: n });
    if (p.anonymous) state += T(" · no profile yet");
    set("profile-state", state);
    $("profile-state").classList.toggle("on", !!p.online);
    const key = `${p.avatar}|${p.id}|${!!p.online}`;
    if (window.MKAvatar && key !== personKey) {
      personKey = key;
      $("profile-avatar").replaceChildren(window.MKAvatar.ring(window.MKAvatar.render(p.avatar, p.id, 72), !!p.online));
    }
    document.title = `${p.nickname} · MeshKore LLM`;
  }
  async function loadProfile() {
    try {
      const r = await fetch(`/pool/v1/profile/${encodeURIComponent(raw)}`, { cache: "no-store" });
      if (r.status === 404) return renderProfile(null);
      if (!r.ok) return; // keep what is shown
      renderProfile(await r.json());
    } catch {
      /* the balance below still works without it */
    }
  }

  async function load() {
    const profile = loadProfile();
    try {
      const r = await fetch(api, { cache: "no-store" });
      const v = await r.json();
      if (!r.ok) throw new Error(v.error || `HTTP ${r.status}`);
      $("err").classList.add("hidden");
      render(v);
      await profile;
      if (person) document.title = `${person.nickname} · MeshKore LLM`;
    } catch (e) {
      await profile;
      // A profile whose machine has not connected yet has no balance: say
      // that, instead of "not found".
      set("title", person ? T("No activity yet") : T("Not found"));
      set("err", person ? T("Nothing earned or spent yet. Credits appear here once a machine of this profile has helped the pool.") : e.message);
      $("err").classList.toggle("soft", !!person);
      $("err").classList.remove("hidden");
    }
  }
  if (!raw) { set("title", T("No id")); set("err", T("Open /node/<your node id> or /wallet/<mkw_…>. The app's menu has a link to yours.")); $("err").classList.remove("hidden"); return; }
  load();
  setInterval(load, 30000);
})();

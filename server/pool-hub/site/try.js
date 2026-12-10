// Try-it page, live (2026-12-01): one POST to /pool/v1/try, read as
// server-sent events. Phases shown as they happen:
//   queued  : sent, waiting in line (the hub says the place: "queued")
//   reading : a copy took it and reads the question ("started", with the
//             copy's facts, so the side panel fills before the first word)
//   writing : the words stream in ("delta"), speed and count live
//   done    : the engine's own figures replace the live ones ("done")
// Before any question, the side panel shows the copy serving now
// (/pool/v1/status). Text only: everything is set with textContent.
(() => {
  const $ = (id) => document.getElementById(id);
  const form = $("try-form"), prompt = $("prompt"), send = $("send"), answer = $("answer");
  const gib = (b) => (b / 2 ** 30).toFixed(1) + " GiB";
  const quant = (name) => (String(name).match(/\(([^)]+)\)/) || [])[1] || "";
  const bare = (name) => String(name).replace(/\s*\([^)]*\)\s*$/, "");
  const set = (id, v) => { const el = $(id); if (el) el.textContent = v; };

  const PHASES = {
    idle: [T("Ready"), T("Ask a question to start.")],
    queued: [T("In line"), T("Waiting for a free copy of the model.")],
    reading: [T("Reading"), T("The copy is reading your question, layer by layer on every machine.")],
    writing: [T("Writing"), T("Each word goes through every machine of the copy, one after another.")],
    done: [T("Done"), T("Figures below are the engine's own.")],
    error: [T("Stopped"), ""],
  };
  function phase(p, note) {
    const [label, text] = PHASES[p];
    for (const pill of [$("pill"), document.querySelector("#strip .tl-pill")]) pill.dataset.phase = p;
    set("phase", label);
    document.querySelector("#strip .s-phase").textContent = label;
    set("phase-note", note || text);
    $("chain").dataset.on = p === "writing" || p === "reading" ? "1" : "0";
    answer.classList.toggle("writing", p === "writing" || p === "reading");
  }

  // The machines of the copy as a chain, the head first.
  function chain(n) {
    const box = $("chain");
    box.replaceChildren();
    const count = Math.max(0, Math.min(n || 0, 12));
    for (let i = 0; i < count; i++) {
      if (i) box.append(Object.assign(document.createElement("span"), { className: "tl-link" }));
      const node = document.createElement("span");
      node.className = "tl-node" + (i === 0 ? " head" : "");
      node.textContent = i === 0 ? T("head") : `M${i + 1}`;
      node.title = i === 0 ? T("Head: runs the engine and the first layers") : T("Worker: holds a share of the layers");
      box.append(node);
    }
    set("path-n", count ? String(count) : T("the"));
  }

  function facts(c) {
    set("f-model", bare(c.model_name));
    set("f-quant", quant(c.model_name) || "–");
    if (c.params_total_b) set("f-params", c.params_active_b < c.params_total_b ? T("{total}B ({active}B active)", { total: c.params_total_b, active: c.params_active_b }) : `${c.params_total_b}B`);
    set("f-machines", String(c.machines));
    if (c.accelerators) set("f-hw", c.accelerators.join(" + "));
    if (c.lent_bytes) set("f-lent", c.ram_bytes ? T("{lent} of {ram}", { lent: gib(c.lent_bytes), ram: gib(c.ram_bytes) }) : gib(c.lent_bytes));
    if (c.footprint_bytes) set("f-foot", gib(c.footprint_bytes));
    if (c.generation) set("f-copy", T("generation {g}", { g: c.generation }) + (c.head ? T(", head {h}", { h: c.head }) : ""));
    chain(c.machines);
  }

  // The copy serving now, before any question.
  fetch("/pool/v1/status").then((r) => r.json()).then((s) => {
    if (s.state === "serving" && s.model_name) {
      facts({ model_name: s.model_name, machines: s.members, lent_bytes: s.lent_bytes, generation: s.generation });
    } else {
      set("phase-note", T("The pool is not serving right now: fewer than two machines lend. Try again later."));
    }
  }).catch(() => {});

  prompt.addEventListener("input", () => set("count", `${prompt.value.length} / 2000`));
  prompt.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) form.requestSubmit();
  });

  // Speed sparkline: tokens per second over the last two seconds, sampled
  // twice a second while writing.
  const samples = [];
  function spark() {
    const max = Math.max(1, ...samples);
    const pts = samples.map((v, i) => `${(i / Math.max(1, samples.length - 1)) * 300},${46 - (v / max) * 42}`);
    $("spark-line").setAttribute("points", pts.join(" "));
  }

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const text = prompt.value.trim();
    if (!text || send.disabled) return;
    send.disabled = true; send.textContent = T("Asking…");
    $("try-error").classList.add("hidden");
    $("cut").classList.add("hidden");
    $("strip").classList.remove("hidden");
    answer.textContent = "";
    samples.length = 0; spark();
    set("m-speed", "–"); set("m-out", "0"); set("m-ttft", "–");
    set("m-in", `≈${Math.max(1, Math.round(text.length / 4))}`);
    phase("queued");
    // Phones: bring the answer and its status strip into view.
    if (window.matchMedia("(max-width: 1023px)").matches) $("strip").scrollIntoView({ behavior: "smooth", block: "start" });

    const t0 = performance.now();
    let firstAt = 0, pieces = 0, lastPieces = [], ended = false;
    const strip = document.querySelector("#strip");
    const tick = setInterval(() => {
      const secs = (performance.now() - t0) / 1000;
      set("clock", `${secs.toFixed(1)} s`);
      strip.querySelector(".s-clock").textContent = `${secs.toFixed(1)} s`;
    }, 100);
    const sampler = setInterval(() => {
      if (!firstAt || ended) return;
      const now = performance.now();
      lastPieces = lastPieces.filter((t) => now - t <= 2000);
      const rate = lastPieces.length / Math.min(2, (now - firstAt) / 1000 || 1);
      samples.push(rate); if (samples.length > 120) samples.shift();
      spark();
      const avg = pieces / Math.max(0.5, (now - firstAt) / 1000);
      set("m-speed", avg.toFixed(1));
      strip.querySelector(".s-speed").textContent = `${avg.toFixed(1)} tok/s`;
    }, 500);

    try {
      const r = await fetch("/pool/v1/try", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ prompt: text }),
      });
      // Refusals (limits, nothing serving) come back as JSON; an answer
      // streams as server-sent events.
      if (!r.ok || !(r.headers.get("content-type") || "").includes("text/event-stream")) {
        const v = await r.json().catch(() => ({}));
        const wait = r.headers.get("retry-after");
        throw new Error((v.error || `HTTP ${r.status}`) + (wait ? T(" (retry in {s} s)", { s: wait }) : ""));
      }
      const reader = r.body.getReader();
      const dec = new TextDecoder();
      let buf = "", summary = null;
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let at;
        while ((at = buf.indexOf("\n\n")) >= 0) {
          const block = buf.slice(0, at); buf = buf.slice(at + 2);
          const ev = (block.match(/^event: ?(.*)$/m) || [])[1] || "message";
          const data = block.split("\n").filter((l) => l.startsWith("data:")).map((l) => l.slice(5).trim()).join("\n");
          if (!data) continue;
          const v = JSON.parse(data);
          if (ev === "queued") {
            phase("queued", v.position > 1 ? T("Position {n} in line. Questions go one at a time.", { n: v.position }) : T("Next in line: waiting for the copy to finish the current answer."));
          } else if (ev === "started") {
            if (v.cluster) facts(v.cluster);
            phase("reading");
          } else if (ev === "delta") {
            if (!firstAt) {
              firstAt = performance.now();
              set("m-ttft", ((firstAt - t0) / 1000).toFixed(1));
              phase("writing");
              send.textContent = T("Writing…");
            }
            pieces += 1; lastPieces.push(performance.now());
            set("m-out", String(pieces));
            const stick = answer.scrollHeight - answer.scrollTop - answer.clientHeight < 40;
            answer.textContent += v.text;
            if (stick) answer.scrollTop = answer.scrollHeight;
          } else if (ev === "done") {
            summary = v.summary;
          } else if (ev === "error") {
            throw new Error(v.error + (v.retry_after ? T(" (retry in {s} s)", { s: v.retry_after }) : ""));
          }
        }
      }
      if (!summary) throw new Error(T("the answer stopped before the end"));
      ended = true;
      const s = summary;
      if (s.cluster) facts(s.cluster);
      set("m-out", String(s.completion_tokens));
      set("m-in", String(s.prompt_tokens));
      if (s.tokens_per_sec) {
        set("m-speed", s.tokens_per_sec.toFixed(1));
        strip.querySelector(".s-speed").textContent = `${s.tokens_per_sec.toFixed(1)} tok/s`;
      }
      const secs = s.elapsed_ms / 1000;
      phase("done", T("{n} tokens in {s} s on {m} machines.", { n: s.completion_tokens, s: secs.toFixed(1), m: s.cluster ? s.cluster.machines : T("the") }));
      if (s.finish_reason === "length") $("cut").classList.remove("hidden");
    } catch (err) {
      ended = true;
      // fetch reports a dropped connection as a bare TypeError.
      const msg = err instanceof TypeError && /network|fetch|load failed/i.test(err.message)
        ? T("The connection to the pool dropped before the answer finished. Try again.")
        : err.message;
      set("try-error", msg);
      $("try-error").classList.remove("hidden");
      phase("error", msg);
    } finally {
      clearInterval(tick); clearInterval(sampler);
      send.disabled = false; send.textContent = T("Ask");
    }
  });
})();

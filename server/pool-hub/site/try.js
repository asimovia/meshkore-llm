// Try-it page: one POST to /pool/v1/try. While every slot is busy the hub
// queues it and says its place ("queued"); then the answer streams in as the model
// writes it, then a summary of the cluster that served it. Text only: everything is set with textContent.
(() => {
  const $ = (id) => document.getElementById(id);
  const form = $("try-form"), prompt = $("prompt"), send = $("send");
  const gib = (b) => (b / 2 ** 30).toFixed(1) + " GiB";
  const quant = (name) => (name.match(/\(([^)]+)\)/) || [])[1] || "";

  prompt.addEventListener("input", () => { $("count").textContent = `${prompt.value.length} / 2000`; });

  function row(dl, k, v) {
    const box = document.createElement("div");
    const dt = document.createElement("dt"); dt.textContent = k;
    const dd = document.createElement("dd"); dd.textContent = v;
    box.append(dt, dd); dl.append(box);
  }

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const text = prompt.value.trim();
    if (!text) return;
    send.disabled = true; send.textContent = "Thinking…";
    $("try-error").classList.add("hidden");
    try {
      const r = await fetch("/pool/v1/try", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ prompt: text }),
      });
      // Refusals (limits, nothing serving) come back as JSON; an answer
      // streams as server-sent events: "delta" pieces, then "done".
      if (!r.ok || !(r.headers.get("content-type") || "").includes("text/event-stream")) {
        const v = await r.json().catch(() => ({}));
        const wait = r.headers.get("retry-after");
        throw new Error((v.error || `HTTP ${r.status}`) + (wait ? ` (retry in ${wait} s)` : ""));
      }
      const answer = $("answer");
      answer.textContent = "";
      $("summary").replaceChildren();
      $("speed").textContent = "";
      $("summary-card").classList.add("hidden");
      $("results").classList.remove("hidden");
      send.textContent = "Waiting for a free slot…";
      // While queued: place in line and a running clock, refreshed every second.
      let place = 0, queuedAt = Date.now(), firstAt = 0, pieces = 0;
      const clock = setInterval(() => {
        if (!place) return;
        const secs = Math.round((Date.now() - queuedAt) / 1000);
        send.textContent = (place > 1 ? `Queued — position ${place}` : "Waiting for a free slot…") + ` · ${secs} s`;
      }, 1000);
      const reader = r.body.getReader();
      // Declared out here: inside the block below, a bare `summary` after it
      // would be the page's <dl id="summary"> (named elements are globals).
      let summary = null;
      try {
      const dec = new TextDecoder();
      let buf = "";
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
            place = v.position;
            send.textContent = place > 1 ? `Queued — position ${place}` : "Waiting for a free slot…";
          } else if (ev === "started") { place = 0; send.textContent = "Thinking…"; }
          else if (ev === "delta") {
            place = 0;
            // One streamed piece is about one token: a live speed, replaced
            // by the engine's own figure in the summary.
            pieces += 1; firstAt = firstAt || Date.now();
            const secs = (Date.now() - firstAt) / 1000;
            send.textContent = "Writing…";
            if (secs > 0.5) $("speed").textContent = `${(pieces / secs).toFixed(1)} tok/s`;
            answer.textContent += v.text;
          }
          else if (ev === "done") summary = v.summary;
          else if (ev === "error") throw new Error(v.error + (v.retry_after ? ` (retry in ${v.retry_after} s)` : ""));
        }
      }
      } finally { clearInterval(clock); }
      if (!summary) throw new Error("the answer stopped before the end");
      const s = summary, c = s.cluster, dl = $("summary");
      dl.replaceChildren();
      row(dl, "Model", c.model_name);
      row(dl, "Quantization", quant(c.model_name) || "–");
      row(dl, "Parameters", c.params_active_b < c.params_total_b ? `${c.params_total_b}B (${c.params_active_b}B active)` : `${c.params_total_b}B`);
      row(dl, "Cluster", `generation ${c.generation}, head ${c.head}`);
      row(dl, "Machines", String(c.machines));
      row(dl, "Hardware", c.accelerators.join(" + "));
      row(dl, "Memory lent", `${gib(c.lent_bytes)} of ${gib(c.ram_bytes)}`);
      row(dl, "Model in memory", gib(c.footprint_bytes));
      row(dl, "Tokens sent", String(s.prompt_tokens));
      row(dl, "Tokens received", String(s.completion_tokens));
      row(dl, "Time", `${(s.elapsed_ms / 1000).toFixed(1)} s`);
      if (s.tokens_per_sec) { row(dl, "Speed", `${s.tokens_per_sec.toFixed(1)} tok/s`); $("speed").textContent = `${s.tokens_per_sec.toFixed(1)} tok/s`; }
      $("summary-card").classList.remove("hidden");
      if (s.finish_reason === "length") row(dl, "Note", "answer cut at the demo limit");
    } catch (err) {
      // fetch reports a dropped connection as a bare TypeError ("network
      // error", "Load failed", "Failed to fetch"): say what happened.
      $("try-error").textContent = err instanceof TypeError && /network|fetch|load failed/i.test(err.message)
        ? "The connection to the pool dropped before the answer finished. Try again."
        : err.message;
      $("try-error").classList.remove("hidden");
    } finally {
      send.disabled = false; send.textContent = "Ask";
    }
  });
})();

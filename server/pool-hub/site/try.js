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
    const dt = document.createElement("dt"); dt.textContent = k;
    const dd = document.createElement("dd"); dd.textContent = v;
    dl.append(dt, dd);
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
      $("results").classList.remove("hidden");
      send.textContent = "Waiting for a free slot…";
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
          if (ev === "queued") send.textContent = v.position > 1 ? `Queued — position ${v.position}` : "Waiting for a free slot…";
          else if (ev === "started") send.textContent = "Thinking…";
          else if (ev === "delta") { send.textContent = "Writing…"; answer.textContent += v.text; }
          else if (ev === "done") summary = v.summary;
          else if (ev === "error") throw new Error(v.error + (v.retry_after ? ` (retry in ${v.retry_after} s)` : ""));
        }
      }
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
      if (s.tokens_per_sec) row(dl, "Speed", `${s.tokens_per_sec.toFixed(1)} tok/s`);
      if (s.finish_reason === "length") row(dl, "Note", "answer cut at the demo limit");
    } catch (err) {
      $("try-error").textContent = err.message;
      $("try-error").classList.remove("hidden");
    } finally {
      send.disabled = false; send.textContent = "Ask";
    }
  });
})();

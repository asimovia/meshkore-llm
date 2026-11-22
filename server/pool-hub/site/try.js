// Try-it page: one POST to /pool/v1/try, then the answer and a summary of
// the cluster that served it. Text only: everything is set with textContent.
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
      const v = await r.json().catch(() => ({}));
      if (!r.ok) throw new Error(v.error || `HTTP ${r.status}`);
      $("answer").textContent = v.answer;
      const s = v.summary, c = s.cluster, dl = $("summary");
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
      $("results").classList.remove("hidden");
    } catch (err) {
      $("try-error").textContent = err.message;
      $("try-error").classList.remove("hidden");
    } finally {
      send.disabled = false; send.textContent = "Ask";
    }
  });
})();

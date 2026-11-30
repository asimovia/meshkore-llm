// Join page: fills version, size and sha256 of each download from the
// signed release manifest (GET /pool/v1/downloads). Text only (textContent).
(() => {
  const $ = (id) => document.getElementById(id);
  const mb = (b) => (b / 2 ** 20).toFixed(0) + " MB";
  const meta = (el, v, d, note) => {
    el.textContent = `Version ${v} · ${d.file} · ${mb(d.bytes)} · sha256 ${d.sha256}` + (note ? ` · ${note}` : "");
  };
  fetch("/pool/v1/downloads").then((r) => r.json()).then((v) => {
    if (v.macos) meta($("mac-meta"), v.version, v.macos, "signed and notarized by Apple");
    if (v.windows) {
      $("win-btn").classList.remove("hidden");
      $("win-none").classList.add("hidden");
      $("win-meta").classList.remove("hidden");
      meta($("win-meta"), v.version, v.windows);
    }
    const st = v.stores || {};
    if (st.mac_app_store) { $("mac-btn").href = st.mac_app_store; $("mac-btn").textContent = "Get it on the Mac App Store"; }
    if (st.microsoft_store) { $("win-btn").href = st.microsoft_store; $("win-btn").textContent = "Get it from Microsoft Store"; $("win-btn").classList.remove("hidden"); }
  }).catch(() => {});
})();

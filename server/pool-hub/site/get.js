// Join page: fills version, size and sha256 of each download from the
// signed release manifest (GET /pool/v1/downloads). Text only (textContent).
(() => {
  const $ = (id) => document.getElementById(id);
  const mb = (b) => (b / 2 ** 20).toFixed(0) + " MB";
  const meta = (el, v, d, note) => {
    el.textContent = T("Version {v}", { v: v }) + ` · ${d.file} · ${mb(d.bytes)} · sha256 ${d.sha256}` + (note ? ` · ${note}` : "");
  };
  fetch("/pool/v1/downloads").then((r) => r.json()).then((v) => {
    if (v.macos) meta($("mac-meta"), v.version, v.macos, T("signed and notarized by Apple"));
    if (v.windows) {
      $("win-btn").classList.remove("hidden");
      $("win-none").classList.add("hidden");
      $("win-meta").classList.remove("hidden");
      // The setup is not code-signed yet: Windows SmartScreen asks once
      // ("More info", then "Run anyway"). A headless package has no menu.
      const app = /-app$/.test(v.windows.kind || "");
      meta($("win-meta"), v.version, v.windows, app ? T("installer with the tray menu; Windows may ask to confirm it once (More info → Run anyway)") : T("headless node, no tray menu"));
    }
    const st = v.stores || {};
    if (st.mac_app_store) { $("mac-btn").href = st.mac_app_store; $("mac-btn").textContent = T("Get it on the Mac App Store"); }
    if (st.microsoft_store) { $("win-btn").href = st.microsoft_store; $("win-btn").textContent = T("Get it from Microsoft Store"); $("win-btn").classList.remove("hidden"); }
  }).catch(() => {});
})();

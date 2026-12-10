// The join flow (/contribute): name, picture, download, thanks. Four steps,
// one template each; the key is never shown on the way.
//
// The wallet is an Ed25519 key pair made by the browser when the profile is
// first published (after the picture). The browser keeps it as a
// NON-extractable key in IndexedDB (db "mk", store "wallet", key "current"),
// never in localStorage. A copy can be saved from "More info" on the last
// step, while the page still holds the secret.
// Profile writes are signed with the MeshKore-Sig header (see signHeader).
// Every string from the API is written with textContent.
(function () {
  "use strict";

  const HUB = "https://llm.meshkore.com";
  const PROFILE_PATH = "/pool/v1/profile";
  const AVATAR_MAX = 60000;
  const RESERVED = ["admin", "meshkore", "anonymous", "operator", "hub", "root", "system"];

  // --- pure helpers (tested in test/people.test.js) ---------------------------

  const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  function unhex(s) {
    if (typeof s !== "string" || s.length % 2 || /[^0-9a-f]/i.test(s)) throw new Error("not hex");
    const out = new Uint8Array(s.length / 2);
    for (let i = 0; i < out.length; i++) out[i] = parseInt(s.substr(i * 2, 2), 16);
    return out;
  }
  /** Standard base64, with padding. */
  function b64(bytes) {
    let s = "";
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(s);
  }
  function unb64(s) {
    const bin = atob(s);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  /** The exact text that is signed: six lines joined by "\n", no trailing one. */
  function canonicalString(method, path, bodySha256Hex, ts, nonce) {
    return `MK1\n${String(method).toUpperCase()}\n${path}\n${bodySha256Hex}\n${ts}\n${nonce}`;
  }

  async function sha256Hex(bytes) {
    return hex(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)));
  }

  function newNonce() {
    return hex(crypto.getRandomValues(new Uint8Array(8))); // 16 hex chars
  }

  /**
   * `MeshKore-Sig: v1 <pubkey_b64> <ts> <nonce> <sig_b64>` for one request.
   * `body` is the exact bytes sent (empty for DELETE).
   */
  async function signHeader(privateKey, pubHex, method, path, body, ts, nonce) {
    const when = ts == null ? Math.floor(Date.now() / 1000) : ts;
    const once = nonce || newNonce();
    const text = canonicalString(method, path, await sha256Hex(body || new Uint8Array(0)), when, once);
    const sig = new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, privateKey, new TextEncoder().encode(text)));
    return `v1 ${b64(unhex(pubHex))} ${when} ${once} ${b64(sig)}`;
  }

  /** The nickname rules, as the hub applies them. -> { ok, value, error } */
  function checkNickname(raw) {
    const value = String(raw == null ? "" : raw).trim().replace(/\s+/g, " ");
    if (!value) return { ok: false, value, error: "Type a nickname to go on." };
    if (value.length < 2) return { ok: false, value, error: "Too short: use at least 2 characters." };
    if (value.length > 20) return { ok: false, value, error: "Too long: use 20 characters or fewer." };
    if (!/^[A-Za-z0-9]/.test(value)) return { ok: false, value, error: "Start with a letter or a number." };
    if (!/^[A-Za-z0-9 ._-]+$/.test(value)) return { ok: false, value, error: "Use only letters (a to z), numbers, spaces, dots, dashes and underscores." };
    if (RESERVED.includes(value.toLowerCase())) return { ok: false, value, error: "That name is reserved. Please pick another." };
    return { ok: true, value, error: "" };
  }

  function detectOS(ua, platform) {
    const s = `${ua || ""} ${platform || ""}`.toLowerCase();
    if (/windows|win32|win64/.test(s)) return "windows";
    if (/android|linux|cros|x11/.test(s) && !/mac/.test(s)) return "linux";
    if (/mac|iphone|ipad/.test(s)) return "macos";
    return "macos";
  }

  const walletId = (pubHex) => `mkw_${pubHex}`;

  function installCommand(os, wallet, opts) {
    if (os === "windows") return `$env:MESHKORE_WALLET='${wallet}'; irm ${HUB}/install.ps1 | iex`;
    const headless = os === "macos" && opts && opts.headless ? " --headless" : "";
    return `curl -fsSL ${HUB}/install.sh | sh -s -- --wallet ${wallet}${headless}`;
  }

  function linkCommand(os, wallet) {
    const body = `{"wallet":"${wallet}"}`;
    if (os === "windows") return `irm -Method Post http://127.0.0.1:17080/control/wallet -ContentType application/json -Body '${body}'`;
    return `curl -s -X POST http://127.0.0.1:17080/control/wallet -H 'content-type: application/json' -d '${body}'`;
  }

  /** The backup file: its name and its text. */
  function backupFile(pubHex, pkcs8B64, createdISO) {
    const doc = { wallet: walletId(pubHex), public_hex: pubHex, secret_pkcs8_b64: pkcs8B64, created: createdISO };
    return { name: `meshkore-wallet-${pubHex.slice(0, 8)}.json`, text: JSON.stringify(doc, null, 2) + "\n" };
  }

  /** Reads a backup file's text. Throws a sentence a person can act on. */
  function parseBackup(text) {
    let doc;
    try {
      doc = JSON.parse(text);
    } catch {
      throw new Error("That file is not a wallet backup (it is not JSON).");
    }
    const pub = doc && typeof doc.public_hex === "string" ? doc.public_hex.toLowerCase() : doc && typeof doc.wallet === "string" ? doc.wallet.replace(/^mkw_/, "").toLowerCase() : "";
    const secret = doc && doc.secret_pkcs8_b64;
    if (!/^[0-9a-f]{64}$/.test(pub) || typeof secret !== "string" || !/^[A-Za-z0-9+/]+=*$/.test(secret)) throw new Error("That file is not a wallet backup: the key is missing.");
    if (doc.wallet && doc.wallet !== walletId(pub)) throw new Error("That backup file is damaged: its wallet and its key differ.");
    return { pub_hex: pub, pkcs8_b64: secret };
  }

  const exported = { hex, unhex, b64, unb64, canonicalString, sha256Hex, signHeader, checkNickname, detectOS, installCommand, linkCommand, backupFile, parseBackup, walletId };
  if (typeof module === "object" && module.exports) {
    module.exports = exported;
    return;
  }

  // --- the key store ------------------------------------------------------------

  function db() {
    return new Promise((resolve, reject) => {
      const open = indexedDB.open("mk", 1);
      open.onupgradeneeded = () => {
        if (!open.result.objectStoreNames.contains("wallet")) open.result.createObjectStore("wallet");
      };
      open.onsuccess = () => resolve(open.result);
      open.onerror = () => reject(open.error || new Error("cannot open the browser's storage"));
    });
  }
  async function storeDo(mode, fn) {
    const d = await db();
    try {
      return await new Promise((resolve, reject) => {
        const tx = d.transaction("wallet", mode);
        const req = fn(tx.objectStore("wallet"));
        tx.oncomplete = () => resolve(req.result);
        tx.onerror = tx.onabort = () => reject(tx.error || new Error("the browser refused to store the key"));
      });
    } finally {
      d.close();
    }
  }
  const keyStore = {
    get: () => storeDo("readonly", (s) => s.get("current")),
    put: (v) => storeDo("readwrite", (s) => s.put(v, "current")),
    del: () => storeDo("readwrite", (s) => s.delete("current")),
  };

  const ED = { name: "Ed25519" };
  async function ed25519Works() {
    try {
      if (!window.crypto || !crypto.subtle || !window.indexedDB) return false;
      await crypto.subtle.generateKey(ED, true, ["sign", "verify"]);
      return true;
    } catch {
      return false;
    }
  }
  /** A secret as a key the page can sign with but can never read back. */
  const lockedKey = (pkcs8) => crypto.subtle.importKey("pkcs8", pkcs8, ED, false, ["sign"]);

  // --- page state ---------------------------------------------------------------

  const $ = (id) => document.getElementById(id);
  const A = () => window.MKAvatar;
  const show = (id, on) => $(id).classList.toggle("hidden", !on);
  const set = (id, text) => {
    $(id).textContent = text;
  };

  let wallet = null; // { pub_hex, key }
  let secret = null; // { pkcs8_b64, created }: only right after the key is made
  let profile = null; // what the hub last said about us
  let mode = "new"; // "new" | "edit"
  let step = 1;
  let os = detectOS(navigator.userAgent, navigator.platform);
  let downloads = null;
  let faceSeeds = [];
  let choice = null; // { kind: "face", seed } | { kind: "upload", data } | { kind: "keep" }
  let busy = false;
  let poll = null;
  let pollStart = 0;
  let pollCount = 0;
  let baseline = new Set();
  let connected = false;

  const rememberMe = (pubHex) => {
    try {
      if (pubHex) localStorage.setItem("mk.me", pubHex); // the public id only
      else localStorage.removeItem("mk.me");
    } catch {
      /* private mode */
    }
  };
  const randomSeed = () => hex(crypto.getRandomValues(new Uint8Array(5)));
  const myPage = () => `/wallet/${wallet ? wallet.pub_hex : ""}`;

  function flash(text) {
    set("flash", text || "");
    show("flash", !!text);
  }

  // --- signed requests ------------------------------------------------------------

  async function signedFetch(method, payload) {
    const body = payload === undefined ? new Uint8Array(0) : new TextEncoder().encode(JSON.stringify(payload));
    const headers = { "MeshKore-Sig": await signHeader(wallet.key, wallet.pub_hex, method, PROFILE_PATH, body) };
    if (body.length) headers["content-type"] = "application/json";
    return fetch(PROFILE_PATH, { method, headers, body: body.length ? body : undefined, cache: "no-store" });
  }

  async function errorText(r) {
    let said = "";
    try {
      const v = await r.json();
      if (v && typeof v.error === "string") said = v.error;
    } catch {
      /* no JSON body */
    }
    if (r.status === 409) return said ? T("{msg}. Please pick another nickname.", { msg: cap(said) }) : T("That nickname is taken. Please pick another.");
    if (r.status === 429) return T("Too many changes in a short time. Wait a minute and try again.");
    if (r.status === 401) return T("The pool did not accept this browser's key. Check that your computer's clock is right, then try again.");
    if (said) return cap(said) + (/[.!?]$/.test(said) ? "" : ".");
    return T("The pool answered with an error ({status}). Try again in a moment.", { status: r.status });
  }
  const cap = (s) => s.charAt(0).toUpperCase() + s.slice(1).replace(/[.]$/, "");

  async function fetchProfile() {
    const r = await fetch(`${PROFILE_PATH}/${wallet.pub_hex}`, { cache: "no-store" });
    if (r.status === 404) return null;
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    return r.json();
  }

  // --- step 1: nickname and picture ----------------------------------------------

  function currentAvatar() {
    if (!choice) return null;
    if (choice.kind === "upload") return choice.data;
    if (choice.kind === "keep") return profile ? profile.avatar : null;
    return `face:${choice.seed}`;
  }

  function faceButton(label, avatar, selected, onPick) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "cw-face";
    b.setAttribute("role", "radio");
    b.setAttribute("aria-checked", String(selected));
    b.setAttribute("aria-label", label);
    b.tabIndex = selected ? 0 : -1;
    if (A()) b.append(A().render(avatar, wallet ? wallet.pub_hex : "you", 72));
    b.addEventListener("click", onPick);
    return b;
  }

  function drawFaces() {
    const box = $("faces");
    const items = [];
    if (choice && choice.kind === "upload") items.push(faceButton(T("Your uploaded picture"), choice.data, true, () => {}));
    // Editing: the picture the profile has now comes first, and keeping it
    // sends no picture at all (so one still waiting to appear is not lost).
    if (profile && (mode === "edit" || (choice && choice.kind === "keep"))) {
      const on = !!choice && choice.kind === "keep";
      const label = profile.picture_pending === true ? T("Keep my uploaded picture (it appears once a machine has connected)") : T("Keep my current picture");
      items.push(faceButton(label, profile.avatar, on, () => pick({ kind: "keep" })));
    }
    faceSeeds.forEach((seed, i) => {
      const on = !!choice && choice.kind === "face" && choice.seed === seed;
      items.push(faceButton(T("Drawn face {n}", { n: i + 1 }), `face:${seed}`, on, () => pick({ kind: "face", seed })));
    });
    box.replaceChildren(...items);
    if (!box.querySelector('[aria-checked="true"]') && items[0]) items[0].tabIndex = 0;
  }

  function pick(next) {
    choice = next;
    set("pic-err", "");
    drawFaces();
    const on = $("faces").querySelector('[aria-checked="true"]');
    if (on && document.activeElement && $("faces").contains(document.activeElement)) on.focus();
  }

  function shuffleFaces(keepSeed) {
    faceSeeds = Array.from({ length: 5 }, randomSeed);
    if (keepSeed) faceSeeds[0] = keepSeed;
    if (!choice || choice.kind === "face") choice = { kind: "face", seed: faceSeeds[0] };
    drawFaces();
  }

  function readAsDataUrl(file) {
    return new Promise((resolve, reject) => {
      const fr = new FileReader();
      fr.onload = () => resolve(String(fr.result));
      fr.onerror = () => reject(new Error("The picture could not be read."));
      fr.readAsDataURL(file);
    });
  }
  function readAsText(file) {
    return new Promise((resolve, reject) => {
      const fr = new FileReader();
      fr.onload = () => resolve(String(fr.result));
      fr.onerror = () => reject(new Error("The file could not be read."));
      fr.readAsText(file);
    });
  }
  async function decodePicture(file) {
    if (window.createImageBitmap) {
      try {
        return await createImageBitmap(file);
      } catch {
        /* fall through to an <img> */
      }
    }
    const url = await readAsDataUrl(file);
    return new Promise((resolve, reject) => {
      const img = new Image();
      img.onload = () => resolve(img);
      img.onerror = () => reject(new Error("This file is not a picture the browser can open."));
      img.src = url;
    });
  }

  /** A picture file as a 160 x 160 WebP (JPEG where WebP cannot be written), under the size limit. */
  async function fitPicture(file) {
    if (!/^image\//.test(file.type || "")) throw new Error("That file is not a picture. Use a PNG, JPEG or WebP.");
    if (file.size > 25 * 1024 * 1024) throw new Error("That picture is very large. Use one under 25 MB.");
    const src = await decodePicture(file);
    const w = src.width || src.naturalWidth;
    const h = src.height || src.naturalHeight;
    if (!w || !h) throw new Error("This file is not a picture the browser can open.");
    const side = Math.min(w, h);
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 160;
    const ctx = canvas.getContext("2d");
    ctx.fillStyle = "#0e141f";
    ctx.fillRect(0, 0, 160, 160);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(src, (w - side) / 2, (h - side) / 2, side, side, 0, 0, 160, 160);
    if (src.close) src.close();
    for (const type of ["image/webp", "image/jpeg"]) {
      for (const q of [0.86, 0.72, 0.58, 0.44, 0.3, 0.18]) {
        const url = canvas.toDataURL(type, q);
        if (!url.startsWith(`data:${type};base64,`)) break; // this browser cannot write the type
        if (url.length <= AVATAR_MAX) return url;
      }
    }
    throw new Error("That picture could not be made small enough. Try another one.");
  }
  // --- steps ----------------------------------------------------------------------

  const STEPS = 4;
  const OS_NAMES = { macos: "macOS", windows: "Windows", linux: "Linux" };
  const nickOf = () => checkNickname($("nick").value).value;

  function nextLabel() {
    if (step === 2 && mode === "edit") return T("Save");
    return T("Continue");
  }

  function goto(n, focus) {
    step = Math.max(1, Math.min(STEPS, n));
    for (let i = 1; i <= STEPS; i++) show(`step-${i}`, i === step);
    for (const li of $("progress").children) {
      const s = Number(li.dataset.step);
      li.classList.toggle("done", s < step);
      if (s === step) li.setAttribute("aria-current", "step");
      else li.removeAttribute("aria-current");
    }
    // Editing touches only the name and the picture.
    $("progress").classList.toggle("hidden", mode === "edit");
    set("step-count", T("Step {step} of {total}: {title}", { step: step, total: STEPS, title: T($(`step-${step}`).dataset.title) }));
    set("form-err", "");
    show("prev", step > 1 && step < STEPS ? true : step === 1 && mode === "edit");
    $("prev").textContent = step === 1 && mode === "edit" ? T("Cancel") : T("Back");
    show("next", step < STEPS);
    show("finish", step === STEPS);
    $("next").textContent = nextLabel();
    $("info").open = false;
    for (const box of document.querySelectorAll("[data-info]")) box.classList.toggle("hidden", Number(box.dataset.info) !== step);
    if (step === 2 && !faceSeeds.length) shuffleFaces(null);
    if (step >= 3) {
      drawDownloads();
      drawInstall();
      startPolling();
    } else stopPolling();
    if (step === 4) drawThanks();
    if (focus !== false) {
      const h = $(`step-${step}`).querySelector(".cw-h");
      if (h) h.focus({ preventScroll: true });
      window.scrollTo(0, 0);
    }
  }

  function setBusy(on, label) {
    busy = on;
    $("next").disabled = on;
    $("next").textContent = on ? label || T("One moment…") : nextLabel();
    $("wizard").setAttribute("aria-busy", String(on));
  }

  function nickError(text) {
    set("nick-err", text);
    $("nick").setAttribute("aria-invalid", "true");
  }

  /** Step 1: only checks the name here; the pool sees it with the picture. */
  function submitName() {
    const nick = checkNickname($("nick").value);
    if (!nick.ok) {
      nickError(T(nick.error));
      $("nick").focus();
      return;
    }
    set("nick-err", "");
    $("nick").removeAttribute("aria-invalid");
    goto(2);
  }

  async function ensureWallet() {
    if (wallet) return;
    const pair = await crypto.subtle.generateKey(ED, true, ["sign", "verify"]);
    const pub = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
    const pkcs8 = new Uint8Array(await crypto.subtle.exportKey("pkcs8", pair.privateKey));
    const fresh = { pub_hex: hex(pub), key: await lockedKey(pkcs8) };
    await keyStore.put(fresh);
    wallet = fresh;
    secret = { pkcs8_b64: b64(pkcs8), created: new Date().toISOString() };
    pkcs8.fill(0);
  }

  /** Step 2: publish the name and the picture, signed by the browser's key. */
  async function submitProfile() {
    const nick = checkNickname($("nick").value);
    if (!nick.ok) {
      goto(1);
      nickError(T(nick.error));
      return;
    }
    setBusy(true, mode === "edit" ? T("Saving…") : T("One moment…"));
    try {
      await ensureWallet();
      const payload = { nickname: nick.value };
      // An unchanged picture is left out of the request: the hub keeps it.
      if (!choice || choice.kind !== "keep") payload.avatar = currentAvatar();
      const r = await signedFetch("PUT", payload);
      if (!r.ok) {
        const text = await errorText(r);
        if (r.status === 409 || (r.status === 400 && /nick|name/i.test(text))) {
          goto(1);
          nickError(text);
          $("nick").focus();
        } else if (r.status === 400) set("pic-err", text);
        else set("form-err", text);
        return;
      }
      profile = await r.json().catch(() => null);
      rememberMe(wallet.pub_hex);
      if (mode === "edit") {
        setBusy(false);
        showBack(T("Saved."));
        return;
      }
      setBusy(false);
      goto(3);
    } catch (e) {
      set("form-err", e && e.name === "TypeError" ? T("Can't reach the pool right now. Check your connection and try again.") : T("Something went wrong: {msg}.", { msg: e && e.message ? e.message : T("unknown error") }));
    } finally {
      if (busy) setBusy(false);
    }
  }

  // --- step 3: download -----------------------------------------------------------

  const mb = (b) => `${(b / 2 ** 20).toFixed(0)} MB`;
  const PLAT_NOTE = { macos: "Apple silicon", windows: "Windows 10 and 11", linux: "Background service" };

  function drawDownloads() {
    for (const k of Object.keys(OS_NAMES)) {
      const box = document.querySelector(`[data-plat="${k}"]`);
      box.classList.toggle("mine", k === os);
      const d = downloads && downloads[k];
      const link = d && typeof d.link === "string" && d.link.startsWith("/download/") ? d.link : `/download/${k}`;
      $(`dl-${k}`).href = link;
      set(`meta-${k}`, d && d.bytes ? `${T(PLAT_NOTE[k])} · ${mb(d.bytes)}` : T(PLAT_NOTE[k]));
    }
    // On a phone: the app runs on a computer, so say where to go.
    if (/iphone|ipad|android/i.test(navigator.userAgent)) set("dl-sub", T("The app runs on a computer. Open llm.meshkore.com/contribute there to download it."));
    // The detected system first on a phone-width screen.
    const mine = document.querySelector(`[data-plat="${os}"]`);
    if (mine && mine.parentNode.firstElementChild !== mine) mine.parentNode.prepend(mine);
  }

  function drawOsTabs() {
    for (const box of document.querySelectorAll("[data-os-tabs]")) {
      const had = box.contains(document.activeElement);
      box.replaceChildren(
        ...Object.keys(OS_NAMES).map((k) => {
          const b = document.createElement("button");
          b.type = "button";
          b.setAttribute("role", "tab");
          b.setAttribute("aria-selected", String(k === os));
          b.tabIndex = k === os ? 0 : -1;
          b.dataset.os = k;
          b.textContent = OS_NAMES[k];
          return b;
        })
      );
      if (had) box.querySelector('[aria-selected="true"]').focus();
    }
  }

  function drawInstall() {
    drawOsTabs();
    const w = wallet ? walletId(wallet.pub_hex) : "mkw_…";
    set("install-how", os === "windows" ? T("Paste this in PowerShell") : os === "macos" ? T("Paste this in Terminal") : T("Paste this in a terminal"));
    set("install-cmd", installCommand(os, w, { headless: $("headless").checked }));
    show("headless-row", os === "macos");
    set(
      "install-note",
      os === "macos"
        ? T("Installs the MeshKore LLM app (Apple silicon Macs). Terminal is in Applications, Utilities.")
        : os === "windows"
          ? T("Installs the MeshKore LLM app. To open PowerShell: press the Windows key, type PowerShell, press Enter.")
          : T("On Linux it runs as a background service, with no window.")
    );
    set("link-cmd", linkCommand(os, w));
  }

  // --- step 4: thanks, and the live check -----------------------------------------

  function drawThanks() {
    if (connected) return;
    const nick = (profile && typeof profile.nickname === "string" && profile.nickname) || nickOf();
    set("done-title", nick ? T("Thanks, {nick}!", { nick: nick }) : T("Thank you!"));
    const mine = choice && choice.kind === "upload" ? choice.data : profile ? profile.avatar : currentAvatar();
    if (A() && wallet) $("done-avatar").replaceChildren(A().ring(A().render(mine, wallet.pub_hex, 120), false));
    show("backup-line", !!secret);
  }

  function stopPolling() {
    if (poll) clearInterval(poll);
    poll = null;
  }

  function startPolling() {
    if (poll || connected || !wallet) return;
    baseline = new Set(((profile && profile.machines) || []).map((m) => m && m.id));
    pollCount = 0;
    pollStart = Date.now();
    poll = setInterval(checkOnce, 5000);
    checkOnce();
  }

  async function checkOnce() {
    if (document.hidden || connected) return;
    try {
      const p = await fetchProfile();
      pollCount += 1;
      if (p) {
        profile = p;
        const fresh = (p.machines || []).filter((m) => m && !baseline.has(m.id));
        if (fresh.length) return celebrate(p, fresh[0]);
      }
      set("check-title", Date.now() - pollStart > 180000 ? T("Still waiting for your computer. Is the app open?") : T("Waiting for your computer…"));
    } catch {
      set("check-title", T("Can't reach the pool right now. Still trying."));
    }
  }

  function celebrate(p, machine) {
    connected = true;
    stopPolling();
    if (step !== 4) goto(4);
    const nick = typeof p.nickname === "string" && p.nickname ? p.nickname : T("friend");
    set("done-title", T("You're in, {nick}!", { nick: nick }));
    const name = machine && typeof machine.name === "string" && machine.name ? machine.name : T("Your computer");
    set("done-sub", T("{name} is helping the pool now. You earn credits while it helps.", { name: name }));
    $("check").classList.add("ok");
    set("check-title", T("Connected"));
    const mine = choice && choice.kind === "upload" ? choice.data : p.avatar;
    if (A()) $("done-avatar").replaceChildren(A().ring(A().render(mine, wallet.pub_hex, 120), true));
    $("finish").href = myPage();
    $("finish").textContent = T("See my page");
    show("prev", false);
  }

  function downloadBackup() {
    if (!secret) return;
    const f = backupFile(wallet.pub_hex, secret.pkcs8_b64, secret.created);
    const url = URL.createObjectURL(new Blob([f.text], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = f.name;
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10000);
    set("backup-state", T("Saved as {file}. Keep it private.", { file: f.name }));
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }

  // --- returning visitor ------------------------------------------------------------

  function showBack(message) {
    stopPolling();
    show("wizard", false);
    show("back", true);
    flash(message || "");
    const p = profile || {};
    const nick = typeof p.nickname === "string" && p.nickname ? p.nickname : "";
    set("back-title", nick ? T("Welcome back, {nick}", { nick: nick }) : T("Welcome back"));
    if (A()) $("back-avatar").replaceChildren(A().ring(A().render(p.avatar, wallet.pub_hex, 120), !!p.online));
    const n = (p.machines || []).length;
    let line = n ? (n === 1 ? T("1 computer is helping the pool.") : T("{n} computers are helping the pool.", { n: n })) : T("No computer of yours is connected right now.");
    if (p.listed === false) line += " " + T("You appear in the list once one connects.");
    set("back-state", line);
    $("back-page").href = myPage();
    $("back-title").focus({ preventScroll: true });
  }

  function showWizard(at, asMode) {
    mode = asMode || "new";
    show("back", false);
    show("wizard", true);
    flash("");
    const p = profile;
    if (p && typeof p.nickname === "string" && (mode === "edit" || at > 1)) $("nick").value = p.nickname;
    if (p && (mode === "edit" || at > 2)) choice = { kind: "keep" };
    else if (choice && choice.kind === "keep" && !p) choice = null;
    faceSeeds = [];
    connected = false;
    $("check").classList.remove("ok");
    set("done-sub", T("Open the app you downloaded. Your computer joins the pool by itself."));
    $("finish").href = "/people";
    $("finish").textContent = T("See who is in");
    goto(at, false);
  }

  async function importBackup(file) {
    set("form-err", "");
    try {
      const parsed = parseBackup(await readAsText(file));
      const key = await lockedKey(unb64(parsed.pkcs8_b64));
      // The secret must belong to the public key the file names.
      const pub = await crypto.subtle.importKey("raw", unhex(parsed.pub_hex), ED, true, ["verify"]);
      const probe = crypto.getRandomValues(new Uint8Array(32));
      const sig = await crypto.subtle.sign(ED, key, probe);
      if (!(await crypto.subtle.verify(ED, pub, sig, probe))) throw new Error("That file is damaged: its key does not match.");
      await keyStore.put({ pub_hex: parsed.pub_hex, key });
      wallet = { pub_hex: parsed.pub_hex, key };
      secret = null;
      rememberMe(wallet.pub_hex);
      await enter(T("Welcome back. Your key file worked."));
    } catch (e) {
      set("form-err", e && e.message && /backup|wallet|file|key/i.test(e.message) ? T(e.message) : T("That file could not be used."));
    }
  }

  /** Decide what a visitor with a wallet sees first. */
  async function enter(message) {
    try {
      profile = await fetchProfile();
    } catch {
      profile = null;
    }
    if (profile) showBack(message);
    else {
      showWizard(1, "new");
      flash(message || "");
    }
  }

  // --- wiring -----------------------------------------------------------------------

  async function boot() {
    if (!(await ed25519Works())) {
      show("unsupported", true);
      show("wizard", false);
      return;
    }
    $("wizard").addEventListener("submit", (e) => {
      e.preventDefault();
      if (busy) return;
      if (step === 1) submitName();
      else if (step === 2) submitProfile();
      else if (step < STEPS) goto(step + 1);
    });
    $("prev").addEventListener("click", () => {
      if (busy) return;
      if (step === 1 && mode === "edit") showBack("");
      else goto(step - 1);
    });
    $("nick").addEventListener("input", () => {
      set("nick-err", "");
      $("nick").removeAttribute("aria-invalid");
    });
    $("shuffle").addEventListener("click", () => {
      if (choice && choice.kind === "face") choice = null;
      shuffleFaces(null);
    });
    $("upload").addEventListener("click", () => $("file").click());
    $("file").addEventListener("change", async () => {
      const file = $("file").files && $("file").files[0];
      $("file").value = "";
      if (!file) return;
      set("pic-err", "");
      try {
        pick({ kind: "upload", data: await fitPicture(file) });
      } catch (e) {
        set("pic-err", e && e.message ? T(e.message) : T("That picture could not be used."));
      }
    });
    // Arrow keys move between the faces, as a radio group does.
    $("faces").addEventListener("keydown", (e) => {
      const d = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
      if (!d) return;
      const all = Array.from($("faces").children);
      const i = all.indexOf(document.activeElement);
      if (i < 0) return;
      e.preventDefault();
      const next = all[(i + d + all.length) % all.length];
      next.focus();
      next.click();
    });
    $("backup-download").addEventListener("click", downloadBackup);
    $("import").addEventListener("click", () => $("import-file").click());
    $("import-file").addEventListener("change", () => {
      const file = $("import-file").files && $("import-file").files[0];
      $("import-file").value = "";
      if (file) importBackup(file);
    });
    document.addEventListener("click", async (e) => {
      const b = e.target.closest ? e.target.closest("[data-clip]") : null;
      if (b) {
        const was = b.textContent;
        b.textContent = (await copyText($(b.dataset.clip).textContent)) ? T("Copied") : T("Copy failed");
        setTimeout(() => (b.textContent = was), 1500);
        return;
      }
      const t = e.target.closest ? e.target.closest("[data-os]") : null;
      if (t) {
        os = t.dataset.os;
        drawInstall();
      }
    });
    document.addEventListener("keydown", (e) => {
      const t = e.target.closest ? e.target.closest("[data-os]") : null;
      if (!t || (e.key !== "ArrowRight" && e.key !== "ArrowLeft")) return;
      e.preventDefault();
      const keys = Object.keys(OS_NAMES);
      os = keys[(keys.indexOf(os) + (e.key === "ArrowRight" ? 1 : keys.length - 1)) % keys.length];
      drawInstall();
    });
    $("headless").addEventListener("change", drawInstall);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden && poll) checkOnce();
    });

    $("back-edit").addEventListener("click", () => {
      showWizard(1, "edit");
      $("nick").focus();
    });
    $("back-add").addEventListener("click", () => showWizard(3, "new"));
    $("back-delete").addEventListener("click", async () => {
      if (!window.confirm(T("Delete your profile? Your nickname and picture leave the list. Your computers keep helping, as \"Anonymous\"."))) return;
      try {
        const r = await signedFetch("DELETE");
        if (!r.ok && r.status !== 404) throw new Error(await errorText(r));
        profile = null;
        $("nick").value = "";
        choice = null;
        showWizard(1, "new");
        flash(T("Your profile was deleted."));
      } catch (e) {
        flash(e && e.name !== "TypeError" && e.message ? e.message : T("Can't reach the pool right now. Nothing was deleted."));
      }
    });
    $("forget").addEventListener("click", async () => {
      if (!window.confirm(T("Forget your profile on this browser? You will not be able to change it again from here."))) return;
      try {
        await keyStore.del();
      } catch {
        flash(T("The browser refused. Clear this site's data in the browser settings."));
        return;
      }
      wallet = null;
      secret = null;
      profile = null;
      rememberMe("");
      $("nick").value = "";
      choice = null;
      showWizard(1, "new");
      flash(T("Done. This browser no longer knows your profile."));
    });

    fetch("/pool/v1/downloads")
      .then((r) => (r.ok ? r.json() : null))
      .then((v) => {
        downloads = v && typeof v === "object" ? v : null;
        if (step >= 3) drawDownloads();
      })
      .catch(() => {});

    try {
      const kept = await keyStore.get();
      if (kept && typeof kept.pub_hex === "string" && /^[0-9a-f]{64}$/.test(kept.pub_hex) && kept.key) wallet = { pub_hex: kept.pub_hex, key: kept.key };
    } catch {
      /* no stored key: a fresh start */
    }
    if (wallet) {
      rememberMe(wallet.pub_hex);
      await enter("");
    } else showWizard(1, "new");
  }

  boot();
})();

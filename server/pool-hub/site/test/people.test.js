// node --test server/pool-hub/site/test/
// The contributors section and the join wizard without a browser: the pure
// helpers of people.js, contribute.js and avatars.js.
"use strict";
const test = require("node:test");
const assert = require("node:assert");
const { webcrypto } = require("node:crypto");
// The page loads T() from /i18n.js; outside a browser it returns the English text.
globalThis.T ??= (s, v) => { let o = s; if (v) for (const k in v) o = o.split("{" + k + "}").join(String(v[k])); return o; };
const {
  fmtCompact, fmtGB, fmtDuration, fmtSpeed, shortModel, poolSummary, sortContributors, ranking, displayName, profileHref, standIns,
} = require("../people.js");
const {
  hex, unhex, b64, unb64, canonicalString, sha256Hex, signHeader, checkNickname, detectOS, installCommand, linkCommand, backupFile, parseBackup,
} = require("../contribute.js");
const { faceSvg, traits, resolve } = require("../avatars.js");

const person = (id, online, stats, extra = {}) => Object.assign({ id, nickname: id, online, stats }, extra);
const PEOPLE = [
  person("off-rich", false, { earned: 900, spent: 5, tokens_served: 9000, online_secs_30d: 100 }),
  person("on-poor", true, { earned: 10, spent: 0, tokens_served: 50, online_secs_30d: 7200 }),
  person("on-rich", true, { earned: 500, spent: 40, tokens_served: 700, online_secs_30d: 3600 }),
  person("idle", false, { earned: 0, spent: 0, tokens_served: 0, online_secs_30d: 0 }),
];

test("numbers read like a person would say them", () => {
  assert.strictEqual(fmtCompact(0), "0");
  assert.strictEqual(fmtCompact(9999), "9,999");
  assert.strictEqual(fmtCompact(12345), "12.3K");
  assert.strictEqual(fmtCompact(1000000), "1M");
  assert.strictEqual(fmtCompact(20810799), "20.8M");
  assert.strictEqual(fmtCompact(3523977304), "3.52B");
  assert.strictEqual(fmtCompact("x"), "–");
  assert.strictEqual(fmtGB(81278480998), "81");
  assert.strictEqual(fmtGB(3400000000), "3.4");
  assert.strictEqual(fmtGB(null), "0");
  assert.strictEqual(fmtDuration(0), "0 min");
  assert.strictEqual(fmtDuration(45 * 60), "45 min");
  assert.strictEqual(fmtDuration(4 * 3600 + 12 * 60), "4 h 12 min");
  assert.strictEqual(fmtDuration(226000), "2 d 14 h");
  assert.strictEqual(fmtSpeed(41.5), "41.5");
  assert.strictEqual(fmtSpeed(null), "–");
  assert.strictEqual(shortModel("Qwen3.6 35B-A3B (Q8_0)"), "Qwen3.6 35B");
});

test("the strip is online first, then by credits earned", () => {
  assert.deepStrictEqual(sortContributors(PEOPLE).map((c) => c.id), ["on-rich", "on-poor", "off-rich", "idle"]);
  assert.deepStrictEqual(sortContributors(null), []);
  assert.deepStrictEqual(sortContributors([null, { nickname: "no id" }]), [], "rows without an id are dropped");
});

test("a ranking sorts by its own figure, skips zero rows and scales the bars to the leader", () => {
  const time = ranking(PEOPLE, "time");
  assert.deepStrictEqual(time.map((r) => r.contributor.id), ["on-poor", "on-rich", "off-rich"], "idle has nothing: not listed");
  assert.deepStrictEqual(time.map((r) => r.rank), [1, 2, 3]);
  assert.strictEqual(time[0].share, 1);
  assert.strictEqual(time[1].share, 0.5);
  assert.strictEqual(time[0].text, "2 h");
  assert.deepStrictEqual(ranking(PEOPLE, "earned").map((r) => r.contributor.id), ["off-rich", "on-rich", "on-poor"]);
  assert.deepStrictEqual(ranking(PEOPLE, "spent").map((r) => r.contributor.id), ["on-rich", "off-rich"]);
  assert.strictEqual(ranking(PEOPLE, "tokens", 1).length, 1, "the limit cuts the list");
  // Negative control: an unknown figure ranks nobody, and no stats means no row.
  assert.deepStrictEqual(ranking(PEOPLE, "nope"), []);
  assert.deepStrictEqual(ranking([{ id: "x" }], "earned"), []);
});

test("names, links and empty seats", () => {
  assert.strictEqual(displayName({ id: "abcdef123456", nickname: "ana" }), "ana");
  assert.strictEqual(displayName({ id: "abcdef123456", nickname: "Anonymous", anonymous: true }), "Anonymous abcdef");
  assert.strictEqual(displayName({ id: "abcdef123456", nickname: "Anonymous e9b0", anonymous: true }), "Anonymous e9b0");
  assert.strictEqual(profileHref("ab12"), "/wallet/ab12");
  assert.strictEqual(profileHref("a/b"), "/wallet/a%2Fb");
  assert.strictEqual(standIns(4).length, 3, "4 real people: 3 offline stand-ins fill 7 places");
  assert.strictEqual(standIns(6).length, 1);
  assert.strictEqual(standIns(7).length, 0, "a full row needs no stand-in");
  assert.strictEqual(standIns(0).length, 3, "never more than 3");
  assert.strictEqual(standIns("junk").length, 3);
});

test("the pool in one sentence", () => {
  const s = poolSummary({ state: "serving", model_name: "Qwen3.6 35B-A3B (Q8_0)", nodes_online: 4, nodes_lending: 4 });
  assert.strictEqual(s.cls, "ok");
  assert.strictEqual(s.line, "4 machines are running Qwen3.6 35B right now.");
  assert.match(poolSummary({ state: "serving", model_name: "M", nodes_online: 1, nodes_lending: 1 }).line, /^1 machine is running M/);
  assert.strictEqual(poolSummary({ state: "loading", model_name: "M", nodes_lending: 2 }).cls, "warn");
  assert.match(poolSummary({ state: "idle", nodes_online: 0 }).line, /No machine is online/);
  assert.match(poolSummary({ state: "idle", nodes_online: 1, waiting_model_name: "Big (Q4)" }).line, /waiting for more memory to run Big\./);
  assert.strictEqual(poolSummary(undefined).cls, "idle");
});

test("the signed text is exactly the six lines of the contract", async () => {
  const empty = await sha256Hex(new Uint8Array(0));
  assert.strictEqual(empty, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
  assert.strictEqual(canonicalString("delete", "/pool/v1/profile", empty, 1796470073, "00112233aabbccdd"), `MK1\nDELETE\n/pool/v1/profile\n${empty}\n1796470073\n00112233aabbccdd`);
  assert.strictEqual(hex(unhex("00ff10")), "00ff10");
  assert.strictEqual(b64(unb64("AAEC/w==")), "AAEC/w==");
  assert.throws(() => unhex("zz"));
});

test("a MeshKore-Sig header verifies against the public key, and only for that request", async () => {
  const pair = await webcrypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"]);
  const pubHex = hex(new Uint8Array(await webcrypto.subtle.exportKey("raw", pair.publicKey)));
  const body = new TextEncoder().encode(JSON.stringify({ nickname: "ana", avatar: "face:ana" }));
  const header = await signHeader(pair.privateKey, pubHex, "PUT", "/pool/v1/profile", body, 1796470073, "00112233aabbccdd");
  const [v, pub, ts, nonce, sig] = header.split(" ");
  assert.strictEqual(v, "v1");
  assert.strictEqual(hex(unb64(pub)), pubHex);
  assert.strictEqual(unb64(pub).length, 32);
  assert.strictEqual(unb64(sig).length, 64);
  assert.strictEqual(ts, "1796470073");
  assert.strictEqual(nonce, "00112233aabbccdd");
  const verify = async (method, bytes) => {
    const text = canonicalString(method, "/pool/v1/profile", await sha256Hex(bytes), ts, nonce);
    return webcrypto.subtle.verify({ name: "Ed25519" }, pair.publicKey, unb64(sig), new TextEncoder().encode(text));
  };
  assert.strictEqual(await verify("PUT", body), true);
  // Negative controls: another body or another method does not verify.
  assert.strictEqual(await verify("PUT", new TextEncoder().encode("{}")), false);
  assert.strictEqual(await verify("DELETE", body), false);
  // Without a given nonce each request gets its own: 16 hex characters.
  const a = (await signHeader(pair.privateKey, pubHex, "DELETE", "/pool/v1/profile", new Uint8Array(0))).split(" ");
  const b = (await signHeader(pair.privateKey, pubHex, "DELETE", "/pool/v1/profile", new Uint8Array(0))).split(" ");
  assert.match(a[3], /^[0-9a-f]{16}$/);
  assert.notStrictEqual(a[3], b[3]);
});

test("nicknames follow the hub's rules", () => {
  assert.deepStrictEqual(checkNickname("  ana  "), { ok: true, value: "ana", error: "" });
  assert.strictEqual(checkNickname("Ana B. 2_x-y").ok, true);
  assert.strictEqual(checkNickname("a".repeat(20)).ok, true);
  for (const bad of ["", " ", "a", "a".repeat(21), "_ana", ".ana", "an@", "añá", "<b>x</b>", "Admin", "meshkore", "ROOT"]) {
    assert.strictEqual(checkNickname(bad).ok, false, `"${bad}" is refused`);
    assert.ok(checkNickname(bad).error.length > 0);
  }
});

test("the commands carry the wallet, per system", () => {
  const w = "mkw_" + "ab".repeat(32);
  assert.strictEqual(installCommand("macos", w), `curl -fsSL https://llm.meshkore.com/install.sh | sh -s -- --wallet ${w}`);
  assert.strictEqual(installCommand("macos", w, { headless: true }), `curl -fsSL https://llm.meshkore.com/install.sh | sh -s -- --wallet ${w} --headless`);
  assert.strictEqual(installCommand("linux", w, { headless: true }), `curl -fsSL https://llm.meshkore.com/install.sh | sh -s -- --wallet ${w}`, "Linux is headless already");
  assert.strictEqual(installCommand("windows", w), `$env:MESHKORE_WALLET='${w}'; irm https://llm.meshkore.com/install.ps1 | iex`);
  assert.strictEqual(linkCommand("linux", w), `curl -s -X POST http://127.0.0.1:17080/control/wallet -H 'content-type: application/json' -d '{"wallet":"${w}"}'`);
  assert.strictEqual(linkCommand("windows", w), `irm -Method Post http://127.0.0.1:17080/control/wallet -ContentType application/json -Body '{"wallet":"${w}"}'`);
  assert.strictEqual(detectOS("Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "Win32"), "windows");
  assert.strictEqual(detectOS("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", "MacIntel"), "macos");
  assert.strictEqual(detectOS("Mozilla/5.0 (X11; Linux x86_64)", "Linux x86_64"), "linux");
});

test("a backup file round-trips, and a broken one is refused in plain words", () => {
  const pub = "0f".repeat(32);
  const f = backupFile(pub, "QUJD", "2026-12-05T00:00:00.000Z");
  assert.strictEqual(f.name, "meshkore-wallet-0f0f0f0f.json");
  assert.deepStrictEqual(JSON.parse(f.text), { wallet: "mkw_" + pub, public_hex: pub, secret_pkcs8_b64: "QUJD", created: "2026-12-05T00:00:00.000Z" });
  assert.deepStrictEqual(parseBackup(f.text), { pub_hex: pub, pkcs8_b64: "QUJD" });
  assert.throws(() => parseBackup("not json"), /not a wallet backup/);
  assert.throws(() => parseBackup(JSON.stringify({ wallet: "mkw_" + pub, public_hex: pub })), /key is missing/);
  assert.throws(() => parseBackup(JSON.stringify({ wallet: "mkw_" + "00".repeat(32), public_hex: pub, secret_pkcs8_b64: "QUJD" })), /damaged/);
});

test("a face is the same for one seed, differs between seeds, and carries no inline style", () => {
  assert.strictEqual(faceSvg("ana", 40), faceSvg("ana", 40));
  assert.deepStrictEqual(traits("ana"), traits("ana"));
  const seen = new Set(Array.from({ length: 40 }, (_, i) => faceSvg("seed" + i, 40)));
  assert.ok(seen.size >= 38, "different seeds give different faces");
  const svg = faceSvg('"><script>alert(1)</script>', 120);
  assert.ok(!/style=|<script|onload=/i.test(svg), "a seed never reaches the markup");
  assert.match(svg, /^<svg [^>]*width="120" height="120"/);
});

test("an avatar value is a face, an own-origin picture, or falls back to the face of the id", () => {
  assert.deepStrictEqual(resolve("face:ana", "id1"), { kind: "face", seed: "ana" });
  assert.deepStrictEqual(resolve(null, "id1"), { kind: "face", seed: "id1" });
  assert.deepStrictEqual(resolve("/pool/v1/avatar/ab12?v=3", "id1"), { kind: "img", src: "/pool/v1/avatar/ab12?v=3" });
  assert.strictEqual(resolve("data:image/webp;base64,AAAA", "id1").kind, "img");
  // Negative controls: other origins, scripts, SVG data and oversized data are not loaded.
  for (const bad of ["https://evil.example/a.png", "//evil.example/a.png", "javascript:alert(1)", "data:image/svg+xml;base64,AAAA", "/pool/v1/avatar/../../x", "data:image/png;base64," + "A".repeat(60001)]) {
    assert.deepStrictEqual(resolve(bad, "id1"), { kind: "face", seed: "id1" }, bad.slice(0, 40));
  }
});

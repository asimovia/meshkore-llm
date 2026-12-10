// SEO80 · every string a page script passes to T() has a Spanish entry with
// the same {placeholders}.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const SITE = path.join(__dirname, "..");
const DICT = path.join(SITE, "i18n");

function loadDicts() {
  const w = { MK_ES: {} };
  for (const f of fs.readdirSync(DICT).filter((f) => f.endsWith(".js") && f !== "core.js")) {
    new Function("window", fs.readFileSync(path.join(DICT, f), "utf8"))(w);
  }
  return w.MK_ES;
}

function keysOf(src) {
  const keys = new Set();
  const re = /\bT\(\s*(["'`])((?:\\.|(?!\1)[^\\])*)\1/g;
  let m;
  while ((m = re.exec(src))) {
    if (m[1] === "`" && m[2].includes("${")) throw new Error("T() with a template literal: " + m[2]);
    keys.add(new Function("return " + m[1] + m[2] + m[1])());
  }
  return keys;
}

const placeholders = (s) => (s.match(/\{[a-zA-Z0-9_]+\}/g) || []).sort().join(",");

test("every T() key is translated, with its placeholders", () => {
  const es = loadDicts();
  const used = new Set();
  for (const f of fs.readdirSync(SITE).filter((f) => f.endsWith(".js"))) {
    for (const k of keysOf(fs.readFileSync(path.join(SITE, f), "utf8"))) {
      used.add(k);
      assert.ok(Object.prototype.hasOwnProperty.call(es, k), `${f}: no Spanish for ${JSON.stringify(k)}`);
      assert.equal(placeholders(es[k]), placeholders(k), `${f}: placeholders differ for ${JSON.stringify(k)}`);
    }
  }
  // Keys passed to T() through a variable (e.g. an error caught and shown)
  // are not visible here, so unused entries are allowed; placeholders still match.
  for (const [k, v] of Object.entries(es)) assert.equal(placeholders(v), placeholders(k), `placeholders differ for ${JSON.stringify(k)}`);
});

// Avatars for contributors: window.MKAvatar.
//
//   MKAvatar.render(avatar, id, sizePx) -> element (inline <svg> or <img>)
//   MKAvatar.ring(el, online)           -> same element, with the online ring
//   MKAvatar.placeholder(sizePx)        -> the empty seat
//
// `avatar` is "face:<seed>" (a face drawn here, always the same for one
// seed), a same-origin picture URL "/pool/v1/avatar/<id>?v=<n>", a raster
// data URL (the wizard's own preview), or null (the face of `id`).
// The page's CSP forbids inline styles: the drawing uses SVG attributes only
// and the size and shape are set through the element's style object.
(function (root) {
  "use strict";

  const SKIN = ["#ffdfc4", "#f7cfa6", "#eab98a", "#d9a06b", "#c08552", "#a0673d", "#7d4b2a", "#5c3620"];
  const HAIR = ["#17120f", "#2e211a", "#4a3020", "#6f4526", "#a4632e", "#c98a3c", "#e6c98a", "#b9c0c8", "#e2607b", "#4a9fe0", "#8266dc", "#2fb59b"];
  const BG = ["#fbbf24", "#34d399", "#2dd4bf", "#9c90d8", "#5b8fd6", "#e58a7f", "#f472b6", "#a3e635", "#38bdf8", "#fb923c", "#c084fc", "#facc15"];
  const SHIRT = ["#1f2937", "#0f766e", "#3730a3", "#9d174d", "#92400e", "#065f46", "#1d4ed8", "#f1f5f9", "#6d28d9", "#b91c1c"];
  const HAIR_STYLES = ["short", "side", "long", "curly", "bun", "bald", "bob", "spiky"];
  const INK = "#1b1420";

  // xmur3 string hash feeding mulberry32: small, stable, well spread.
  function rng(seed) {
    const s = String(seed);
    let h = 1779033703 ^ s.length;
    for (let i = 0; i < s.length; i++) {
      h = Math.imul(h ^ s.charCodeAt(i), 3432918353);
      h = (h << 13) | (h >>> 19);
    }
    let a = (h ^= h >>> 16) >>> 0;
    return function () {
      a = (a + 0x6d2b79f5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  function shade(hex, f) {
    const n = parseInt(hex.slice(1), 16);
    const c = (v) => Math.max(0, Math.min(255, Math.round(f < 0 ? v * (1 + f) : v + (255 - v) * f)));
    const r = c(n >> 16), g = c((n >> 8) & 255), b = c(n & 255);
    return "#" + ((1 << 24) | (r << 16) | (g << 8) | b).toString(16).slice(1);
  }

  /** The choices one seed makes. Pure: the same seed gives the same face. */
  function traits(seed) {
    const r = rng(seed);
    const pick = (a) => a[Math.floor(r() * a.length)];
    const bg = pick(BG);
    let shirt = pick(SHIRT);
    const skin = pick(SKIN);
    const hair = pick(HAIR);
    const style = pick(HAIR_STYLES);
    const eyes = pick(["dot", "dot", "round", "happy", "round"]);
    const mouth = pick(["smile", "smile", "grin", "smirk", "open"]);
    const a = r();
    const accessory = a < 0.16 ? "glasses" : a < 0.26 ? "square" : a < 0.33 ? "shades" : a < 0.42 ? "headphones" : a < 0.5 ? "beanie" : a < 0.56 ? "earring" : "none";
    const f = r();
    const face = f < 0.14 ? "beard" : f < 0.22 ? "moustache" : f < 0.36 ? "freckles" : "none";
    const blush = r() < 0.55;
    const brows = pick(["soft", "flat", "raised"]);
    const hat = pick(BG);
    if (shirt === "#f1f5f9" && bg === "#facc15") shirt = "#1f2937";
    return { bg, shirt, skin, hair, style, eyes, mouth, accessory, face, blush, brows, hat: hat === bg ? "#f1f5f9" : hat };
  }

  function hairBack(t) {
    const h = t.hair;
    if (t.style === "long") return `<path d="M25 72C20 40 29 14 50 14s30 26 25 58c-1 6-9 6-9 0V40H34v32c0 6-8 6-9 0z" fill="${h}"/>`;
    if (t.style === "bob") return `<path d="M26 60C21 32 33 14 50 14s29 18 24 46c-1 5-8 5-8 0V40H34v20c0 5-7 5-8 0z" fill="${h}"/>`;
    if (t.style === "curly")
      return `<g fill="${h}"><circle cx="32" cy="33" r="9.5"/><circle cx="41" cy="23" r="10"/><circle cx="53" cy="20" r="10.5"/><circle cx="63" cy="25" r="9.5"/><circle cx="69" cy="35" r="8.5"/><circle cx="29" cy="43" r="7"/><circle cx="71" cy="45" r="7"/></g>`;
    if (t.style === "bun") return `<circle cx="50" cy="14" r="8.5" fill="${h}"/>`;
    return "";
  }

  function hairFront(t) {
    const h = t.hair;
    if (t.accessory === "beanie") {
      return (
        `<path d="M29 37C28 19 39 12 50 12s22 7 21 25z" fill="${t.hat}"/>` +
        `<rect x="27.5" y="31" width="45" height="8" rx="4" fill="${shade(t.hat, -0.22)}"/>` +
        `<circle cx="50" cy="10.5" r="4.5" fill="${shade(t.hat, 0.35)}"/>`
      );
    }
    switch (t.style) {
      case "short":
        return `<path d="M29.5 43C27 23 39 16 50 16s23 7 20.5 27C67 35 61 30 50 30s-17 5-20.5 13z" fill="${h}"/>`;
      case "side":
        return `<path d="M29.5 44C27 24 39 15.5 51 16c12 .5 22 9 19.5 28-2-7-6-11.5-11-13.5C52 36 39 37 32 34c-1.5 3-2 6.5-2.5 10z" fill="${h}"/>`;
      case "long":
        return `<path d="M30 42C28 22 40 16 50 16s22 6 20 26c-3-7-8-12-13-14-6 5-17 8-27 14z" fill="${h}"/>`;
      case "curly":
        return `<path d="M30.5 39C32 27 41 23.5 50 23.5S68 27 69.5 39C63 32 56 30.5 50 30.5S37 32 30.5 39z" fill="${h}"/>`;
      case "bun":
        return `<path d="M29.5 42C27.5 24 39 17 50 17s22.5 7 20.5 25C66 33 60 29.5 50 29.5S34 33 29.5 42z" fill="${h}"/>`;
      case "bob":
        return `<path d="M29.5 42C27.5 23 39 16 50 16s22.5 7 20.5 26C65 36 57 34 50 34s-15 2-20.5 8z" fill="${h}"/>`;
      case "spiky":
        return `<path d="M30 40l1-13 5 6 1-13 6 9 3-14 5 13 5-12 3 13 6-8 1 12 4-5 .5 12C65 33 58 30 50 30s-15 3-20 10z" fill="${h}"/>`;
      default:
        return "";
    }
  }

  function eyes(t) {
    if (t.accessory === "shades") return "";
    if (t.eyes === "happy")
      return `<g fill="none" stroke="${INK}" stroke-width="2.2" stroke-linecap="round"><path d="M38.5 46.5q3.5-4 7 0"/><path d="M54.5 46.5q3.5-4 7 0"/></g>`;
    if (t.eyes === "round")
      return (
        `<g fill="#fff"><ellipse cx="42" cy="45.5" rx="4" ry="4.3"/><ellipse cx="58" cy="45.5" rx="4" ry="4.3"/></g>` +
        `<g fill="${INK}"><circle cx="42.6" cy="46" r="2.3"/><circle cx="58.6" cy="46" r="2.3"/></g>` +
        `<g fill="#fff"><circle cx="43.5" cy="45" r=".8"/><circle cx="59.5" cy="45" r=".8"/></g>`
      );
    return `<g fill="${INK}"><circle cx="42" cy="45.5" r="2.5"/><circle cx="58" cy="45.5" r="2.5"/></g><g fill="#fff"><circle cx="42.9" cy="44.6" r=".8"/><circle cx="58.9" cy="44.6" r=".8"/></g>`;
  }

  function brows(t) {
    if (t.accessory === "shades" || t.accessory === "beanie") return "";
    const c = t.style === "bald" ? shade(t.skin, -0.5) : shade(t.hair, -0.25);
    const d =
      t.brows === "flat" ? ["M38 39.5h8", "M54 39.5h8"] : t.brows === "raised" ? ["M38 39q4-3.5 8-1", "M54 38q4-2.5 8 1"] : ["M38 40q4-2.5 8-.5", "M54 39.5q4-2 8 .5"];
    return `<g fill="none" stroke="${c}" stroke-width="1.8" stroke-linecap="round"><path d="${d[0]}"/><path d="${d[1]}"/></g>`;
  }

  function mouth(t) {
    const dark = "#4a1620";
    if (t.mouth === "grin") return `<path d="M42.5 55.5h15c0 5-3.5 8-7.5 8s-7.5-3-7.5-8z" fill="${dark}"/><path d="M44 55.5h12v2.2H44z" fill="#fff"/>`;
    if (t.mouth === "open") return `<ellipse cx="50" cy="58.5" rx="4" ry="3.6" fill="${dark}"/>`;
    if (t.mouth === "smirk") return `<path d="M44.5 58q6 3.5 11.5-2" fill="none" stroke="${dark}" stroke-width="2.2" stroke-linecap="round"/>`;
    return `<path d="M43 56q7 7.5 14 0" fill="none" stroke="${dark}" stroke-width="2.2" stroke-linecap="round"/>`;
  }

  function faceExtras(t) {
    const h = t.style === "bald" ? shade(t.hair, 0.08) : t.hair;
    if (t.face === "beard") return `<path d="M30.5 48c1 20 11 24.5 19.5 24.5S68.5 68 69.5 48c-3 8-7 9.5-12 8.5-3-2-12-2-15 0-5 1-9-.5-12-8.5z" fill="${h}"/>`;
    if (t.face === "moustache") return `<path d="M41.5 55.5q4.5-4.5 8.5-1 4-3.5 8.5 1-4.5 2.5-8.5 .8-4 1.7-8.5-.8z" fill="${h}"/>`;
    if (t.face === "freckles") {
      const c = shade(t.skin, -0.28);
      return `<g fill="${c}"><circle cx="36.5" cy="50.5" r=".8"/><circle cx="39.5" cy="52" r=".8"/><circle cx="37.5" cy="53.5" r=".8"/><circle cx="63.5" cy="50.5" r=".8"/><circle cx="60.5" cy="52" r=".8"/><circle cx="62.5" cy="53.5" r=".8"/></g>`;
    }
    return "";
  }

  function accessory(t) {
    switch (t.accessory) {
      case "glasses":
        return `<g fill="#fff" fill-opacity=".14" stroke="${INK}" stroke-width="1.8"><circle cx="42" cy="45.5" r="6.5"/><circle cx="58" cy="45.5" r="6.5"/></g><path d="M48.5 45q1.5-1.2 3 0M35.5 45l-4.5-1.5M64.5 45l4.5-1.5" fill="none" stroke="${INK}" stroke-width="1.8" stroke-linecap="round"/>`;
      case "square":
        return `<g fill="#fff" fill-opacity=".14" stroke="${INK}" stroke-width="1.8"><rect x="35" y="40" width="13.5" height="10.5" rx="3"/><rect x="51.5" y="40" width="13.5" height="10.5" rx="3"/></g><path d="M48.5 44.5h3M35 44l-4-1M65 44l4-1" fill="none" stroke="${INK}" stroke-width="1.8" stroke-linecap="round"/>`;
      case "shades":
        return `<g fill="${INK}"><rect x="34" y="40" width="14.5" height="10.5" rx="4.5"/><rect x="51.5" y="40" width="14.5" height="10.5" rx="4.5"/></g><path d="M48 43.5h4M34 43.5l-3.5-1M66 43.5l3.5-1" fill="none" stroke="${INK}" stroke-width="2" stroke-linecap="round"/><path d="M37 43l4-1.5M54.5 43l4-1.5" stroke="#fff" stroke-opacity=".45" stroke-width="1.2" stroke-linecap="round"/>`;
      case "headphones":
        return `<path d="M28.5 46C27 20 39 12 50 12s23 8 21.5 34" fill="none" stroke="#e5e7eb" stroke-width="3.2" stroke-linecap="round"/><g fill="${t.hat}"><rect x="23.5" y="39" width="9" height="15" rx="4.5"/><rect x="67.5" y="39" width="9" height="15" rx="4.5"/></g>`;
      case "earring":
        return `<circle cx="30.3" cy="52.5" r="1.9" fill="#fcd34d"/>`;
      default:
        return "";
    }
  }

  /** The face of one seed as SVG markup. No style attributes, no ids. */
  function faceSvg(seed, size) {
    const t = traits(seed);
    const px = Math.max(8, Math.round(Number(size) || 40));
    const skinDark = shade(t.skin, -0.16);
    const parts = [
      `<rect width="100" height="100" fill="${t.bg}"/>`,
      `<circle cx="78" cy="20" r="34" fill="#fff" fill-opacity=".16"/>`,
      `<circle cx="12" cy="88" r="30" fill="#000" fill-opacity=".07"/>`,
      hairBack(t),
      `<path d="M13 101c0-17 16-25 37-25s37 8 37 25z" fill="${t.shirt}"/>`,
      `<path d="M42 62h16v15c0 5-16 5-16 0z" fill="${skinDark}"/>`,
      `<path d="M40.5 76.5q9.5 9 19 0-2.5-2-9.5-2t-9.5 2z" fill="${t.skin}"/>`,
      `<g fill="${t.skin}"><circle cx="30.5" cy="47" r="4.3"/><circle cx="69.5" cy="47" r="4.3"/></g>`,
      `<path d="M30 42c0-15 9-21.5 20-21.5S70 27 70 42c0 16-8.5 26-20 26S30 58 30 42z" fill="${t.skin}"/>`,
      t.blush ? `<g fill="#ff5d6c" fill-opacity=".2"><circle cx="37" cy="53" r="4"/><circle cx="63" cy="53" r="4"/></g>` : "",
      faceExtras(t),
      `<path d="M49 49.5q.5 3 3 2" fill="none" stroke="${shade(t.skin, -0.3)}" stroke-width="1.5" stroke-linecap="round"/>`,
      mouth(t),
      eyes(t),
      brows(t),
      hairFront(t),
      accessory(t),
    ];
    return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="${px}" height="${px}" role="img" aria-hidden="true" focusable="false">${parts.join("")}</svg>`;
  }

  const RASTER = /^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/]+=*$/;
  const PICTURE_URL = /^\/pool\/v1\/avatar\/[A-Za-z0-9_]+(\?v=[0-9]+)?$/;

  /** What an `avatar` value asks for: {kind:"img",src} or {kind:"face",seed}. */
  function resolve(avatar, id) {
    if (typeof avatar === "string") {
      if (PICTURE_URL.test(avatar)) return { kind: "img", src: avatar };
      if (avatar.length <= 60000 && RASTER.test(avatar)) return { kind: "img", src: avatar };
      if (avatar.startsWith("face:") && avatar.length > 5 && avatar.length <= 200) return { kind: "face", seed: avatar.slice(5) };
    }
    return { kind: "face", seed: String(id || "anonymous") };
  }

  function shape(el, px) {
    el.style.width = px + "px";
    el.style.height = px + "px";
    el.style.borderRadius = "50%";
    el.style.display = "block";
    el.style.flex = "none";
    el.style.objectFit = "cover";
    el.style.background = "#0e141f";
    el.classList.add("mk-avatar");
    return el;
  }

  function faceElement(seed, px) {
    // Our own markup, built from the palette above: no outside text in it.
    const doc = new DOMParser().parseFromString(faceSvg(seed, px), "image/svg+xml");
    return shape(document.importNode(doc.documentElement, true), px);
  }

  function render(avatar, id, sizePx) {
    const px = Math.max(8, Math.round(Number(sizePx) || 40));
    const what = resolve(avatar, id);
    if (what.kind === "face") return faceElement(what.seed, px);
    const img = document.createElement("img");
    img.alt = "";
    img.width = px;
    img.height = px;
    img.decoding = "async";
    img.loading = "lazy";
    // A picture that fails to load falls back to the face of the id.
    img.addEventListener("error", () => {
      const face = faceElement(String(id || "anonymous"), px);
      face.style.boxShadow = img.style.boxShadow;
      for (const c of img.classList) face.classList.add(c);
      img.replaceWith(face);
    }, { once: true });
    img.src = what.src;
    return shape(img, px);
  }

  /** The ring around an avatar: green when online, grey when not. */
  function ring(el, online) {
    el.classList.toggle("mk-on", !!online);
    el.classList.toggle("mk-off", !online);
    el.style.boxShadow = online ? "0 0 0 2px #030712, 0 0 0 4px #34d399, 0 0 14px rgba(52,211,153,.45)" : "0 0 0 2px #030712, 0 0 0 4px #3a4350";
    return el;
  }

  /** The empty seat: a dashed outline with a plus. */
  function placeholder(sizePx) {
    const px = Math.max(8, Math.round(Number(sizePx) || 40));
    const svg =
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="${px}" height="${px}" aria-hidden="true" focusable="false">` +
      `<circle cx="50" cy="50" r="47" fill="#0e141f" stroke="#2dd4bf" stroke-opacity=".7" stroke-width="2.5" stroke-dasharray="7 7"/>` +
      `<circle cx="50" cy="41" r="13" fill="#2dd4bf" fill-opacity=".16"/><path d="M24 86c2-17 13-24 26-24s24 7 26 24" fill="#2dd4bf" fill-opacity=".16"/>` +
      `<path d="M50 38v24M38 50h24" stroke="#2dd4bf" stroke-width="5" stroke-linecap="round"/></svg>`;
    const doc = new DOMParser().parseFromString(svg, "image/svg+xml");
    const el = shape(document.importNode(doc.documentElement, true), px);
    el.style.background = "transparent";
    return el;
  }

  const api = { render, ring, placeholder, faceSvg, traits, resolve };
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root && typeof root.document !== "undefined") root.MKAvatar = api;
})(typeof window !== "undefined" ? window : globalThis);

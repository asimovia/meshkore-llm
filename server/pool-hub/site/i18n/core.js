// SEO80 · the hub site in English and Spanish (W15). Served as the first part
// of /i18n.js, loaded in <head> before every page script.
//   T("text")                → the Spanish string on /es pages, else the text
//   T("{n} machines", {n: 3}) → placeholders filled after the lookup
// Dictionaries live in site/i18n/<page>.js as Object.assign(MK_ES, {...}).
// A click on a [data-setlang] link stores the choice in the mk_lang cookie,
// scoped to .meshkore.com so it holds on meshkore.com and every subdomain.
(function () {
  var es = document.documentElement.lang === "es";
  window.MK_LANG = es ? "es" : "en";
  window.MK_ES = window.MK_ES || {};
  window.T = function (s, v) {
    var o = (es && Object.prototype.hasOwnProperty.call(window.MK_ES, s)) ? window.MK_ES[s] : s;
    if (v) for (var k in v) o = o.split("{" + k + "}").join(String(v[k]));
    return o;
  };
  window.MK_NUM = function (n) { return Number(n).toLocaleString(es ? "es-ES" : "en-US"); };
  document.addEventListener("click", function (e) {
    var a = e.target && e.target.closest && e.target.closest("a[data-setlang]");
    if (!a) return;
    var d = /(^|\.)meshkore\.com$/.test(location.hostname) ? ";domain=.meshkore.com" : "";
    document.cookie = "mk_lang=" + a.getAttribute("data-setlang") + ";path=/;max-age=31536000;samesite=lax" + d;
  }, true);
})();

//! SEO80 · the hub's human pages in English (default) and Spanish (`/es/...`).
//!
//! Same policy as meshkore.com (workflow W15), checked against the same cases
//! (`site/i18n/vectors.json`, a copy of `webapp/tests/i18n-vectors.json`):
//!   · the language is decided here, before any HTML is sent;
//!   · only a human on the root page (`/`) is moved, by a 302 with
//!     `Vary: Accept-Language, Cookie`, when the `mk_lang` cookie or the top
//!     Accept-Language says Spanish — crawlers and `/es` never move;
//!   · each twin has its own URL, `<html lang>`, canonical and hreflang
//!     en / es / x-default=en, and both are in `/sitemap.xml`;
//!   · agent-facing paths (`/docs`, `/llms.txt`, `/join`, `/pool/v1/*`,
//!     scripts) have no twin and are never touched.

use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

pub const SITE: &str = "https://llm.meshkore.com";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Es => "es",
        }
    }
}

/// English pages with a Spanish twin at `/es` + path (`/` ↔ `/es`).
pub const PAGES: &[&str] = &["/", "/people", "/dashboard", "/cluster", "/try", "/contribute", "/get"];
/// Per-entity pages: twins too, but kept out of the sitemap.
pub const PREFIXES: &[&str] = &["/node/", "/wallet/"];

fn has_twin(en_path: &str) -> bool {
    PAGES.contains(&en_path) || PREFIXES.iter().any(|p| en_path.starts_with(p) && en_path.len() > p.len())
}

pub fn lang_of(path: &str) -> Lang {
    if path == "/es" || path.starts_with("/es/") { Lang::Es } else { Lang::En }
}

pub fn es_of(en_path: &str) -> String {
    if en_path == "/" { "/es".into() } else { format!("/es{en_path}") }
}

pub fn en_of(es_path: &str) -> String {
    match es_path.strip_prefix("/es") {
        Some("") => "/".into(),
        Some(rest) => rest.into(),
        None => es_path.into(),
    }
}

/// The other-language path, when the page has a twin.
pub fn twin_of(path: &str) -> Option<String> {
    match lang_of(path) {
        Lang::En => has_twin(path).then(|| es_of(path)),
        Lang::Es => {
            let en = en_of(path);
            has_twin(&en).then_some(en)
        }
    }
}

/// "es" only when a Spanish tag is the top-ranked Accept-Language.
pub fn preferred_lang(accept_language: Option<&str>) -> Lang {
    let Some(al) = accept_language else { return Lang::En };
    let (mut best, mut best_q) = (String::new(), -1.0_f32);
    for part in al.split(',') {
        let mut it = part.trim().split(';');
        let tag = it.next().unwrap_or("").trim();
        if tag.is_empty() {
            continue;
        }
        let mut q = 1.0_f32;
        for p in it {
            if let Some(v) = p.trim().strip_prefix("q=") {
                q = v.trim().parse().unwrap_or(0.0);
            }
        }
        if q > best_q {
            best = tag.to_ascii_lowercase();
            best_q = q;
        }
    }
    if best == "es" || best.starts_with("es-") { Lang::Es } else { Lang::En }
}

pub fn read_cookie(cookie: Option<&str>) -> Option<Lang> {
    for c in cookie.unwrap_or("").split(';') {
        match c.trim() {
            "mk_lang=es" => return Some(Lang::Es),
            "mk_lang=en" => return Some(Lang::En),
            _ => {}
        }
    }
    None
}

const BOT_MARKS: &[&str] = &[
    "bot", "crawl", "spider", "slurp", "bingpreview", "facebookexternalhit", "embedly", "preview",
    "headless", "lighthouse", "curl", "wget", "python", "httpx", "go-http", "node-fetch", "axios", "java/",
];

pub fn is_bot(user_agent: Option<&str>) -> bool {
    match user_agent {
        None => true,
        Some(ua) => {
            let ua = ua.to_ascii_lowercase();
            BOT_MARKS.iter().any(|m| ua.contains(m))
        }
    }
}

/// Where a human on an English page should go instead, or None to stay.
pub fn lang_redirect(path: &str, accept_language: Option<&str>, cookie: Option<&str>, user_agent: Option<&str>) -> Option<String> {
    // Only the root entry redirects (operator decision, 2026-12-10): a deep
    // link keeps the language it was shared in; the switcher is one click away.
    if path != "/" || is_bot(user_agent) {
        return None;
    }
    let want = read_cookie(cookie).unwrap_or_else(|| preferred_lang(accept_language));
    (want == Lang::Es).then(|| es_of(path))
}

/// Edge of the site router: the redirect, and `Vary` on every paired page.
pub async fn lang_routing(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let paired = (req.method() == Method::GET || req.method() == Method::HEAD) && twin_of(&path).is_some();
    if paired {
        let h = req.headers();
        let get = |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok());
        if let Some(to) = lang_redirect(&path, get(header::ACCEPT_LANGUAGE), get(header::COOKIE), get(header::USER_AGENT)) {
            let loc = match req.uri().query() {
                Some(q) => format!("{to}?{q}"),
                None => to,
            };
            return (
                StatusCode::FOUND,
                [
                    (header::LOCATION, loc),
                    (header::VARY, "Accept-Language, Cookie".to_string()),
                    (header::CACHE_CONTROL, "private, no-store".to_string()),
                ],
            )
                .into_response();
        }
    }
    let mut resp = next.run(req).await;
    if paired {
        resp.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Language, Cookie"));
    }
    resp
}

/// One page in one language: `<html lang>`, canonical, hreflang, the string
/// table (`/i18n.js`), the visible switcher, and — on Spanish pages — same-site
/// links pointed at their Spanish twins.
pub fn localize(html: &str, path: &str, i18n_js: &str) -> String {
    let lang = lang_of(path);
    let en = if lang == Lang::Es { en_of(path) } else { path.to_string() };
    let es = es_of(&en);
    let indexable = PAGES.contains(&en.as_str());
    let mut head = String::new();
    if indexable {
        let own = if lang == Lang::Es { &es } else { &en };
        head.push_str(&format!("<link rel=\"canonical\" href=\"{SITE}{own}\">\n"));
        head.push_str(&format!("<link rel=\"alternate\" hreflang=\"en\" href=\"{SITE}{en}\">\n"));
        head.push_str(&format!("<link rel=\"alternate\" hreflang=\"es\" href=\"{SITE}{es}\">\n"));
        head.push_str(&format!("<link rel=\"alternate\" hreflang=\"x-default\" href=\"{SITE}{en}\">\n"));
        head.push_str(&format!(
            "<meta property=\"og:locale\" content=\"{}\">\n",
            if lang == Lang::Es { "es_ES" } else { "en_US" }
        ));
    }
    head.push_str(&format!("<script src=\"{i18n_js}\"></script>\n</head>"));
    // Both languages, "EN | ES": the current one marked, the other a link.
    let (other, title, href) = match lang {
        Lang::En => ("es", "Ver en español", es.as_str()),
        Lang::Es => ("en", "View in English", en.as_str()),
    };
    let link = format!(
        "<a href=\"{href}\" hreflang=\"{other}\" lang=\"{other}\" data-setlang=\"{other}\" title=\"{title}\">{}</a>",
        other.to_uppercase()
    );
    let current = format!(
        "<strong aria-current=\"true\" style=\"color:inherit\">{}</strong>",
        lang.code().to_uppercase()
    );
    let (first, second) = if lang == Lang::En { (current, link) } else { (link, current) };
    let switch = format!(
        "<span class=\"langsw\" role=\"group\" aria-label=\"{}\">{first} <span aria-hidden=\"true\">|</span> {second}</span>",
        if lang == Lang::Es { "Idioma" } else { "Language" }
    );
    let mut out = html
        .replacen("<html lang=\"en\">", &format!("<html lang=\"{}\">", lang.code()), 1)
        .replacen("</head>", &head, 1);
    if lang == Lang::Es {
        out = localize_links(&out);
    }
    // After the links: the switcher's English href must stay English.
    out.replace("<!--LANGSWITCH-->", &switch)
}

/// `href="/x"` → `href="/es/x"` for every same-site page that has a twin.
fn localize_links(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(i) = rest.find("href=\"/") {
        out.push_str(&rest[..i + 6]);
        rest = &rest[i + 6..];
        let end = rest.find('"').unwrap_or(rest.len());
        let url = &rest[..end];
        let (p, tail) = url.split_at(url.find(['?', '#']).unwrap_or(url.len()));
        if lang_of(p) == Lang::En && has_twin(p) {
            out.push_str(&es_of(p));
            out.push_str(tail);
        } else {
            out.push_str(url);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Both languages of every indexable page, with their alternates.
pub fn sitemap() -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );
    for en in PAGES.iter().filter(|p| **p != "/cluster") {
        let es = es_of(en);
        let alts = format!(
            "<xhtml:link rel=\"alternate\" hreflang=\"en\" href=\"{SITE}{en}\"/><xhtml:link rel=\"alternate\" hreflang=\"es\" href=\"{SITE}{es}\"/><xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"{SITE}{en}\"/>"
        );
        s.push_str(&format!("<url><loc>{SITE}{en}</loc>{alts}</url>\n<url><loc>{SITE}{es}</loc>{alts}</url>\n"));
    }
    s.push_str("</urlset>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
    const GOOGLEBOT: &str = "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)";

    /// The cases every MeshKore surface must pass (copy of the webapp's).
    /// Its redirect cases use meshkore.com paths; here "/faq" and "/llm"
    /// stand for any page with a twin and "/directory" for one without.
    #[test]
    fn shared_vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../site/i18n/vectors.json")).unwrap();
        for c in v["preferred"].as_array().unwrap() {
            let want = if c[1] == "es" { Lang::Es } else { Lang::En };
            assert_eq!(preferred_lang(c[0].as_str()), want, "{c}");
        }
        let map = |p: &str| match p {
            "/faq" => "/try".to_string(),
            "/llm" => "/people".to_string(),
            "/directory" => "/docs".to_string(),
            other => other.to_string(),
        };
        for c in v["redirect"].as_array().unwrap() {
            let path = map(c["path"].as_str().unwrap());
            let ua = match c["ua"].as_str() {
                Some("human") => Some(CHROME),
                Some("bot") => Some(GOOGLEBOT),
                _ => None,
            };
            let want = c["to"].as_str().map(|t| if t == "/es" { t.to_string() } else { format!("/es{}", map(&t[3..])) });
            assert_eq!(lang_redirect(&path, c["al"].as_str(), c["cookie"].as_str(), ua), want, "{c}");
        }
    }

    #[test]
    fn agent_paths_never_paired() {
        for p in ["/docs", "/docs/index.md", "/llms.txt", "/join", "/pool/v1/stats", "/install.sh", "/app.js", "/i18n.js"] {
            assert!(twin_of(p).is_none(), "{p}");
            assert_eq!(lang_redirect(p, Some("es"), None, Some(CHROME)), None, "{p}");
        }
        assert_eq!(twin_of("/node/abc").as_deref(), Some("/es/node/abc"));
        assert_eq!(twin_of("/es").as_deref(), Some("/"));
        assert!(twin_of("/node/").is_none());
    }

    #[test]
    fn a_spanish_page_says_so() {
        let html = "<html lang=\"en\">\n<head><title>x</title></head><body><a href=\"/try\">t</a><a href=\"/docs/index.md\">d</a><a href=\"/people#top\">p</a><footer><!--LANGSWITCH--></footer></body></html>";
        let es = localize(html, "/es/try", "/i18n.js?v=1");
        assert!(es.contains("<html lang=\"es\">"));
        assert!(es.contains("rel=\"canonical\" href=\"https://llm.meshkore.com/es/try\""));
        assert!(es.contains("hreflang=\"x-default\" href=\"https://llm.meshkore.com/try\""));
        assert!(es.contains("<a href=\"/es/try\">t</a>") && es.contains("<a href=\"/docs/index.md\">") && es.contains("href=\"/es/people#top\""));
        assert!(es.contains("<a href=\"/try\" hreflang=\"en\" lang=\"en\" data-setlang=\"en\""), "switcher goes back to English: {es}");
        let en = localize(html, "/try", "/i18n.js?v=1");
        assert!(en.contains("<html lang=\"en\">") && en.contains("data-setlang=\"es\"") && en.contains("<a href=\"/try\">t</a>"));
        // Per-entity pages are paired but not indexable: no canonical, no hreflang.
        assert!(!localize(html, "/es/node/abc", "/i18n.js").contains("hreflang=\"x-default\""));
    }

    #[test]
    fn sitemap_lists_both_languages() {
        let s = sitemap();
        assert!(s.contains("<loc>https://llm.meshkore.com/es/try</loc>") && s.contains("<loc>https://llm.meshkore.com/</loc>"));
        assert!(!s.contains("/node/") && !s.contains("/docs"));
    }
}

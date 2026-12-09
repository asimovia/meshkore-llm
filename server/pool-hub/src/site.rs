//! Public site: live dashboard and Markdown docs, compiled into the binary.
//!
//! Docs are served as `text/markdown` so an agent can read them with one
//! GET; `/llms.txt` lists them. The dashboard is static HTML plus one script
//! that reads `/pool/v1/events`.

use crate::AppState;
use axum::extract::Path;
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;

const INDEX_HTML: &str = include_str!("../site/index.html");
const APP_JS: &str = include_str!("../site/app.js");
const STYLE_CSS: &str = include_str!("../site/style.css");
const LLMS_TXT: &str = include_str!("../site/llms.txt");
const TRY_HTML: &str = include_str!("../site/try.html");
const TRY_JS: &str = include_str!("../site/try.js");
const TRY_CSS: &str = include_str!("../site/try.css");
const ACCOUNT_HTML: &str = include_str!("../site/account.html");
const ACCOUNT_JS: &str = include_str!("../site/account.js");
const ACCOUNT_CSS: &str = include_str!("../site/account.css");
const GET_HTML: &str = include_str!("../site/get.html");
const GET_JS: &str = include_str!("../site/get.js");
const INSTALL_SH: &str = include_str!("../site/install.sh");
const INSTALL_PS1: &str = include_str!("../site/install.ps1");
const JOIN_AGENT_MD: &str = include_str!("../site/docs/join-agent.md");
const PEOPLE_JS: &str = include_str!("../site/people.js");
const PEOPLE_CSS: &str = include_str!("../site/people.css");
const AVATARS_JS: &str = include_str!("../site/avatars.js");
const CONTRIBUTE_HTML: &str = include_str!("../site/contribute.html");
const PEOPLE_HTML: &str = include_str!("../site/people.html");
const DASHBOARD_HTML: &str = include_str!("../site/dashboard.html");
const CONTRIBUTE_JS: &str = include_str!("../site/contribute.js");
const CONTRIBUTE_CSS: &str = include_str!("../site/contribute.css");

/// The install scripts with the release key's public half put in: one
/// source of truth, `shared/pool/release-key.pub`, for the node, the
/// scripts and the docs (POOL40).
/// The dashboard page with its script and stylesheet named by content, so
/// a browser never runs an old `app.js` against a new hub after a deploy.
static INDEX_VERSIONED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    // FNV-1a over both assets: stable, no dependency.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in APP_JS.bytes().chain(STYLE_CSS.bytes()).chain(PEOPLE_JS.bytes()).chain(PEOPLE_CSS.bytes()).chain(AVATARS_JS.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    INDEX_HTML.replace("@ASSETS@", &format!("{:012x}", h & 0xffff_ffff_ffff))
});

/// The people page: everyone, and the rankings (llm-11).
static PEOPLE_VERSIONED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in PEOPLE_JS.bytes().chain(PEOPLE_CSS.bytes()).chain(STYLE_CSS.bytes()).chain(AVATARS_JS.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    PEOPLE_HTML.replace("@ASSETS@", &format!("{:012x}", h & 0xffff_ffff_ffff))
});

/// The pool dashboard: the technical view, on a page of its own (llm-11).
static DASHBOARD_VERSIONED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in APP_JS.bytes().chain(STYLE_CSS.bytes()).chain(PEOPLE_CSS.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    DASHBOARD_HTML.replace("@ASSETS@", &format!("{:012x}", h & 0xffff_ffff_ffff))
});

/// The join wizard (POOL77), its assets named by content like the dashboard's.
static CONTRIBUTE_VERSIONED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in CONTRIBUTE_JS.bytes().chain(CONTRIBUTE_CSS.bytes()).chain(STYLE_CSS.bytes()).chain(PEOPLE_CSS.bytes()).chain(AVATARS_JS.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    CONTRIBUTE_HTML.replace("@ASSETS@", &format!("{:012x}", h & 0xffff_ffff_ffff))
});

static INSTALL_SH_KEYED: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| INSTALL_SH.replace("@RELEASE_KEY@", hyverk_pool::release::RELEASE_KEY_HEX));
static INSTALL_PS1_KEYED: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| INSTALL_PS1.replace("@RELEASE_KEY@", hyverk_pool::release::RELEASE_KEY_HEX));
static JOIN_AGENT_KEYED: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| JOIN_AGENT_MD.replace("@RELEASE_KEY@", hyverk_pool::release::RELEASE_KEY_HEX));

const DOCS: &[(&str, &str)] = &[
    ("index.md", include_str!("../site/docs/index.md")),
    ("join.md", include_str!("../site/docs/join.md")),
    ("join-agent.md", JOIN_AGENT_MD),
    ("use.md", include_str!("../site/docs/use.md")),
    ("security.md", include_str!("../site/docs/security.md")),
    ("credits.md", include_str!("../site/docs/credits.md")),
    ("agent.md", include_str!("../site/docs/agent.md")),
    ("protocol.md", include_str!("../site/docs/protocol.md")),
    ("faq.md", include_str!("../site/docs/faq.md")),
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { page(INDEX_VERSIONED.as_str()) }))
        .route("/people", get(|| async { page(PEOPLE_VERSIONED.as_str()) }))
        .route("/dashboard", get(|| async { page(DASHBOARD_VERSIONED.as_str()) }))
        .route("/cluster", get(|| async { page(DASHBOARD_VERSIONED.as_str()) }))
        .route("/try", get(|| async { asset("text/html; charset=utf-8", TRY_HTML) }))
        .route("/contribute", get(|| async { page(CONTRIBUTE_VERSIONED.as_str()) }))
        .route("/contribute.js", get(|| async { asset("text/javascript; charset=utf-8", CONTRIBUTE_JS) }))
        .route("/contribute.css", get(|| async { asset("text/css; charset=utf-8", CONTRIBUTE_CSS) }))
        .route("/people.js", get(|| async { asset("text/javascript; charset=utf-8", PEOPLE_JS) }))
        .route("/people.css", get(|| async { asset("text/css; charset=utf-8", PEOPLE_CSS) }))
        .route("/avatars.js", get(|| async { asset("text/javascript; charset=utf-8", AVATARS_JS) }))
        .route("/try.js", get(|| async { asset("text/javascript; charset=utf-8", TRY_JS) }))
        // One machine's or one wallet's balance (pool-trust-and-balance A2).
        .route("/node/{id}", get(|| async { asset("text/html; charset=utf-8", ACCOUNT_HTML) }))
        .route("/wallet/{id}", get(|| async { asset("text/html; charset=utf-8", ACCOUNT_HTML) }))
        .route("/account.js", get(|| async { asset("text/javascript; charset=utf-8", ACCOUNT_JS) }))
        .route("/account.css", get(|| async { asset("text/css; charset=utf-8", ACCOUNT_CSS) }))
        .route("/get", get(|| async { asset("text/html; charset=utf-8", GET_HTML) }))
        .route("/get.js", get(|| async { asset("text/javascript; charset=utf-8", GET_JS) }))
        .route("/app.js", get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }))
        .route("/style.css", get(|| async { asset("text/css; charset=utf-8", STYLE_CSS) }))
        .route("/try.css", get(|| async { asset("text/css; charset=utf-8", TRY_CSS) }))
        .route("/llms.txt", get(|| async { asset("text/plain; charset=utf-8", LLMS_TXT) }))
        .route("/install.sh", get(|| async { owned("text/plain; charset=utf-8", INSTALL_SH_KEYED.as_str()) }))
        .route("/install.ps1", get(|| async { owned("text/plain; charset=utf-8", INSTALL_PS1_KEYED.as_str()) }))
        .route("/join", get(|| async { owned("text/markdown; charset=utf-8", JOIN_AGENT_KEYED.as_str()) }))
        .route("/release-key.pub", get(|| async { owned("text/plain; charset=utf-8", hyverk_pool::release::RELEASE_KEY_HEX) }))
        .route("/docs", get(|| async { doc("index.md") }))
        .route("/docs/", get(|| async { doc("index.md") }))
        .route("/docs/{file}", get(|Path(file): Path<String>| async move { doc(&file) }))
        .route("/health", get(|| async { "ok" }))
        .layer(middleware::from_fn(security_headers))
}

fn doc(file: &str) -> Response {
    if file == "join-agent.md" {
        return owned("text/markdown; charset=utf-8", JOIN_AGENT_KEYED.as_str());
    }
    match DOCS.iter().find(|(name, _)| *name == file) {
        Some((_, body)) => asset("text/markdown; charset=utf-8", body),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// The dashboard page itself is never cached: it names the current assets.
fn page(body: &str) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], body.to_string()).into_response()
}

fn owned(content_type: &'static str, body: &str) -> Response {
    ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "public, max-age=300")], body.to_string()).into_response()
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "public, max-age=300")],
        body,
    )
        .into_response()
}

async fn security_headers(req: axum::extract::Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
             connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scripts and the agent doc carry the release key the node trusts,
    /// and nothing is left to fill in. Negative control: the raw sources
    /// still have the placeholder, so the replacement is what puts it there.
    #[test]
    fn served_scripts_carry_the_release_key() {
        let key = hyverk_pool::release::RELEASE_KEY_HEX;
        for (name, raw, served) in [
            ("install.sh", INSTALL_SH, INSTALL_SH_KEYED.as_str()),
            ("install.ps1", INSTALL_PS1, INSTALL_PS1_KEYED.as_str()),
            ("join-agent.md", JOIN_AGENT_MD, JOIN_AGENT_KEYED.as_str()),
        ] {
            assert!(raw.contains("@RELEASE_KEY@"), "{name}: placeholder in the source");
            assert!(!served.contains("@RELEASE_KEY@") && served.contains(key), "{name}: key put in");
            // The served script must accept its own key: a guard that
            // compares against the placeholder would be rewritten to the
            // key itself and refuse every install (seen live on v70).
            assert_eq!(served.matches(key).count(), 1, "{name}: the key appears once, never inside a guard");
        }
        assert!(INSTALL_SH_KEYED.contains("TEAM_ID=\"L8N2VZD89J\""));
        assert!(INSTALL_SH.starts_with("#!/bin/sh\n"));
    }

    /// The dashboard's own logic (frame merging, the feed watchdog) runs
    /// under node when it is installed; skipped otherwise.
    #[test]
    fn the_page_names_its_assets_by_content() {
        assert!(DASHBOARD_HTML.contains("/app.js?v=@ASSETS@"), "placeholder in the source");
        assert!(!DASHBOARD_VERSIONED.contains("@ASSETS@") && DASHBOARD_VERSIONED.contains("/app.js?v="));
        for page in [INDEX_VERSIONED.as_str(), PEOPLE_VERSIONED.as_str(), CONTRIBUTE_VERSIONED.as_str()] {
            assert!(!page.contains("@ASSETS@"), "every placeholder filled");
        }
        // One page, one job: the home carries no dashboard (negative control).
        assert!(!INDEX_HTML.contains("/app.js"), "the home does not load the dashboard");
        assert!(INDEX_HTML.contains("/dashboard"), "the home links the dashboard");
    }

    #[test]
    fn dashboard_logic_under_node() {
        let test = concat!(env!("CARGO_MANIFEST_DIR"), "/site/test/dashboard.test.js");
        match std::process::Command::new("node").arg("--test").arg(test).output() {
            Ok(out) => assert!(
                out.status.success(),
                "dashboard tests failed:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(_) => eprintln!("node not found; dashboard logic not tested here"),
        }
    }

    #[test]
    fn every_doc_linked_from_llms_txt_exists() {
        for line in LLMS_TXT.lines() {
            if let Some(start) = line.find("/docs/") {
                let rest = &line[start + "/docs/".len()..];
                let file: String = rest.chars().take_while(|c| *c != ')' && !c.is_whitespace()).collect();
                assert!(DOCS.iter().any(|(n, _)| *n == file), "llms.txt links missing doc {file}");
            }
        }
    }
}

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

const DOCS: &[(&str, &str)] = &[
    ("index.md", include_str!("../site/docs/index.md")),
    ("join.md", include_str!("../site/docs/join.md")),
    ("use.md", include_str!("../site/docs/use.md")),
    ("security.md", include_str!("../site/docs/security.md")),
    ("credits.md", include_str!("../site/docs/credits.md")),
    ("protocol.md", include_str!("../site/docs/protocol.md")),
    ("faq.md", include_str!("../site/docs/faq.md")),
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }))
        .route("/cluster", get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }))
        .route("/try", get(|| async { asset("text/html; charset=utf-8", TRY_HTML) }))
        .route("/try.js", get(|| async { asset("text/javascript; charset=utf-8", TRY_JS) }))
        .route("/app.js", get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }))
        .route("/style.css", get(|| async { asset("text/css; charset=utf-8", STYLE_CSS) }))
        .route("/llms.txt", get(|| async { asset("text/plain; charset=utf-8", LLMS_TXT) }))
        .route("/docs", get(|| async { doc("index.md") }))
        .route("/docs/", get(|| async { doc("index.md") }))
        .route("/docs/{file}", get(|Path(file): Path<String>| async move { doc(&file) }))
        .route("/health", get(|| async { "ok" }))
        .layer(middleware::from_fn(security_headers))
}

fn doc(file: &str) -> Response {
    match DOCS.iter().find(|(name, _)| *name == file) {
        Some((_, body)) => asset("text/markdown; charset=utf-8", body),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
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

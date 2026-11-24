//! The head's side of a request: one gate in front of the local engine.
//!
//! Requests from this machine's owner and requests that arrive over API
//! links both go through [`forward`], which only allows the two completion
//! endpoints, caps `max_tokens`, adds the engine key and counts traffic.
//! The engine key never leaves this process.

use super::link::{WsIo, Ws};
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue, Method, Request, Response, StatusCode};
use futures_util::StreamExt;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use hyverk_pool::protocol::HeadStats;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tracing::debug;

/// Longest answer one request may ask for. Reasoning models need room to
/// think, but an unbounded request would hold an engine slot for hours.
pub const MAX_TOKENS_CAP: u64 = 16_384;
pub const MAX_BODY: usize = 8 * 1024 * 1024;
const ALLOWED_PATHS: [&str; 2] = ["/v1/chat/completions", "/v1/completions"];

pub struct HeadCtx {
    pub generation: u64,
    /// `http://127.0.0.1:<port>` of the local engine.
    pub base: String,
    pub key: String,
    requests_total: AtomicU64,
    active: AtomicU32,
    /// f64 bits of the last nonzero generation speed. llama.cpp resets its
    /// gauge between scrapes, so an idle engine would otherwise report 0.
    last_tps: AtomicU64,
    /// RPC links to this head's workers, by worker node id (POOL21).
    pub links: Vec<(String, Arc<super::link::LinkMeter>)>,
}

impl HeadCtx {
    pub fn new(generation: u64, base: String, key: String) -> Self {
        Self {
            generation,
            base,
            key,
            requests_total: AtomicU64::new(0),
            active: AtomicU32::new(0),
            last_tps: AtomicU64::new(0),
            links: Vec::new(),
        }
    }
}

struct ActiveGuard(Arc<HeadCtx>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

fn engine_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            // No total timeout: a reasoning answer can stream for many
            // minutes. Stalls are caught by the read timeout instead.
            .read_timeout(Duration::from_secs(300))
            .build()
            .expect("engine http client")
    })
}

pub fn error(code: StatusCode, msg: &str) -> Response<Body> {
    let body = serde_json::json!({ "error": { "message": msg, "type": "pool_error" } }).to_string();
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

/// Cap `max_tokens` (and llama.cpp's `n_predict`) at [`MAX_TOKENS_CAP`],
/// setting it when absent. Bodies that are not JSON objects are refused.
pub fn clamp_body(body: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut v: serde_json::Value = serde_json::from_slice(body).map_err(|_| "body must be JSON")?;
    let obj = v.as_object_mut().ok_or("body must be a JSON object")?;
    for key in ["max_tokens", "max_completion_tokens", "n_predict"] {
        if let Some(n) = obj.get(key) {
            let n = n.as_u64().filter(|n| *n > 0).unwrap_or(MAX_TOKENS_CAP);
            obj.insert(key.into(), n.min(MAX_TOKENS_CAP).into());
        }
    }
    if !obj.contains_key("max_tokens") && !obj.contains_key("max_completion_tokens") {
        obj.insert("max_tokens".into(), MAX_TOKENS_CAP.into());
    }
    serde_json::to_vec(&v).map_err(|_| "body must be JSON")
}

pub async fn forward(ctx: &Arc<HeadCtx>, path: &str, accept: Option<HeaderValue>, body: &[u8]) -> Response<Body> {
    if !ALLOWED_PATHS.contains(&path) {
        return error(StatusCode::NOT_FOUND, "only chat and text completions are served");
    }
    let body = match clamp_body(body) {
        Ok(b) => b,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    ctx.requests_total.fetch_add(1, Ordering::Relaxed);
    ctx.active.fetch_add(1, Ordering::Relaxed);
    let guard = ActiveGuard(ctx.clone());

    let mut req = engine_client()
        .post(format!("{}{path}", ctx.base))
        .bearer_auth(&ctx.key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    if let Some(a) = accept {
        req = req.header(header::ACCEPT, a);
    }
    match req.send().await {
        Ok(resp) => stream_back(resp, guard),
        Err(e) => error(StatusCode::BAD_GATEWAY, &format!("engine: {e}")),
    }
}

/// Pass the engine's response through as it arrives. `guard` lives as long
/// as the body, so the active count drops when the stream ends or the
/// caller goes away.
pub fn stream_back<G: Send + 'static>(resp: reqwest::Response, guard: G) -> Response<Body> {
    let status = resp.status();
    let mut out = Response::builder().status(status.as_u16());
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
        if let Some(v) = resp.headers().get(name.as_str()) {
            out = out.header(name, v.as_bytes());
        }
    }
    let stream = resp.bytes_stream().map(move |chunk| {
        let _held = &guard;
        chunk
    });
    out.header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "bad engine response"))
}

/// Serve HTTP from another node over an accepted API link.
pub async fn serve_link(ctx: Arc<HeadCtx>, ws: Ws, from: String) {
    let io = TokioIo::new(WsIo::new(ws));
    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
        let ctx = ctx.clone();
        async move { Ok::<_, Infallible>(handle_link_request(ctx, req).await) }
    });
    if let Err(e) = hyper::server::conn::http1::Builder::new()
        .keep_alive(true)
        .serve_connection(io, svc)
        .await
    {
        debug!(error = %e, from = %&from[..from.len().min(12)], "API link ended");
    }
}

async fn handle_link_request(ctx: Arc<HeadCtx>, req: Request<Incoming>) -> Response<Body> {
    if req.method() != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "POST only");
    }
    let path = req.uri().path().to_string();
    let accept = req.headers().get(header::ACCEPT).cloned();
    let body: Bytes = match Limited::new(req.into_body(), MAX_BODY).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
    };
    forward(&ctx, &path, accept, &body).await
}

/// Counters for the hub, from this process and the engine's `/metrics`.
pub async fn stats(ctx: &HeadCtx) -> HeadStats {
    let mut s = HeadStats {
        generation: ctx.generation,
        requests_total: ctx.requests_total.load(Ordering::Relaxed),
        requests_active: ctx.active.load(Ordering::Relaxed),
        ..Default::default()
    };
    let text = engine_client()
        .get(format!("{}/metrics", ctx.base))
        .bearer_auth(&ctx.key)
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    if let Ok(resp) = text {
        if let Ok(text) = resp.text().await {
            let m = parse_metrics(&text);
            s.prompt_tokens_total = m.prompt_tokens_total;
            s.predicted_tokens_total = m.predicted_tokens_total;
            if m.predicted_tps > 0.0 {
                ctx.last_tps.store(m.predicted_tps.to_bits(), Ordering::Relaxed);
            }
        }
    }
    s.predicted_tps = f64::from_bits(ctx.last_tps.load(Ordering::Relaxed));
    s.links = ctx.links.iter().map(|(id, m)| m.snapshot(id)).collect();
    s
}

#[derive(Debug, Default, PartialEq)]
pub struct EngineMetrics {
    pub prompt_tokens_total: u64,
    pub predicted_tokens_total: u64,
    pub predicted_tps: f64,
}

/// Read the few llama.cpp Prometheus lines the hub needs.
pub fn parse_metrics(text: &str) -> EngineMetrics {
    let mut m = EngineMetrics::default();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let Some((name, value)) = line.split_once(' ') else { continue };
        let Ok(v) = value.trim().parse::<f64>() else { continue };
        match name {
            "llamacpp:prompt_tokens_total" => m.prompt_tokens_total = v as u64,
            "llamacpp:tokens_predicted_total" => m.predicted_tokens_total = v as u64,
            "llamacpp:predicted_tokens_seconds" => m.predicted_tps = if v.is_finite() { v } else { 0.0 },
            _ => {}
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_and_sets_max_tokens() {
        let out: serde_json::Value = serde_json::from_slice(&clamp_body(br#"{"messages":[]}"#).unwrap()).unwrap();
        assert_eq!(out["max_tokens"], MAX_TOKENS_CAP);
        let out: serde_json::Value =
            serde_json::from_slice(&clamp_body(br#"{"max_tokens":999999,"n_predict":-1}"#).unwrap()).unwrap();
        assert_eq!(out["max_tokens"], MAX_TOKENS_CAP);
        assert_eq!(out["n_predict"], MAX_TOKENS_CAP);
        let out: serde_json::Value = serde_json::from_slice(&clamp_body(br#"{"max_tokens":200}"#).unwrap()).unwrap();
        assert_eq!(out["max_tokens"], 200);
        assert!(clamp_body(b"[1]").is_err());
        assert!(clamp_body(b"nope").is_err());
    }

    #[test]
    fn parses_llama_metrics() {
        let text = "# HELP llamacpp:prompt_tokens_total x\n\
                    # TYPE llamacpp:prompt_tokens_total counter\n\
                    llamacpp:prompt_tokens_total 39\n\
                    llamacpp:tokens_predicted_total 397\n\
                    llamacpp:predicted_tokens_seconds 22.6\n\
                    llamacpp:requests_processing 1\n";
        assert_eq!(
            parse_metrics(text),
            EngineMetrics { prompt_tokens_total: 39, predicted_tokens_total: 397, predicted_tps: 22.6 }
        );
    }
}

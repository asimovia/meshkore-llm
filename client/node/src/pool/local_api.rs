//! The owner's door into the pool: an OpenAI-compatible API on 127.0.0.1.
//!
//! - `POST /v1/chat/completions`, `POST /v1/completions`: proxied to the
//!   current head. Responses stream through as they arrive (SSE included);
//!   nothing is buffered.
//! - `GET /v1/models`: the model the pool is serving.
//! - `GET /status`, `POST /control/settings`: for the tray app.
//!
//! Only this machine can reach the socket, but a web page in the owner's
//! browser could still try (DNS rebinding, or a plain cross-site POST). So
//! the `Host` header must name a loopback address, and a request carrying an
//! `Origin` must come from a loopback origin.

use super::{Runtime, RouteFailure};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const MAX_BODY: usize = 32 * 1024 * 1024;

pub async fn serve(rt: Arc<Runtime>, port: u16, shutdown: CancellationToken) {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            warn!(%addr, error = %e, "Local API could not bind; spending disabled");
            return;
        }
    };
    info!(%addr, "Local API listening");
    let _ = axum::serve(listener, router(rt))
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await;
}

pub fn router(rt: Arc<Runtime>) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(proxy))
        .route("/v1/completions", post(proxy))
        .route("/v1/models", get(models))
        .route("/status", get(status))
        .route("/control/settings", post(update_settings))
        .layer(middleware::from_fn(loopback_only))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .with_state(rt)
}

async fn loopback_only(req: Request, next: Next) -> Response {
    let host_ok = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(is_loopback_authority);
    let origin_ok = match req.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        None => true,
        Some(o) => o
            .strip_prefix("http://")
            .or_else(|| o.strip_prefix("https://"))
            .is_some_and(is_loopback_authority),
    };
    if host_ok && origin_ok {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "local API only accepts loopback callers").into_response()
    }
}

fn is_loopback_authority(authority: &str) -> bool {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn engine_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            // No total timeout: a reasoning answer can stream for many minutes.
            // Stalls are caught by the read timeout instead.
            .read_timeout(Duration::from_secs(300))
            .build()
            .expect("engine http client")
    })
}

async fn proxy(State(rt): State<Arc<Runtime>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    for attempt in 0..2 {
        let route = match rt.route(attempt > 0).await {
            Ok(r) => r,
            Err(e) => return route_failure(e),
        };
        let url = format!("{}{}", route.base_url, uri.path());
        let mut req = engine_client()
            .post(&url)
            .bearer_auth(&route.api_key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone());
        if let Some(accept) = headers.get(header::ACCEPT) {
            req = req.header(header::ACCEPT, accept);
        }
        match req.send().await {
            // A new generation rotated the key or moved the head: look again.
            Ok(resp) if resp.status() == StatusCode::UNAUTHORIZED && attempt == 0 => rt.forget_route(),
            Ok(resp) => return stream_back(resp),
            Err(e) if attempt == 0 && (e.is_connect() || e.is_timeout()) => {
                warn!(error = %e, "Head unreachable; refreshing route");
                rt.forget_route();
            }
            Err(e) => return error(StatusCode::BAD_GATEWAY, &format!("pool head: {e}")),
        }
    }
    error(StatusCode::SERVICE_UNAVAILABLE, "pool head unavailable")
}

fn stream_back(resp: reqwest::Response) -> Response {
    let status = resp.status();
    let mut out = Response::builder().status(status);
    for name in [header::CONTENT_TYPE, header::CACHE_CONTROL] {
        if let Some(v) = resp.headers().get(&name) {
            out = out.header(name, v);
        }
    }
    out.header("x-accel-buffering", HeaderValue::from_static("no"))
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "bad upstream response"))
}

fn route_failure(e: RouteFailure) -> Response {
    match e {
        RouteFailure::NotServing(status) => {
            let mut r = (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": { "message": "the pool is not serving a model right now", "type": "pool_unavailable" },
                    "pool": status,
                })),
            )
                .into_response();
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
            r
        }
        RouteFailure::Coordinator(msg) => error(StatusCode::BAD_GATEWAY, &msg),
    }
}

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": { "message": msg, "type": "pool_error" } }))).into_response()
}

async fn models(State(rt): State<Arc<Runtime>>) -> Response {
    match rt.route(false).await {
        Ok(r) => Json(serde_json::json!({
            "object": "list",
            "data": [{
                "id": r.model_id,
                "object": "model",
                "owned_by": "hyverk-pool",
                "name": r.model_name,
                "context_length": r.context,
            }],
        }))
        .into_response(),
        Err(e) => route_failure(e),
    }
}

async fn status(State(rt): State<Arc<Runtime>>) -> impl IntoResponse {
    let settings = *rt.settings.borrow();
    let view = rt.view.read().unwrap().clone();
    Json(serde_json::json!({
        "node_id": rt.node_id,
        "name": rt.name,
        "version": env!("CARGO_PKG_VERSION"),
        "host": rt.host,
        "lending": settings.lending,
        "memory_fraction": settings.memory_fraction,
        "budget_bytes": rt.budget_if_lending(),
        "engine": view,
        "pool": rt.pool_status().await,
    }))
}

#[derive(Deserialize)]
struct SettingsChange {
    lending: Option<bool>,
    memory_fraction: Option<f32>,
}

async fn update_settings(State(rt): State<Arc<Runtime>>, Json(change): Json<SettingsChange>) -> Response {
    match rt.update_settings(change.lending, change.memory_fraction) {
        Ok(s) => Json(serde_json::json!({
            "lending": s.lending,
            "memory_fraction": s.memory_fraction,
            "budget_bytes": rt.budget_if_lending(),
        }))
        .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("saving settings: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_authority_parsing() {
        for ok in ["127.0.0.1:17080", "localhost:17080", "[::1]:17080", "localhost", "127.0.0.1"] {
            assert!(is_loopback_authority(ok), "{ok}");
        }
        for bad in ["evil.com", "evil.com:17080", "127.0.0.1.evil.com:80", "[::2]:1", "10.0.0.1:17080"] {
            assert!(!is_loopback_authority(bad), "{bad}");
        }
    }
}

//! The owner's door into the pool: an OpenAI-compatible API on 127.0.0.1.
//!
//! - `POST /v1/chat/completions`, `POST /v1/completions`: sent to the
//!   current head, over an API link when the head is another node.
//!   Responses stream through as they arrive (SSE included); nothing is
//!   buffered.
//! - `GET /v1/models`: the model the pool is serving.
//! - `GET /status`, `POST /control/settings`, `POST /control/shutdown`:
//!   for the tray app, and for an agent driving a headless node.
//! - `POST /control/update`: check for an update now (headless installs;
//!   the desktop app updates itself).
//! - `POST /control/update-turn {"version"}`: the desktop app has a verified
//!   update and asks when it may restart. Answers once the hub gives this
//!   node its turn and this node's head holds no request (at most ~30 min).
//! - `POST /control/update-report {"latest", "state"}`: the desktop app's
//!   last check, for `/status` and the hub's monitor.
//!
//! Only this machine can reach the socket, but a web page in the owner's
//! browser could still try (DNS rebinding, or a plain cross-site POST). So
//! the `Host` header must name a loopback address, and a request carrying an
//! `Origin` must come from a loopback origin.

use super::{head, Runtime, RouteFailure};
use axum::body::Bytes;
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

const MAX_BODY: usize = head::MAX_BODY;

pub async fn serve(rt: Arc<Runtime>, port: u16, shutdown: CancellationToken) {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    // A node that replaced itself (POOL44) waits for the old one to let go.
    let mut tries = if std::env::var_os("HYVERK_RESTARTED").is_some() { 60 } else { 1 };
    let bound = loop {
        tries -= 1;
        match tokio::net::TcpListener::bind(addr).await {
            Err(_) if tries > 0 => tokio::time::sleep(Duration::from_secs(1)).await,
            r => break r,
        }
    };
    let listener = match bound {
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
        .route("/credits", get(credits))
        .route("/balance", get(balance))
        .route("/network/ask", post(network_ask))
        .route("/control/settings", post(update_settings))
        .route("/control/shutdown", post(shutdown))
        .route("/control/update", post(update_now))
        .route("/control/update-turn", post(update_turn))
        .route("/control/wallet", post(set_wallet))
        .route("/control/update-report", post(update_report))
        .layer(middleware::from_fn(loopback_only))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .with_state(rt)
}

/// One call to the hub's agent surface, signed with this node's key (the
/// MeshKore network's identity header). The hub's answer comes back as it
/// is: status and JSON.
async fn hub_signed(rt: &Runtime, method: reqwest::Method, path: &str, body: Vec<u8>) -> Response {
    let sig = rt.key.meshkore_sig(method.as_str(), path, &body, super::unix_now());
    let sent = rt
        .control_http
        .request(method, format!("{}{path}", rt.coordinator))
        .header("content-type", "application/json")
        .header("meshkore-sig", sig)
        .timeout(Duration::from_secs(30 * 60))
        .body(body)
        .send()
        .await;
    match sent {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            match resp.bytes().await {
                Ok(b) => (status, [(header::CONTENT_TYPE, "application/json")], b).into_response(),
                Err(e) => error_json(StatusCode::BAD_GATEWAY, &format!("hub answer cut: {e}")),
            }
        }
        Err(e) => error_json(StatusCode::BAD_GATEWAY, &format!("hub unreachable: {e}")),
    }
}

fn error_json(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": { "message": msg } }))).into_response()
}

/// `GET /credits`: what this node's key holds on the network (welcome
/// package, earned by lending, spent). One credit is one token. Requests
/// to this machine's own `/v1/chat/completions` are free and not in it.
async fn credits(State(rt): State<Arc<Runtime>>) -> Response {
    hub_signed(&rt, reqwest::Method::GET, "/pool/v1/credits", Vec::new()).await
}

/// `GET /balance`: this machine's public statement on the hub
/// (`/pool/v1/balance/<node id>`): balance, earned today, 30 days, latest
/// activity. What the app's menu shows (pool-trust-and-balance A3).
async fn balance(State(rt): State<Arc<Runtime>>) -> Response {
    hub_signed(&rt, reqwest::Method::GET, &format!("/pool/v1/balance/{}", rt.node_id), Vec::new()).await
}

/// This machine's balance page on the hub.
fn dashboard_url(coordinator: &str, node_id: &str) -> String {
    format!("{}/node/{node_id}", coordinator.trim_end_matches('/'))
}

/// `POST /network/ask`: ask the network as the MeshKore agent it is
/// (`POST <hub>/v1/ask`), signed with this node's key and paid with its
/// credits. For checking the public path from the machine that lends; a
/// program on this machine normally uses `/v1/chat/completions`, free.
async fn network_ask(State(rt): State<Arc<Runtime>>, body: Bytes) -> Response {
    hub_signed(&rt, reqwest::Method::POST, "/v1/ask", body.to_vec()).await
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

/// Client for the local forwarder that reaches a remote head. Each pooled
/// connection holds one link open at the hub, so idle ones close quickly.
fn remote_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(super::REMOTE_SLOTS)
            // No timeout here: `head::send_bounded` bounds each kind of
            // request (audit INT-1).
            .build()
            .expect("remote http client")
    })
}

async fn proxy(State(rt): State<Arc<Runtime>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path();
    let accept = headers.get(header::ACCEPT).cloned();
    let trusted = super::wants_trusted(&body);
    for attempt in 0..2 {
        let route = match rt.route_for(attempt > 0, trusted).await {
            Ok(r) => r,
            Err(e) => return route_failure(e),
        };
        if route.head == rt.node_id {
            match rt.head_ctx() {
                Some(ctx) if ctx.generation == route.generation => {
                    return head::forward(&ctx, path, accept, &body).await;
                }
                _ => {
                    rt.forget_route();
                    continue;
                }
            }
        }
        let permit = rt.remote_slots.clone().acquire_owned().await.expect("remote slots never close");
        let addr = match rt.api_forwarder(&route).await {
            Ok(a) => a,
            Err(e) => return error(StatusCode::BAD_GATEWAY, &format!("local forwarder: {e}")),
        };
        let mut req = remote_client()
            .post(format!("http://{addr}{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone());
        if let Some(a) = &accept {
            req = req.header(header::ACCEPT, a);
        }
        let stream = head::wants_stream(&body);
        match head::send_bounded(req, stream, head::STREAM_STALL).await.map_err(|e| e.message) {
            Ok(resp) => return head::stream_back(resp, permit, stream.then_some(head::STREAM_STALL)),
            // The hub refuses a link by closing it, and a new generation
            // closes the old ones, so a dropped connection means "look again".
            Err(e) if attempt == 0 => {
                warn!(error = %e, "Head link failed; refreshing route");
                rt.forget_route();
                rt.forget_forwarder().await;
            }
            Err(e) => return error(StatusCode::BAD_GATEWAY, &format!("pool head: {e}")),
        }
    }
    error(StatusCode::SERVICE_UNAVAILABLE, "pool head unavailable")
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
        "dashboard": dashboard_url(&rt.coordinator, &rt.node_id),
        "wallet": *rt.wallet.read().unwrap(),
        "name": rt.name,
        "version": crate::VERSION,
        // Which program answers here and who installed it: the desktop app
        // tells its own node from another one by these.
        "exe": std::env::current_exe().ok(),
        "install": super::update::install_kind(),
        "connected": view.connected,
        "host": rt.host,
        "lending": settings.lending,
        "memory_fraction": settings.memory_fraction,
        "disk_pct": settings.disk_pct,
        "budget_bytes": rt.budget_if_lending(),
        "ram_fraction": settings.ram_fraction,
        "ram_budget_bytes": rt.ram_budget_if_lending(),
        "pause_on_battery": settings.pause_on_battery,
        "pause_on_low_power": settings.pause_on_low_power,
        "paused": rt.paused(),
        "power": *rt.power.borrow(),
        "memory_pressure": *rt.pressure.borrow(),
        "engine": view,
        // As head: each worker's RPC link, path and round trip (POOL38).
        "links": links_view(rt.head_ctx().as_deref()),
        "pool": rt.pool_status().await,
        "disk": super::models::disk_report(&rt.state_dir.models()),
        // The disk cannot hold the model: what its owner must free (the
        // app shows it as an alert, POOL58).
        "disk_short": super::models::disk_short(),
        "update": rt.updates.status.lock().unwrap().clone(),
        "logs": logs_view(&rt),
    }))
}

/// The head's RPC links for `/status`: path, round trip and wait per
/// round trip of each worker. Empty when this node is not a head, by
/// design: the head is the one that waits on these links, so it is the
/// one that measures them and reports them to the hub (ESC-2). A worker
/// only answers; its side of the link has nothing to time.
fn links_view(ctx: Option<&super::head::HeadCtx>) -> Vec<serde_json::Value> {
    ctx.map(|c| {
        c.links
            .iter()
            .map(|(id, m)| {
                let s = m.snapshot(id);
                let per = if s.waits > 0 { s.wait_ms as f64 / s.waits as f64 } else { 0.0 };
                serde_json::json!({ "node_id": s.node_id, "path": s.path, "rtt_ms": s.rtt_ms, "ms_per_wait": per })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Where to read what the node did: engine logs always; the node's own log
/// where the install scripts or the desktop app (`HYVERK_NODE_LOG`) send it
/// (journald on Linux).
fn logs_view(rt: &Runtime) -> serde_json::Value {
    let root = rt.updates.status.lock().unwrap().install_root.clone();
    let node = root
        .map(|r| r.join("logs").join("node.log"))
        .or_else(|| std::env::var_os("HYVERK_NODE_LOG").map(Into::into))
        .filter(|p| p.is_file());
    serde_json::json!({
        "engines_dir": rt.state_dir.logs(),
        "node": node,
        "journal": cfg!(target_os = "linux").then_some("journalctl --user -u hyverk-node"),
    })
}

/// Check for an update now. The answer comes back at once; follow
/// `/status` `update.state`.
async fn update_now(State(rt): State<Arc<Runtime>>) -> Response {
    if !rt.updates.status.lock().unwrap().enabled {
        return error(StatusCode::CONFLICT, "not a headless install: the desktop app updates itself, a source build does not");
    }
    info!("Update check requested through the local API");
    rt.updates.kick.notify_one();
    Json(serde_json::json!({ "checking": true })).into_response()
}

#[derive(Deserialize)]
struct WalletRequest {
    wallet: String,
}

/// Earn into this wallet from now on (POOL47), without a restart.
async fn set_wallet(State(rt): State<Arc<Runtime>>, Json(req): Json<WalletRequest>) -> Response {
    match rt.set_wallet(&req.wallet) {
        Ok(id) => {
            info!(wallet = %id, "Wallet set through the local API");
            Json(serde_json::json!({ "wallet": id })).into_response()
        }
        Err(e) => error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
struct TurnRequest {
    version: String,
}

/// Blocks until this node may restart into `version` (POOL43).
async fn update_turn(State(rt): State<Arc<Runtime>>, Json(req): Json<TurnRequest>) -> Response {
    if hyverk_pool::release::parse_version(&req.version).is_none() {
        return error(StatusCode::BAD_REQUEST, "bad version");
    }
    info!(version = %req.version, "The desktop app asks for its update turn");
    rt.updates.app_checked(Some(req.version.clone()), "waiting_for_turn".into());
    let shutdown = rt.shutdown.clone();
    match super::update::wait_for_turn(&rt, &req.version, &shutdown).await {
        Ok(()) => {
            rt.updates.app_checked(Some(req.version), "restarting".into());
            Json(serde_json::json!({ "go": true })).into_response()
        }
        Err(e) => error(StatusCode::SERVICE_UNAVAILABLE, &e),
    }
}

#[derive(Deserialize)]
struct CheckReport {
    latest: Option<String>,
    state: String,
}

async fn update_report(State(rt): State<Arc<Runtime>>, Json(r): Json<CheckReport>) -> Response {
    let state: String = r.state.chars().take(200).collect();
    let latest = r.latest.filter(|v| hyverk_pool::release::parse_version(v).is_some());
    rt.updates.app_checked(latest, state);
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// Stop engines and exit. The tray app calls this before quitting, since
/// killing the process would not give the engines a clean stop.
async fn shutdown(State(rt): State<Arc<Runtime>>) -> impl IntoResponse {
    info!("Shutdown requested through the local API");
    rt.shutdown.cancel();
    Json(serde_json::json!({ "stopping": true }))
}

#[derive(Deserialize)]
struct SettingsChange {
    lending: Option<bool>,
    memory_fraction: Option<f32>,
    pause_on_battery: Option<bool>,
    pause_on_low_power: Option<bool>,
    ram_fraction: Option<f32>,
    /// Share of the disk the models may take, in % (5 % steps); 0 lifts it.
    disk_pct: Option<u8>,
}

async fn update_settings(State(rt): State<Arc<Runtime>>, Json(change): Json<SettingsChange>) -> Response {
    match rt.update_settings(
        change.lending,
        change.memory_fraction,
        change.pause_on_battery,
        change.pause_on_low_power,
        change.ram_fraction,
        change.disk_pct,
    ) {
        Ok(s) => Json(serde_json::json!({
            "lending": s.lending,
            "memory_fraction": s.memory_fraction,
            "budget_bytes": rt.budget_if_lending(),
            "ram_fraction": s.ram_fraction,
            "ram_budget_bytes": rt.ram_budget_if_lending(),
            "pause_on_battery": s.pause_on_battery,
            "pause_on_low_power": s.pause_on_low_power,
            "disk_pct": s.disk_pct,
            "paused": rt.paused(),
        }))
        .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("saving settings: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_is_the_hub_page_of_this_node() {
        assert_eq!(dashboard_url("https://llm.meshkore.com", "ab12"), "https://llm.meshkore.com/node/ab12");
        assert_eq!(dashboard_url("https://llm.meshkore.com/", "ab12"), "https://llm.meshkore.com/node/ab12");
    }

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

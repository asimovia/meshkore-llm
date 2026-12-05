//! HTTP surface of the pool hub.
//!
//! - `GET  /pool/v1/ws`: node control session (challenge, signed hello,
//!   assignments). See `hyverk_pool::protocol`.
//! - `GET  /pool/v1/link`: signed link open (`to`, `purpose`, `generation`)
//!   or accept (`accept`), see [`crate::relay`].
//! - `POST /pool/v1/route`: a node asks which head serves its owner's
//!   request. Signed per call.
//! - `GET  /pool/v1/status`, `/pool/v1/stats`: public state, no addresses.
//! - `GET  /pool/v1/events`: the stats as server-sent events, a frame at
//!   least every [`EVENTS_EVERY`] even when nothing changed.
//! - `GET  /pool/v1/history?window=1h|6h|24h|7d|30d|all`: public aggregates over time
//!   (see [`crate::history`]).

use crate::hub::{unix_now, Departure, LinkError, RouteError};
use crate::relay::{self, AcceptError};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use hyverk_pool::identity::{self, SignedRequest};
use hyverk_pool::protocol::{LinkPurpose, RelayGuest, ToCoordinator, ToNode, LINK_PATH, RELAY_GUEST_PATH, ROUTE_PATH, WS_PATH};
use serde::Deserialize;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use tracing::{debug, warn};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Nodes ping every 10 s; three missed pings means the node is gone even if
/// TCP has not noticed yet, and only that node's cluster is replanned.
/// 120 s since 2026-11-26: a silent session costs nothing now that the
/// cluster waits for its member (reconnect grace) and the node keeps its
/// engine through the drop.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// `HYVERK_POOL_IDLE_SECS` overrides [`IDLE_TIMEOUT`]: some company proxies
/// hold a busy machine's small frames for longer than three pings.
fn idle_timeout() -> Duration {
    static T: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        std::env::var("HYVERK_POOL_IDLE_SECS").ok().and_then(|v| v.parse().ok()).map(Duration::from_secs).unwrap_or(IDLE_TIMEOUT)
    })
}
/// Control messages are small; anything larger is not a pool message.
const MAX_CONTROL_FRAME: usize = 64 * 1024;
/// Nodes send link frames of at most 256 KiB; the margin covers older nodes.
const MAX_LINK_FRAME: usize = 4 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(WS_PATH, get(ws_upgrade))
        .route(LINK_PATH, get(link))
        .route(ROUTE_PATH, post(route))
        .route("/pool/v1/relay-access", post(relay_access))
        .route(RELAY_GUEST_PATH, post(relay_guest))
        .route(
            "/v1/chat/completions",
            post(crate::front::chat).layer(axum::extract::DefaultBodyLimit::max(crate::front::MAX_BODY)),
        )
        .route(
            "/pool/v1/chat/completions",
            post(crate::front::chat).layer(axum::extract::DefaultBodyLimit::max(crate::front::MAX_BODY)),
        )
        // The pool as one MeshKore agent (POOL46): its card and its skills at
        // the standard's path, POST /v1/<skill-id>.
        .route(crate::agent::CARD_PATH, get(crate::agent::card).options(crate::agent::preflight))
        .route(
            crate::agent::ASK_PATH,
            post(crate::agent::skill_ask).options(crate::agent::preflight).layer(axum::extract::DefaultBodyLimit::max(crate::front::MAX_BODY)),
        )
        .route(
            crate::agent::CHAT_PATH,
            post(crate::agent::skill_chat).options(crate::agent::preflight).layer(axum::extract::DefaultBodyLimit::max(crate::front::MAX_BODY)),
        )
        .route("/v1/models", get(crate::front::models))
        .route("/pool/v1/credits", get(crate::front::credits))
        .route(crate::balance::PATH, get(crate::balance::balance))
        .route(crate::balance::ADMIN_PATH, get(crate::balance::admin_nodes))
        .route("/pool/v1/credits/merge", post(crate::agent::merge))
        .route("/pool/v1/agent", get(crate::agent::presence))
        .route("/pool/v1/status", get(status))
        .route(crate::profiles::CONTRIBUTORS_PATH, get(crate::profiles::contributors))
        .route(crate::profiles::PROFILE_PATH, axum::routing::put(crate::profiles::profile_put).delete(crate::profiles::profile_delete))
        .route(crate::profiles::PROFILE_ID_PATH, get(crate::profiles::profile_get))
        .route(crate::profiles::AVATAR_PATH, get(crate::profiles::avatar))
        .route(crate::profiles::ADMIN_PATH, axum::routing::put(crate::profiles::admin_put))
        .route("/metrics", get(metrics))
        .route("/pool/v1/stats", get(stats))
        .route("/pool/v1/events", get(events))
        .route("/pool/v1/history", get(history))
        .route("/pool/v1/try", post(crate::demo::try_it))
        // Stable download links: 302 to the signed manifest's current file.
        .route("/download/{os}", get(crate::download::download))
        .route("/pool/v1/downloads", get(crate::download::downloads))
}

/// The public counters may be read from the MeshKore site.
const CORS_ORIGINS: &[&str] = &["https://meshkore.com", "https://www.meshkore.com"];

fn cors(headers: &HeaderMap, resp: &mut Response) {
    if let Some(origin) = headers.get("origin").filter(|o| CORS_ORIGINS.iter().any(|a| o.as_bytes() == a.as_bytes())) {
        resp.headers_mut().insert("access-control-allow-origin", origin.clone());
        resp.headers_mut().insert("vary", "origin".parse().unwrap());
    }
}

/// Header that carries the real client address when the hub runs behind a
/// proxy (`fly-client-ip` on Fly). Unset means the socket address is used;
/// trusting the header without a proxy would let anyone spoof it.
pub fn set_client_ip_header(name: Option<HeaderName>) {
    let _ = CLIENT_IP_HEADER.set(name);
}

static CLIENT_IP_HEADER: OnceLock<Option<HeaderName>> = OnceLock::new();

pub struct ClientIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        if let Some(Some(name)) = CLIENT_IP_HEADER.get() {
            let ip = parts.headers.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
            return Ok(Self(ip));
        }
        Ok(Self(parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip())))
    }
}

async fn status(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let mut resp = Json(s.hub.status()).into_response();
    cors(&headers, &mut resp);
    resp
}

async fn metrics(State(s): State<AppState>, headers: HeaderMap) -> Response {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    let token = TOKEN.get_or_init(|| std::env::var("HYVERK_METRICS_TOKEN").ok());
    if !crate::metrics::allowed(token.as_deref(), &headers) {
        return error(StatusCode::UNAUTHORIZED, "metrics need the scrape token");
    }
    let text = crate::metrics::render(&s.hub.metrics(crate::front::QUEUE.len()));
    ([("content-type", "text/plain; version=0.0.4"), ("cache-control", "no-store")], text).into_response()
}

async fn stats(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let body = s.feed.borrow().clone();
    let mut resp =
        ([("content-type", "application/json"), ("cache-control", "no-store")], body.to_string()).into_response();
    cors(&headers, &mut resp);
    resp
}

/// A stats frame at least this often, changed or not: the dashboard takes
/// a silent stream for a dead one (a half-open connection after a laptop
/// sleeps or a proxy restarts) and reconnects; comments alone do not reach
/// its code.
pub const EVENTS_EVERY: Duration = Duration::from_secs(5);

/// The feed as frames: the current one at once, then each change, and the
/// last one again whenever `every` passes without a change. Ends when the
/// hub stops.
pub fn feed_frames(
    mut rx: tokio::sync::watch::Receiver<std::sync::Arc<str>>,
    every: Duration,
) -> impl futures_util::Stream<Item = std::sync::Arc<str>> {
    let first = rx.borrow_and_update().clone();
    futures_util::stream::unfold((rx, Some(first)), move |(mut rx, pending)| async move {
        if let Some(json) = pending {
            return Some((json.clone(), (rx, None)));
        }
        let json = match tokio::time::timeout(every, rx.changed()).await {
            Ok(Ok(())) => rx.borrow_and_update().clone(),
            Ok(Err(_)) => return None,
            Err(_) => rx.borrow().clone(),
        };
        Some((json, (rx, None)))
    })
}

async fn events(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let mut first = true;
    let stream = feed_frames(s.feed.clone(), EVENTS_EVERY).map(move |json| {
        let mut ev = Event::default().event("stats").data(&*json);
        if std::mem::take(&mut first) {
            // Reconnect quickly after a drop.
            ev = ev.retry(Duration::from_secs(3));
        }
        Ok::<_, Infallible>(ev)
    });
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response();
    // Proxies on the way (Caddy, nginx) must pass each frame at once.
    resp.headers_mut().insert("x-accel-buffering", "no".parse().unwrap());
    resp.headers_mut().insert("cache-control", "no-cache, no-transform".parse().unwrap());
    cors(&headers, &mut resp);
    resp
}

#[derive(Deserialize)]
struct HistoryQuery {
    window: Option<String>,
}

/// `GET /pool/v1/history`: aggregates only, no key, holder or prompt.
async fn history(State(s): State<AppState>, Query(q): Query<HistoryQuery>, headers: HeaderMap) -> Response {
    let window = q.window.as_deref().unwrap_or("6h");
    let Some(view) = s.hub.history.view(window, unix_now()) else {
        return error(StatusCode::BAD_REQUEST, "window must be 1h, 6h, 24h, 7d, 30d or all");
    };
    let mut resp = ([("cache-control", "public, max-age=30")], Json(view)).into_response();
    cors(&headers, &mut resp);
    resp
}

/// Check the four signature headers against `method` and `path`, then the
/// replay cache. Returns the signer.
#[allow(clippy::result_large_err)]
fn authenticate(s: &AppState, headers: &HeaderMap, method: &str, path: &str, body: &[u8]) -> Result<String, Response> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (Some(node), Some(ts), Some(nonce), Some(sig)) = (
        header(identity::HEADER_NODE),
        header(identity::HEADER_TS).and_then(|t| t.parse::<u64>().ok()),
        header(identity::HEADER_NONCE),
        header(identity::HEADER_SIG),
    ) else {
        return Err(error(StatusCode::UNAUTHORIZED, "missing signature headers"));
    };
    let signed = SignedRequest { node, ts, nonce, sig };
    identity::verify_request(&signed, method, path, body, unix_now())
        .map_err(|e| error(StatusCode::UNAUTHORIZED, &e.to_string()))?;
    // Only a node in the pool may make the hub remember anything: any key
    // pair signs, and each signed request took a replay-cache entry for
    // 240 s (audit ESC-7).
    if !s.hub.is_known(&signed.node) {
        return Err(error(StatusCode::FORBIDDEN, "node is not connected; only running nodes can use the pool"));
    }
    if !s.hub.remember_nonce(&signed.node, &signed.nonce) {
        return Err(error(StatusCode::UNAUTHORIZED, "nonce already used"));
    }
    Ok(signed.node)
}

/// A node's signed request with no body (POOL37 views). Returns the signer.
#[allow(clippy::result_large_err)]
pub fn authenticate_node(s: &AppState, headers: &HeaderMap, method: &str, path: &str) -> Result<String, Response> {
    authenticate(s, headers, method, path, b"")
}

/// Access check for our iroh relay (iroh-relay `access.http`): `true` only
/// for an endpoint id of a node in the pool now.
async fn relay_access(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let id = headers.get("x-iroh-endpoint-id").and_then(|v| v.to_str().ok()).unwrap_or("");
    if s.hub.relay_allowed(id) {
        (StatusCode::OK, "true").into_response()
    } else {
        (StatusCode::FORBIDDEN, "false").into_response()
    }
}

async fn relay_guest(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let node = match authenticate(&s, &headers, "POST", RELAY_GUEST_PATH, &body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let Ok(req) = serde_json::from_slice::<RelayGuest>(&body) else {
        return error(StatusCode::BAD_REQUEST, "body must be {endpoint_id, ttl_secs}");
    };
    match s.hub.add_relay_guest(&node, &req.endpoint_id, Duration::from_secs(req.ttl_secs)) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Err(e) => error(StatusCode::FORBIDDEN, &e),
    }
}

async fn route(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let node = match authenticate(&s, &headers, "POST", ROUTE_PATH, &body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    // `{"privacy": "trusted"}`: only a copy of trusted machines (B2).
    let trusted_only = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .is_some_and(|v| v["privacy"].as_str() == Some(hyverk_pool::protocol::PRIVACY_TRUSTED));
    match s.hub.route_with(&node, trusted_only) {
        Ok(r) => Json(r).into_response(),
        Err(RouteError::UnknownNode) => error(
            StatusCode::FORBIDDEN,
            "node is not connected; only running nodes can use the pool",
        ),
        Err(RouteError::NotServing) => {
            let mut resp = (StatusCode::SERVICE_UNAVAILABLE, Json(s.hub.status())).into_response();
            resp.headers_mut().insert("retry-after", "30".parse().unwrap());
            resp
        }
    }
}

#[derive(Deserialize)]
struct LinkQuery {
    to: Option<String>,
    purpose: Option<String>,
    generation: Option<u64>,
    accept: Option<String>,
    /// `1`: the dialer opens with a Noise handshake (POOL65).
    #[serde(default)]
    e2e: Option<u8>,
}

async fn link(
    State(s): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<LinkQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let path = uri.path_and_query().map_or(LINK_PATH, |p| p.as_str());
    let node = match authenticate(&s, &headers, "GET", path, b"") {
        Ok(n) => n,
        Err(r) => return r,
    };
    let ws = ws.max_message_size(MAX_LINK_FRAME).max_frame_size(MAX_LINK_FRAME);

    if let Some(stream) = q.accept {
        return match s.relay.claim(&stream, &node) {
            Ok(tx) => ws.on_upgrade(move |socket| async move {
                let _ = tx.send(socket);
            }),
            Err(AcceptError::Unknown) => error(StatusCode::NOT_FOUND, "no such link"),
            Err(AcceptError::WrongNode) => error(StatusCode::FORBIDDEN, "link was offered to another node"),
        };
    }

    let (Some(to), Some(purpose), Some(generation)) =
        (q.to, q.purpose.as_deref().and_then(LinkPurpose::parse), q.generation)
    else {
        return error(StatusCode::BAD_REQUEST, "need to, purpose and generation, or accept");
    };
    let e2e = q.e2e == Some(1);
    let (stream, mut guard) = match s.hub.open_link_with(&node, &to, purpose, generation, e2e) {
        Ok(v) => v,
        Err(e) => {
            let code = match e {
                LinkError::UnknownNode | LinkError::NotAllowed => StatusCode::FORBIDDEN,
                LinkError::Busy | LinkError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
                LinkError::NotServing | LinkError::TargetGone => StatusCode::SERVICE_UNAVAILABLE,
            };
            return error(code, e.as_str());
        }
    };
    let accepted = guard.take_accepted();
    let (relay, hub) = (s.relay.clone(), s.hub.clone());
    ws.on_upgrade(move |socket| relay::run_opened(socket, accepted, stream, relay, hub, guard))
}

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": msg }))).into_response()
}

async fn ws_upgrade(ws: WebSocketUpgrade, ClientIp(ip): ClientIp, State(s): State<AppState>) -> impl IntoResponse {
    ws.max_message_size(MAX_CONTROL_FRAME).on_upgrade(move |socket| session(socket, s, ip))
}

async fn session(socket: WebSocket, s: AppState, ip: Option<IpAddr>) {
    let hub = s.hub;
    let (mut sink, mut stream) = socket.split();

    let challenge = hub.challenge();
    let ToNode::Challenge { nonce, .. } = &challenge else { unreachable!() };
    let nonce = nonce.clone();
    if send(&mut sink, &challenge).await.is_err() {
        return;
    }

    let hello = match tokio::time::timeout(HELLO_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<ToCoordinator>(&t) {
            Ok(ToCoordinator::Hello(h)) => h,
            _ => {
                let _ = send(&mut sink, &ToNode::Reject { reason: "expected hello".into() }).await;
                return;
            }
        },
        _ => return,
    };

    let (tx, mut rx) = unbounded_channel::<ToNode>();
    let node_id = hello.node_id.clone();
    // POOL73: orders to a node that checks them go signed, bound to this
    // session's challenge and numbered.
    let order_key = hub.order_key_for(&hello.version);
    let (order_node, order_session) = (node_id.clone(), nonce.clone());
    let wallet = hello.wallet.clone();
    let session_id = match hub.admit(&nonce, hello, ip, tx) {
        Ok(s) => s,
        Err(reason) => {
            warn!(%reason, "Pool hello rejected");
            let _ = send(&mut sink, &ToNode::Reject { reason }).await;
            return;
        }
    };
    // The daemon's key is its owner's identity: welcome it now (POOL46).
    crate::agent::welcome_node(&hub, &node_id, wallet.as_deref(), ip);

    let writer = tokio::spawn(async move {
        let mut counter = 0u64;
        while let Some(msg) = rx.recv().await {
            let msg = match order_key {
                Some(key) if hyverk_pool::order::must_be_signed(&msg) => {
                    counter += 1;
                    hyverk_pool::order::sign(
                        &key,
                        &hyverk_pool::order::SignedOrder {
                            node_id: order_node.clone(),
                            session: order_session.clone(),
                            counter,
                            expires: crate::hub::unix_now() + hyverk_pool::order::ORDER_TTL_SECS,
                            order: msg,
                        },
                    )
                }
                _ => msg,
            };
            // A node that does not read its control socket must not grow
            // the hub's memory without bound (audit ESC-7): past the cap,
            // the session ends and the node reconnects.
            if rx.len() > crate::hub::MAX_PENDING_TO_NODE {
                warn!(pending = rx.len(), "Pool node reads too slowly; dropping its session");
                break;
            }
            if send(&mut sink, &msg).await.is_err() {
                break;
            }
        }
    });

    let mut writer = writer;
    let mut how = Departure::Closed;
    // Why the session ended, logged and counted for the monitor.
    let cause: &'static str = loop {
        let next = tokio::select! {
            // The writer gave up (socket gone, or the node fell too far
            // behind): the session is over.
            _ = &mut writer => break "send failed",
            n = tokio::time::timeout(idle_timeout(), stream.next()) => n,
        };
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(_))) => break "read error",
            Ok(None) => break "socket closed",
            Err(_) => {
                how = Departure::Silent;
                break "silent";
            }
        };
        match msg {
            Message::Text(t) => match serde_json::from_str::<ToCoordinator>(&t) {
                Ok(m) => hub.on_session_message(&node_id, session_id, m),
                Err(e) => debug!(error = %e, "Unparseable pool message"),
            },
            Message::Close(_) => break "closed by node",
            _ => {}
        }
    };
    warn!(node = %crate::hub::short(&node_id), session = session_id, cause, "Pool session ended");
    hub.session_ended(cause);
    hub.disconnect_as(&node_id, session_id, how);
    writer.abort();
}

async fn send<S>(sink: &mut S, msg: &ToNode) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

#[cfg(test)]
mod feed_tests {
    use std::time::Duration;

    /// A quiet feed still sends a frame every period, so a client can tell
    /// a live stream from a dead one; a change goes out at once; the stream
    /// ends with the hub. Negative control: before the period, nothing.
    #[tokio::test]
    async fn the_feed_repeats_itself_when_nothing_changes() {
        use futures_util::StreamExt;
        let (tx, rx) = tokio::sync::watch::channel::<std::sync::Arc<str>>("a".into());
        let every = Duration::from_millis(80);
        let mut frames = Box::pin(super::feed_frames(rx, every));
        assert_eq!(&*frames.next().await.unwrap(), "a", "current frame at once");
        let quiet = tokio::time::timeout(Duration::from_millis(40), frames.next()).await;
        assert!(quiet.is_err(), "nothing before the period");
        assert_eq!(&*frames.next().await.unwrap(), "a", "repeated after the period");
        tx.send_replace("b".into());
        let t = std::time::Instant::now();
        assert_eq!(&*frames.next().await.unwrap(), "b");
        assert!(t.elapsed() < every, "a change goes out at once");
        drop(tx);
        assert!(frames.next().await.is_none());
    }
}

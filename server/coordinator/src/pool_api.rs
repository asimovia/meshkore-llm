//! HTTP surface of the pool.
//!
//! - `GET  /pool/v1/ws`: node control session (challenge, signed hello,
//!   assignments). See `hyverk_pool::protocol`.
//! - `POST /pool/v1/route`: a registered node asks where to send its owner's
//!   request. Signed per call; see `hyverk_pool::identity`.
//! - `GET  /pool/v1/status`: aggregate pool state, no addresses or keys.

use crate::pool::{unix_now, PoolHub, RouteError};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use hyverk_pool::identity::{self, SignedRequest};
use hyverk_pool::protocol::{ToCoordinator, ToNode};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use tracing::{debug, warn};

const ROUTE_PATH: &str = "/pool/v1/route";
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Nodes ping every 20 s; three missed pings means the node is gone even if
/// TCP has not noticed yet.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Control messages are small; anything larger is not a pool message.
const MAX_CONTROL_FRAME: usize = 64 * 1024;

pub fn router(hub: Arc<PoolHub>) -> Router {
    Router::new()
        .route("/pool/v1/ws", get(ws_upgrade))
        .route(ROUTE_PATH, post(route))
        .route("/pool/v1/status", get(status))
        .with_state(hub)
}

async fn status(State(hub): State<Arc<PoolHub>>) -> impl IntoResponse {
    Json(hub.status())
}

async fn route(State(hub): State<Arc<PoolHub>>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (Some(node), Some(ts), Some(nonce), Some(sig)) = (
        header(identity::HEADER_NODE),
        header(identity::HEADER_TS).and_then(|t| t.parse::<u64>().ok()),
        header(identity::HEADER_NONCE),
        header(identity::HEADER_SIG),
    ) else {
        return error(StatusCode::UNAUTHORIZED, "missing signature headers");
    };
    let signed = SignedRequest { node, ts, nonce, sig };
    if let Err(e) = identity::verify_request(&signed, "POST", ROUTE_PATH, &body, unix_now()) {
        return error(StatusCode::UNAUTHORIZED, &e.to_string());
    }
    if !hub.remember_nonce(&signed.node, &signed.nonce) {
        return error(StatusCode::UNAUTHORIZED, "nonce already used");
    }
    match hub.route(&signed.node) {
        Ok(r) => Json(r).into_response(),
        Err(RouteError::UnknownNode) => error(
            StatusCode::FORBIDDEN,
            "node is not connected; only running nodes can use the pool",
        ),
        Err(RouteError::NotServing) => {
            let mut resp = (StatusCode::SERVICE_UNAVAILABLE, Json(hub.status())).into_response();
            resp.headers_mut().insert("retry-after", "30".parse().unwrap());
            resp
        }
    }
}

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": msg }))).into_response()
}

async fn ws_upgrade(ws: WebSocketUpgrade, State(hub): State<Arc<PoolHub>>) -> impl IntoResponse {
    ws.max_message_size(MAX_CONTROL_FRAME)
        .on_upgrade(move |socket| session(socket, hub))
}

async fn session(socket: WebSocket, hub: Arc<PoolHub>) {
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
    let session_id = match hub.admit(&nonce, hello, tx) {
        Ok(s) => s,
        Err(reason) => {
            warn!(%reason, "Pool hello rejected");
            let _ = send(&mut sink, &ToNode::Reject { reason }).await;
            return;
        }
    };

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if send(&mut sink, &msg).await.is_err() {
                break;
            }
        }
    });

    loop {
        let msg = match tokio::time::timeout(IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(_) => break,
            Err(_) => {
                warn!(node = %&node_id[..12], "Pool session silent; dropping it");
                break;
            }
        };
        match msg {
            Message::Text(t) => match serde_json::from_str::<ToCoordinator>(&t) {
                Ok(m) => hub.on_message(&node_id, m),
                Err(e) => debug!(error = %e, "Unparseable pool message"),
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    hub.disconnect(&node_id, session_id);
    writer.abort();
}

async fn send<S>(sink: &mut S, msg: &ToNode) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

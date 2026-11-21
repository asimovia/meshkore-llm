//! Link relay: pairs two signed WebSockets and forwards binary frames.
//!
//! The opener's socket waits here until the target accepts with the stream
//! id the hub sent it. Frames are forwarded as they arrive, one task per
//! direction so a slow reader on one side never blocks the other. A side
//! that stays silent gets a ping every [`KEEPALIVE`], which keeps idle RPC
//! connections open through proxies that drop quiet sockets.

use crate::hub::{LinkGuard, PoolHub};
use axum::extract::ws::{Message, WebSocket};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// How long an opener waits for the target to accept.
pub const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE: Duration = Duration::from_secs(20);
/// Pending entries whose opener never finished its upgrade.
const PENDING_TTL: Duration = Duration::from_secs(30);

struct Pending {
    target: String,
    tx: oneshot::Sender<WebSocket>,
    created: Instant,
}

#[derive(Default)]
pub struct Relay {
    pending: Mutex<HashMap<String, Pending>>,
}

pub enum AcceptError {
    Unknown,
    WrongNode,
}

impl Relay {
    /// Register a stream the hub just offered to `target`.
    pub fn expect(&self, stream: String, target: String) -> oneshot::Receiver<WebSocket> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(stream, Pending { target, tx, created: Instant::now() });
        rx
    }

    /// Claim a pending stream. Only the node it was offered to may take it.
    pub fn claim(&self, stream: &str, by: &str) -> Result<oneshot::Sender<WebSocket>, AcceptError> {
        let mut pending = self.pending.lock().unwrap();
        match pending.get(stream) {
            None => Err(AcceptError::Unknown),
            Some(p) if p.target != by => Err(AcceptError::WrongNode),
            Some(_) => Ok(pending.remove(stream).unwrap().tx),
        }
    }

    pub fn forget(&self, stream: &str) {
        self.pending.lock().unwrap().remove(stream);
    }

    pub fn sweep(&self) {
        let now = Instant::now();
        self.pending.lock().unwrap().retain(|_, p| now.duration_since(p.created) < PENDING_TTL);
    }
}

/// Run one opened link to completion.
pub async fn run_opened(
    mut socket: WebSocket,
    accepted: oneshot::Receiver<WebSocket>,
    stream: String,
    relay: Arc<Relay>,
    hub: Arc<PoolHub>,
    guard: LinkGuard,
) {
    let peer = match tokio::time::timeout(ACCEPT_TIMEOUT, accepted).await {
        Ok(Ok(peer)) => peer,
        _ => {
            relay.forget(&stream);
            let _ = socket.close().await;
            return;
        }
    };
    splice(socket, peer, &hub).await;
    drop(guard);
}

async fn splice(a: WebSocket, b: WebSocket, hub: &PoolHub) {
    let (a_tx, a_rx) = a.split();
    let (b_tx, b_rx) = b.split();
    let ab = pump(a_rx, b_tx, hub);
    let ba = pump(b_rx, a_tx, hub);
    tokio::pin!(ab, ba);
    // When one side stops sending, the other has nothing left to receive:
    // it gets a close frame, and the ended side's socket drops with the
    // unfinished pump when this function returns.
    let mut tx = tokio::select! {
        b_tx = &mut ab => b_tx,
        a_tx = &mut ba => a_tx,
    };
    let _ = tx.close().await;
}

async fn pump(
    mut rx: SplitStream<WebSocket>,
    mut tx: SplitSink<WebSocket, Message>,
    hub: &PoolHub,
) -> SplitSink<WebSocket, Message> {
    loop {
        let msg = match tokio::time::timeout(KEEPALIVE, rx.next()).await {
            Err(_) => {
                if tx.send(Message::Ping(Default::default())).await.is_err() {
                    break;
                }
                continue;
            }
            Ok(Some(Ok(m))) => m,
            Ok(_) => break,
        };
        match msg {
            Message::Binary(b) => {
                hub.relay_bytes.fetch_add(b.len() as u64, Ordering::Relaxed);
                if tx.send(Message::Binary(b)).await.is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_target_claims_and_only_once() {
        let relay = Relay::default();
        let _rx = relay.expect("s1".into(), "node-b".into());
        assert!(matches!(relay.claim("s1", "node-c"), Err(AcceptError::WrongNode)));
        assert!(relay.claim("s1", "node-b").is_ok());
        assert!(matches!(relay.claim("s1", "node-b"), Err(AcceptError::Unknown)));
    }
}

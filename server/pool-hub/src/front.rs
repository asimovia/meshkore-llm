//! The front door (POOL29, decision 2026-11-25-hub-front-door).
//!
//! `POST /v1/chat/completions` for clients holding an API key the operator
//! issued. Behind it, any number of clusters and machines; the client sees
//! one OpenAI-compatible endpoint.
//!
//! Rules, from the operator:
//!
//! - While no cluster serves, a new request is refused at once (503 with
//!   `Retry-After`). Nothing is queued while the pool is down.
//! - Requests wait in one FIFO queue in the hub and go to clusters as their
//!   engine slots free: three at once go one, two, three.
//! - An accepted request is answered unless its client hangs up. If its
//!   cluster fails before the first byte, it goes to another cluster (or to
//!   the reformed one). A failure in the middle of a stream ends it with an
//!   error event, since a stream cannot be replayed.
//! - A client that hangs up frees its slot and its link, and the head
//!   cancels the generation.
//!
//! Keys: `api-keys.txt` beside this crate lists `<name> <sha256 of key>`.
//! Only hashes live in the repository; the keys go to their holders.

use crate::demo::AxumWsIo;
use crate::hub::{FrontSlot, LinkError, PoolHub};
use crate::relay::ACCEPT_TIMEOUT;
use crate::AppState;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Requests waiting at once; past this a new one is told the pool is busy.
pub const MAX_QUEUE: usize = 64;
/// How long an accepted request waits for a slot, reforms included.
pub const MAX_WAIT: Duration = Duration::from_secs(15 * 60);
/// Attempts on a cluster that failed before answering.
const ATTEMPTS: usize = 3;
/// How long a head may take to start a streamed answer.
const FIRST_BYTE_STREAM: Duration = Duration::from_secs(20 * 60);
/// A non-streamed answer starts only when it is complete: the head's gate
/// gives it 60 minutes (the node's `head::NON_STREAM_TOTAL`).
const FIRST_BYTE_WHOLE: Duration = Duration::from_secs(60 * 60);

/// How long the next attempt may wait for the head's first byte, or `None`
/// when the request has used up its total: [`MAX_WAIT`] in the queue plus
/// one first-byte allowance, whatever the number of attempts. Without the
/// total, a hung head held a request for three full allowances (audit INT-3).
pub fn first_byte_budget(stream: bool, since_accepted: Duration) -> Option<Duration> {
    let one = if stream { FIRST_BYTE_STREAM } else { FIRST_BYTE_WHOLE };
    let left = (MAX_WAIT + one).checked_sub(since_accepted)?;
    (!left.is_zero()).then(|| left.min(one))
}
const MAX_BODY: usize = 8 * 1024 * 1024;
/// A head's gate sets this on the one failure worth another cluster: its
/// engine could not be reached at all (the node's `head::RETRY_HEADER`).
pub const RETRY_HEADER: &str = "x-hyverk-retry";

/// Whether an answer from a head means "try another cluster". A 5xx with a
/// body is the answer (a template error, a timeout after minutes of work):
/// sending it three more times burns the pool and hides the error from the
/// client (audit INT-1). Only an engine that never ran the request retries.
pub fn retry_elsewhere(status: StatusCode, headers: &HeaderMap) -> bool {
    status.is_server_error() && headers.contains_key(RETRY_HEADER)
}

type Keys = Vec<(String, [u8; 32])>;

/// The keys the door accepts now. They start as `api-keys.txt` compiled
/// into the binary. When `HYVERK_API_KEYS_FILE` names a file, that file
/// replaces them and is read again whenever it changes, so issuing or
/// revoking a key no longer means a deploy, which restarts the hub and
/// reforms every cluster (audit INT-2).
pub struct KeyStore {
    path: Option<std::path::PathBuf>,
    keys: std::sync::RwLock<Arc<Keys>>,
    seen: Mutex<Option<std::time::SystemTime>>,
}

impl KeyStore {
    pub fn new(builtin: &str, path: Option<std::path::PathBuf>) -> Self {
        let store = Self { path, keys: std::sync::RwLock::new(Arc::new(parse_keys(builtin))), seen: Mutex::new(None) };
        store.refresh();
        store
    }

    pub fn current(&self) -> Arc<Keys> {
        self.keys.read().unwrap().clone()
    }

    /// Read the file again when its modification time moved. A file that
    /// cannot be read or holds no valid entry changes nothing: a slip of
    /// the hand must not lock every holder out.
    pub fn refresh(&self) {
        let Some(path) = &self.path else { return };
        let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else { return };
        let mut seen = self.seen.lock().unwrap();
        if *seen == Some(modified) {
            return;
        }
        *seen = Some(modified);
        let keys = std::fs::read_to_string(path).map(|t| parse_keys(&t)).unwrap_or_default();
        if keys.is_empty() {
            warn!(path = %path.display(), "Key file has no valid entry; keeping the keys in use");
            return;
        }
        info!(path = %path.display(), keys = keys.len(), "Front-door keys loaded");
        *self.keys.write().unwrap() = Arc::new(keys);
    }
}

pub static KEYS: LazyLock<KeyStore> = LazyLock::new(|| {
    let path = std::env::var_os("HYVERK_API_KEYS_FILE").filter(|p| !p.is_empty()).map(Into::into);
    KeyStore::new(include_str!("../api-keys.txt"), path)
});

/// Wait until no front-door request is queued or running, or `limit`
/// passes. True when the door is empty. For a clean stop: call
/// [`PoolHub::begin_drain`] first so nothing new comes in.
pub async fn drained(hub: &PoolHub, queue: &Queue, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if queue.len() == 0 && hub.front_in_flight() == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub fn parse_keys(text: &str) -> Vec<(String, [u8; 32])> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (name, hash) = l.split_once(char::is_whitespace)?;
            let bytes: [u8; 32] = hex::decode(hash.trim()).ok()?.try_into().ok()?;
            Some((name.to_string(), bytes))
        })
        .collect()
}

/// The key's holder, when `Authorization: Bearer <key>` is one we issued.
pub fn authorise<'a>(keys: &'a [(String, [u8; 32])], headers: &HeaderMap) -> Option<&'a str> {
    let key = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?.trim();
    if key.is_empty() {
        return None;
    }
    let digest: [u8; 32] = Sha256::digest(key.as_bytes()).into();
    keys.iter().find(|(_, h)| constant_eq(h, &digest)).map(|(n, _)| n.as_str())
}

fn constant_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// One FIFO queue for the whole hub. A request takes a ticket; only the
/// oldest ticket may take a free slot.
#[derive(Default)]
pub struct Queue {
    waiting: Mutex<VecDeque<u64>>,
    next: AtomicU64,
}

pub struct Ticket<'a> {
    queue: &'a Queue,
    pub id: u64,
}

impl Queue {
    /// `None` when the queue is full.
    pub fn join(&self) -> Option<Ticket<'_>> {
        let mut w = self.waiting.lock().unwrap();
        if w.len() >= MAX_QUEUE {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        w.push_back(id);
        Some(Ticket { queue: self, id })
    }

    pub fn len(&self) -> usize {
        self.waiting.lock().unwrap().len()
    }

    fn is_first(&self, id: u64) -> bool {
        self.waiting.lock().unwrap().front() == Some(&id)
    }

    fn leave(&self, id: u64) {
        self.waiting.lock().unwrap().retain(|t| *t != id);
    }

    /// Put an accepted request back at the head of the line after its
    /// cluster failed: it was first, so it stays first.
    fn rejoin_first(&self, id: u64) {
        let mut w = self.waiting.lock().unwrap();
        if !w.contains(&id) {
            w.push_front(id);
        }
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.queue.leave(self.id);
    }
}

pub static QUEUE: LazyLock<Queue> = LazyLock::new(Queue::default);

/// How often a waiting streamed request sends a comment to its client.
/// Proxies cut a response that stays silent (Fly's after about a minute).
pub const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);
const KEEPALIVE: &[u8] = b": keepalive\n\n";

/// A streamed answer that starts at once: `: keepalive` comments every
/// `every` until `work` yields its first byte, then `work`'s own stream.
/// SSE clients ignore comment lines. Since the 200 is already sent, a
/// refusal from `work` (no slot in time, pool error) arrives as an error
/// event with the same JSON it would have had as a body. When the client
/// hangs up, `work` is dropped, which frees its place in the queue, its
/// slot and its link (audit INT-4).
pub fn with_keepalive<F>(work: F, every: Duration) -> Response
where
    F: std::future::Future<Output = Response> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        tokio::pin!(work);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        let resp = loop {
            tokio::select! {
                _ = tx.closed() => return,
                r = &mut work => break r,
                _ = tick.tick() => {
                    if tx.send(Ok(Bytes::from_static(KEEPALIVE))).await.is_err() {
                        return;
                    }
                }
            }
        };
        let sse = resp.status().is_success()
            && resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("text/event-stream"));
        if !sse {
            let json = http_body_util::Limited::new(resp.into_body(), 64 * 1024).collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            let json = String::from_utf8_lossy(&json).replace(['\n', '\r'], " ");
            let _ = tx.send(Ok(Bytes::from(format!("data: {json}\n\n")))).await;
            return;
        }
        let mut body = resp.into_body().into_data_stream();
        let mut started = false;
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                chunk = body.next() => {
                    let Some(chunk) = chunk else { return };
                    started = true;
                    let failed = chunk.is_err();
                    if tx.send(chunk.map_err(std::io::Error::other)).await.is_err() || failed {
                        return;
                    }
                }
                _ = tick.tick(), if !started => {
                    if tx.send(Ok(Bytes::from_static(KEEPALIVE))).await.is_err() {
                        return;
                    }
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)))
        .expect("static response parts")
}

/// Wait until `ticket` is first and a slot is free. `None` after
/// [`MAX_WAIT`].
pub async fn wait_turn(hub: &Arc<PoolHub>, queue: &Queue, ticket: &Ticket<'_>, deadline: Instant) -> Option<FrontSlot> {
    loop {
        let notified = hub.front_notify.notified();
        if queue.is_first(ticket.id) {
            if let Some(slot) = hub.reserve_front_slot() {
                queue.leave(ticket.id);
                hub.front_notify.notify_waiters();
                return Some(slot);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        // The tick covers wake-ups that land between the check and the wait.
        let _ = tokio::time::timeout((deadline - now).min(Duration::from_millis(500)), notified).await;
    }
}

fn openai_error(code: StatusCode, kind: &str, message: &str, retry_after: Option<u64>) -> Response {
    let mut r = (code, Json(serde_json::json!({ "error": { "message": message, "type": kind } }))).into_response();
    if let Some(s) = retry_after {
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s));
    }
    r
}

pub fn not_serving() -> Response {
    openai_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "pool_unavailable",
        "the pool cannot process requests right now; try again later",
        Some(30),
    )
}

/// `POST /v1/chat/completions`.
pub async fn chat(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let keys = KEYS.current();
    let Some(holder) = authorise(&keys, &headers) else {
        return openai_error(StatusCode::UNAUTHORIZED, "invalid_api_key", "missing or unknown API key", None);
    };
    if body.len() > MAX_BODY {
        return openai_error(StatusCode::PAYLOAD_TOO_LARGE, "invalid_request_error", "request body too large", None);
    }
    let Ok(serde_json::Value::Object(parsed)) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", "body must be a JSON object", None);
    };
    let stream = parsed.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    drop(parsed);
    // A hub that is stopping takes nothing new; what it holds, it finishes.
    if s.hub.is_draining() || !s.hub.is_serving() {
        return not_serving();
    }
    let Some(ticket) = QUEUE.join() else {
        return openai_error(StatusCode::SERVICE_UNAVAILABLE, "pool_busy", "the pool queue is full; try again shortly", Some(10));
    };
    let holder = holder.to_string();
    if stream {
        // Accepted: the answer starts now, so the wait in the queue and for
        // the first token is not silence to the proxies on the way.
        return with_keepalive(answer(s, holder, ticket, body, stream), KEEPALIVE_EVERY);
    }
    answer(s, holder, ticket, body, stream).await
}

/// Take an accepted request through the queue to a cluster.
async fn answer(s: AppState, holder: String, ticket: Ticket<'static>, body: Bytes, stream: bool) -> Response {
    let holder = holder.as_str();
    let accepted = Instant::now();
    let deadline = accepted + MAX_WAIT;
    for attempt in 1..=ATTEMPTS {
        let Some(slot) = wait_turn(&s.hub, &QUEUE, &ticket, deadline).await else {
            warn!(holder, waited_s = accepted.elapsed().as_secs(), "Front door: no slot in time");
            return openai_error(StatusCode::SERVICE_UNAVAILABLE, "pool_timeout", "the pool had no free slot in time", Some(30));
        };
        let generation = slot.generation;
        let Some(budget) = first_byte_budget(stream, accepted.elapsed()) else {
            warn!(holder, waited_s = accepted.elapsed().as_secs(), "Front door: request used up its total time");
            return openai_error(StatusCode::GATEWAY_TIMEOUT, "pool_timeout", "the pool did not answer in time", Some(30));
        };
        match forward(&s, slot, body.clone(), budget).await {
            Ok(resp) => {
                info!(holder, generation, attempt, queued_ms = accepted.elapsed().as_millis() as u64, "Front door request dispatched");
                return resp;
            }
            Err(e) => {
                warn!(holder, generation, attempt, error = %e, "Front door: cluster failed before answering; retrying");
                QUEUE.rejoin_first(ticket.id);
            }
        }
    }
    openai_error(StatusCode::BAD_GATEWAY, "pool_error", "the pool failed to answer after several attempts", Some(30))
}

/// Send the request to the slot's cluster. `Err` means nothing reached the
/// client yet, so the caller may try another cluster.
async fn forward(s: &AppState, slot: FrontSlot, body: Bytes, first_byte: Duration) -> Result<Response, String> {
    let (stream, head, guard) = s.hub.open_front_link(slot.generation).map_err(|e: LinkError| e.as_str().to_string())?;
    let accepted = s.relay.expect(stream.clone(), head);
    let socket = match tokio::time::timeout(ACCEPT_TIMEOUT, accepted).await {
        Ok(Ok(ws)) => ws,
        _ => {
            s.relay.forget(&stream);
            return Err("the head did not accept the link".into());
        }
    };
    let io = hyper_util::rt::TokioIo::new(AxumWsIo::new(socket));
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.map_err(|e| e.to_string())?;
    let conn = AbortOnDrop(tokio::spawn(conn));
    let req = hyper::Request::post("/v1/chat/completions")
        .header("host", "head")
        .header("content-type", "application/json")
        .body(Full::new(body))
        .map_err(|e| e.to_string())?;
    let resp = tokio::time::timeout(first_byte, sender.send_request(req))
        .await
        .map_err(|_| "the head took too long to answer".to_string())?
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if retry_elsewhere(status, resp.headers()) {
        return Err(format!("the head answered {status}: its engine is unreachable"));
    }
    let content_type = resp.headers().get(header::CONTENT_TYPE).cloned();
    let sse = content_type.as_ref().and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("text/event-stream"));
    // Everything that keeps the request alive travels with the body: when
    // the client hangs up, axum drops it, the link closes and the head
    // cancels the generation.
    let keep = (slot, guard, conn, sender);
    let upstream = resp.into_body().into_data_stream();
    let body = futures_util::stream::unfold((upstream, Some(keep), false), move |(mut up, keep, done)| async move {
        if done {
            return None;
        }
        match up.next().await {
            Some(Ok(chunk)) => Some((Ok::<Bytes, std::io::Error>(chunk), (up, keep, false))),
            Some(Err(e)) => {
                warn!(error = %e, "Front door: stream broke mid-answer");
                let tail = if sse {
                    Bytes::from_static(
                        b"data: {\"error\":{\"message\":\"the pool lost the cluster in the middle of the answer\",\"type\":\"pool_error\"}}\n\n",
                    )
                } else {
                    Bytes::new()
                };
                drop(keep);
                Some((Ok(tail), (up, None, true)))
            }
            None => None,
        }
    });
    let mut out = Response::builder().status(status);
    if let Some(ct) = content_type {
        out = out.header(header::CONTENT_TYPE, ct);
    }
    out.body(Body::from_stream(body)).map_err(|e| e.to_string())
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `GET /v1/models`: what the door serves now.
pub async fn models(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if authorise(&KEYS.current(), &headers).is_none() {
        return openai_error(StatusCode::UNAUTHORIZED, "invalid_api_key", "missing or unknown API key", None);
    }
    let st = s.hub.status();
    match (st.model_id, st.model_name) {
        (Some(id), Some(name)) if s.hub.is_serving() => Json(serde_json::json!({
            "object": "list",
            "data": [{ "id": id, "object": "model", "owned_by": "meshkore-llm", "name": name }],
        }))
        .into_response(),
        _ => not_serving(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Vec<(String, [u8; 32])> {
        let h = hex::encode(Sha256::digest(b"secret-1"));
        parse_keys(&format!("# comment\nreddit {h}\nbad-line\nshort abcd\n"))
    }

    fn bearer(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_str(v).unwrap());
        h
    }

    #[test]
    fn only_issued_keys_pass() {
        let k = keys();
        assert_eq!(k.len(), 1, "malformed lines are skipped");
        assert_eq!(authorise(&k, &bearer("Bearer secret-1")), Some("reddit"));
        // Negative controls.
        assert_eq!(authorise(&k, &bearer("Bearer secret-2")), None);
        assert_eq!(authorise(&k, &bearer("secret-1")), None, "scheme required");
        assert_eq!(authorise(&k, &bearer("Bearer ")), None);
        assert_eq!(authorise(&k, &HeaderMap::new()), None);
    }

    #[test]
    fn only_a_marked_5xx_goes_to_another_cluster() {
        let mut marked = HeaderMap::new();
        marked.insert(RETRY_HEADER, HeaderValue::from_static("1"));
        assert!(retry_elsewhere(StatusCode::BAD_GATEWAY, &marked));
        // Negative controls: the head's own 5xx is the answer, and the mark
        // means nothing on a success.
        assert!(!retry_elsewhere(StatusCode::BAD_GATEWAY, &HeaderMap::new()));
        assert!(!retry_elsewhere(StatusCode::INTERNAL_SERVER_ERROR, &HeaderMap::new()));
        assert!(!retry_elsewhere(StatusCode::OK, &marked));
    }

    #[test]
    fn a_request_has_one_total_however_many_attempts() {
        let m = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(first_byte_budget(true, Duration::ZERO), Some(m(20)));
        assert_eq!(first_byte_budget(false, Duration::ZERO), Some(m(60)));
        // A second attempt after 15 min in the queue and 20 min on a hung
        // head has nothing left; a third never runs.
        assert_eq!(first_byte_budget(true, m(30)), Some(m(5)));
        assert_eq!(first_byte_budget(true, m(35)), None);
        assert_eq!(first_byte_budget(true, m(90)), None);
        assert_eq!(first_byte_budget(false, m(70)), Some(m(5)));
        // Negative control: a request fresh out of a long queue keeps a full allowance.
        assert_eq!(first_byte_budget(true, m(15)), Some(m(20)));
    }

    #[test]
    fn the_shipped_key_file_parses() {
        // Every non-comment line of the real file must be a valid entry.
        let text = include_str!("../api-keys.txt");
        let lines = text.lines().filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#')).count();
        assert_eq!(parse_keys(text).len(), lines);
    }

    #[test]
    fn queue_is_fifo_bounded_and_forgets_dropped_tickets() {
        let q = Queue::default();
        let a = q.join().unwrap();
        let b = q.join().unwrap();
        assert!(q.is_first(a.id) && !q.is_first(b.id));
        drop(a); // the client hung up while waiting
        assert!(q.is_first(b.id));
        q.leave(b.id); // b took a slot
        q.rejoin_first(b.id); // its cluster failed: b goes back to the front
        let c = q.join().unwrap();
        assert!(q.is_first(b.id) && !q.is_first(c.id));
        drop(b);
        drop(c);
        let held: Vec<_> = (0..MAX_QUEUE).map(|_| q.join().unwrap()).collect();
        assert!(q.join().is_none(), "full queue refuses");
        drop(held);
        assert_eq!(q.len(), 0);
    }

    fn sse(after: Duration) -> impl std::future::Future<Output = Response> + Send + 'static {
        async move {
            tokio::time::sleep(after).await;
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from("data: token\n\n"))
                .unwrap()
        }
    }

    async fn text(r: Response) -> String {
        String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    /// Audit INT-4: a streamed request that waits is not silent. Negative
    /// control: one that is answered before the first interval gets no
    /// comment at all.
    #[tokio::test]
    async fn a_waiting_stream_sends_keepalives_until_its_first_byte() {
        let r = with_keepalive(sse(Duration::from_millis(350)), Duration::from_millis(100));
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
        let body = text(r).await;
        let beats = body.matches(": keepalive\n\n").count();
        assert!((2..=4).contains(&beats), "{body:?}");
        assert!(body.ends_with("data: token\n\n"), "{body:?}");

        let quick = text(with_keepalive(sse(Duration::ZERO), Duration::from_millis(100))).await;
        assert_eq!(quick, "data: token\n\n");
    }

    #[tokio::test]
    async fn a_refusal_after_the_wait_is_an_error_event_and_a_hang_up_stops_the_work() {
        let refused = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            openai_error(StatusCode::SERVICE_UNAVAILABLE, "pool_timeout", "the pool had no free slot in time", Some(30))
        };
        let body = text(with_keepalive(refused, Duration::from_secs(10))).await;
        let event: serde_json::Value = serde_json::from_str(body.strip_prefix("data: ").unwrap().trim()).unwrap();
        assert_eq!(event["error"]["type"], "pool_timeout");

        // The client hangs up while waiting: the work (queue ticket, slot,
        // link) is dropped instead of running on.
        struct Flag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Flag(dropped.clone());
        let r = with_keepalive(
            async move {
                let _held = flag;
                std::future::pending::<Response>().await
            },
            Duration::from_secs(10),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!dropped.load(Ordering::SeqCst), "still waiting while the client listens");
        drop(r);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(dropped.load(Ordering::SeqCst));
    }

    /// Audit INT-2: keys change without a new build. Negative controls: a
    /// revoked key stops working, and a broken file changes nothing.
    #[test]
    fn keys_reload_from_their_file_when_it_changes() {
        let line = |name: &str, key: &str| format!("{name} {}\n", hex::encode(Sha256::digest(key.as_bytes())));
        let path = std::env::temp_dir().join(format!("hyverk-keys-{}-{:?}", std::process::id(), std::thread::current().id()));
        let write = |text: &str, age_secs: u64| {
            std::fs::write(&path, text).unwrap();
            let t = std::time::SystemTime::now() - Duration::from_secs(age_secs);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
        };
        let _ = std::fs::remove_file(&path);
        let store = KeyStore::new(&line("builtin", "k0"), Some(path.clone()));
        let holder = |key: &str| authorise(&store.current(), &bearer(&format!("Bearer {key}"))).map(str::to_string);
        assert_eq!(holder("k0").as_deref(), Some("builtin"), "no file yet: the compiled keys");

        write(&line("alice", "k1"), 30);
        store.refresh();
        assert_eq!(holder("k1").as_deref(), Some("alice"));
        assert_eq!(holder("k0"), None, "the file replaces the compiled keys");

        write(&(line("alice", "k1") + &line("bob", "k2")), 20);
        store.refresh();
        assert_eq!(holder("k2").as_deref(), Some("bob"));

        write(&line("bob", "k2"), 10);
        store.refresh();
        assert_eq!(holder("k1"), None, "revoked");

        write("not a key file\n", 0);
        store.refresh();
        assert_eq!(holder("k2").as_deref(), Some("bob"), "a broken file keeps the keys in use");
        let _ = std::fs::remove_file(&path);
    }
}

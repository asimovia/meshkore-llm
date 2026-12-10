//! The front door (POOL29, decision 2026-11-25-hub-front-door).
//!
//! `POST /v1/chat/completions` for clients holding an API key the operator
//! issued. Behind it, any number of clusters and machines; the client sees
//! one OpenAI-compatible endpoint.
//!
//! Rules:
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
//! Keys: `api-keys.txt` beside this crate lists `<name> <sha256 of key>`,
//! optionally followed by a plan (`internal`, `metered`, `demo`) and a
//! daily quota (`daily=<tokens>`), see [`crate::credits`]. Only hashes live
//! in the repository; the keys go to their holders.

use crate::credits::{KeyPlan, UsageMeter};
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
use hyverk_pool::identity;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Slots of a cluster that requests of ordinary keys leave free for the
/// priority ones (the try-it page), so a try never waits for a long batch
/// answer to end. A one-slot cluster is never closed to batch work.
pub const BATCH_KEEPS_FREE: u32 = 1;

/// Requests waiting at once; past this a new one is told the pool is busy.
pub const MAX_QUEUE: usize = 64;
/// How long an accepted request waits for a slot, reforms included: as
/// long as it takes. A copy that loads for forty
/// minutes answers after forty minutes; the client may hang up.
pub const MAX_WAIT: Duration = hyverk_pool::NO_LIMIT;
/// Attempts on a cluster that failed before answering.
const ATTEMPTS: usize = 3;
/// How long a head may take to start an answer: no limit (a reasoning
/// model on a slow copy thinks for minutes). A dead link still ends it.
const FIRST_BYTE_STREAM: Duration = hyverk_pool::NO_LIMIT;
const FIRST_BYTE_WHOLE: Duration = hyverk_pool::NO_LIMIT;

/// How long the next attempt may wait for the head's first byte, or `None`
/// when the request has used up its total: [`MAX_WAIT`] in the queue plus
/// one first-byte allowance, whatever the number of attempts. Without the
/// total, a hung head held a request for three full allowances (audit INT-3).
pub fn first_byte_budget(stream: bool, since_accepted: Duration) -> Option<Duration> {
    let one = if stream { FIRST_BYTE_STREAM } else { FIRST_BYTE_WHOLE };
    let left = (MAX_WAIT + one).checked_sub(since_accepted)?;
    (!left.is_zero()).then(|| left.min(one))
}
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// Pause before attempt 2 and 3 on another (or the reformed) cluster, so a
/// failure that a reform will fix in seconds does not use up every attempt
/// in one go (INT-5).
const BACKOFF: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(5)];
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
    plans: std::sync::RwLock<Arc<HashMap<String, KeyPlan>>>,
    /// Holders whose spend a wallet pays (`wallet=mkw_...` in the key file).
    wallets: std::sync::RwLock<Arc<HashMap<String, String>>>,
    /// Bound holders served even with their wallet in the red (`overdraft`).
    overdraft: std::sync::RwLock<Arc<std::collections::HashSet<String>>>,
    seen: Mutex<Option<std::time::SystemTime>>,
}

impl KeyStore {
    pub fn new(builtin: &str, path: Option<std::path::PathBuf>) -> Self {
        let store = Self {
            path,
            keys: std::sync::RwLock::new(Arc::new(parse_keys(builtin))),
            plans: std::sync::RwLock::new(Arc::new(parse_plans(builtin))),
            wallets: std::sync::RwLock::new(Arc::new(parse_wallets(builtin))),
            overdraft: std::sync::RwLock::new(Arc::new(parse_overdraft(builtin))),
            seen: Mutex::new(None),
        };
        store.refresh();
        store
    }

    pub fn current(&self) -> Arc<Keys> {
        self.keys.read().unwrap().clone()
    }

    /// The plan of `holder` (metered when the file says nothing and the
    /// holder is not one of ours; the open demo's own plan for `demo`).
    pub fn plan(&self, holder: &str) -> KeyPlan {
        if holder == DEMO_HOLDER {
            return KeyPlan::from_fields(holder, ["demo"].into_iter());
        }
        self.plans
            .read()
            .unwrap()
            .get(holder)
            .copied()
            .unwrap_or_else(|| KeyPlan::from_fields(holder, std::iter::empty()))
    }

    /// The wallet each bound holder's spend is charged to (POOL47).
    pub fn wallets(&self) -> HashMap<String, String> {
        self.wallets.read().unwrap().as_ref().clone()
    }

    /// Bound holders that are never refused for lack of credits (POOL47).
    pub fn overdraft(&self) -> std::collections::HashSet<String> {
        self.overdraft.read().unwrap().as_ref().clone()
    }

    /// Holders free of per-key caps.
    pub fn internal_holders(&self) -> Vec<String> {
        self.plans.read().unwrap().iter().filter(|(_, p)| p.is_internal()).map(|(n, _)| n.clone()).collect()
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
        let text = std::fs::read_to_string(path).unwrap_or_default();
        *self.plans.write().unwrap() = Arc::new(parse_plans(&text));
        *self.wallets.write().unwrap() = Arc::new(parse_wallets(&text));
        *self.overdraft.write().unwrap() = Arc::new(parse_overdraft(&text));
    }
}

pub static KEYS: LazyLock<KeyStore> = LazyLock::new(|| {
    let path = std::env::var_os("HYVERK_API_KEYS_FILE").filter(|p| !p.is_empty()).map(Into::into);
    KeyStore::new(include_str!(env!("HYVERK_API_KEYS_SRC")), path)
});

/// Wait until no front-door request is queued or running, or `limit`
/// passes. True when the door is empty. For a clean stop: call
/// [`PoolHub::begin_drain`] first so nothing new comes in.
pub async fn drained(hub: &PoolHub, queue: &Queue, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if queue.is_empty() && hub.front_in_flight() == 0 {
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
            let mut f = l.split_whitespace();
            let (name, hash) = (f.next()?, f.next()?);
            let bytes: [u8; 32] = hex::decode(hash).ok()?.try_into().ok()?;
            Some((name.to_string(), bytes))
        })
        .collect()
}

/// Each valid line's plan, from the fields after the hash.
pub fn parse_plans(text: &str) -> HashMap<String, KeyPlan> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (name, hash) = (f.next()?, f.next()?);
            (hex::decode(hash).ok()?.len() == 32).then(|| (name.to_string(), KeyPlan::from_fields(name, f)))
        })
        .collect()
}

/// Each valid line's wallet, from a `wallet=mkw_<hex>` field after the
/// hash (POOL47): the key says who asks, that wallet pays. Only a public
/// key is ever written here; a line whose wallet does not parse binds
/// nothing.
pub fn parse_wallets(text: &str) -> HashMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (name, hash) = (f.next()?, f.next()?);
            if hex::decode(hash).ok()?.len() != 32 {
                return None;
            }
            let wallet = f.find_map(|x| x.strip_prefix("wallet=")).and_then(crate::credits::parse_wallet)?;
            Some((name.to_string(), wallet))
        })
        .collect()
}

/// The holders whose line carries the word `overdraft` beside a wallet
/// (POOL47): our own consumers, which must never stop. Such a key is served
/// with its wallet at zero or below; the debt is booked against the wallet
/// and its machines' later earnings pay it. Without a valid wallet on the
/// same line the word means nothing.
pub fn parse_overdraft(text: &str) -> std::collections::HashSet<String> {
    let bound = parse_wallets(text);
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let name = f.next()?;
            (bound.contains_key(name) && f.any(|x| x == "overdraft")).then(|| name.to_string())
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

/// Requests one key may have waiting at once (ESC-6).
pub const MAX_QUEUED_PER_KEY: usize = 32;
/// Requests one key may have running at once. Past it, its next request
/// waits while other keys' requests go first.
pub const MAX_ACTIVE_PER_KEY: u32 = 4;

/// Why a request could not take a place in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueFull {
    /// The whole queue is full.
    Pool,
    /// This key has [`MAX_QUEUED_PER_KEY`] requests waiting.
    Key,
}

/// The hub's queue (POOL29, ESC-6): first come, first served within a key,
/// and round-robin between keys, so one holder with 64 requests open does
/// not shut every other holder out. A key at its concurrency cap is passed
/// over until one of its requests ends.
pub struct Queue {
    state: Mutex<QueueState>,
    next: AtomicU64,
    max_queued_per_key: usize,
    max_active_per_key: u32,
}

#[derive(Default)]
struct QueueState {
    /// Waiting tickets per key, oldest first.
    waiting: std::collections::HashMap<String, VecDeque<u64>>,
    /// Keys with tickets waiting, in the order they get their next turn.
    turn: VecDeque<String>,
    /// Requests running per key.
    running: std::collections::HashMap<String, u32>,
    /// Keys without per-key caps (internal holders, POOL37).
    uncapped: std::collections::HashSet<String>,
    /// Keys with a running cap of their own (the demo, POOL39).
    active_caps: std::collections::HashMap<String, u32>,
    /// Keys whose waiting requests take a free slot before anyone else's
    /// (the try-it page: a person trying it goes
    /// ahead of batch work; nothing running is cut).
    priority: std::collections::HashSet<String>,
    len: usize,
}

impl QueueState {
    /// The ticket that may take the next free slot.
    fn next(&self, max_active: u32) -> Option<u64> {
        let first = self.turn.iter().filter(|k| self.priority.contains(*k));
        let rest = self.turn.iter().filter(|k| !self.priority.contains(*k));
        first.chain(rest).find_map(|k| {
            let cap = self.active_caps.get(k).copied().unwrap_or(max_active);
            let capped = !self.uncapped.contains(k) && self.running.get(k).copied().unwrap_or(0) >= cap;
            if capped {
                return None;
            }
            self.waiting.get(k).and_then(|q| q.front().copied())
        })
    }

    fn remove(&mut self, key: &str, id: u64) -> bool {
        let Some(q) = self.waiting.get_mut(key) else { return false };
        let before = q.len();
        q.retain(|t| *t != id);
        let removed = q.len() != before;
        if removed {
            self.len -= 1;
        }
        if q.is_empty() {
            self.waiting.remove(key);
            self.turn.retain(|k| k != key);
        }
        removed
    }
}

pub struct Ticket<'a> {
    queue: &'a Queue,
    pub id: u64,
    pub key: String,
}

/// A request of `key` running on a slot: dropping it lets the key's next
/// request in.
pub struct Running<'a> {
    queue: &'a Queue,
    key: String,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut st = self.queue.state.lock().unwrap();
        if let Some(n) = st.running.get_mut(&self.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.running.remove(&self.key);
            }
        }
    }
}

impl Default for Queue {
    fn default() -> Self {
        Self::with_caps(MAX_QUEUED_PER_KEY, MAX_ACTIVE_PER_KEY)
    }
}

impl Queue {
    pub fn with_caps(max_queued_per_key: usize, max_active_per_key: u32) -> Self {
        Self { state: Mutex::default(), next: AtomicU64::new(0), max_queued_per_key, max_active_per_key }
    }

    /// Keys exempt from the per-key caps (internal holders).
    pub fn set_uncapped(&self, keys: impl IntoIterator<Item = String>) {
        self.state.lock().unwrap().uncapped = keys.into_iter().collect();
    }

    /// `key` runs at most `cap` requests at once.
    pub fn set_active_cap(&self, key: &str, cap: u32) {
        self.state.lock().unwrap().active_caps.insert(key.to_string(), cap);
    }

    pub fn join(&self, key: &str) -> Result<Ticket<'_>, QueueFull> {
        let mut st = self.state.lock().unwrap();
        if st.len >= MAX_QUEUE {
            return Err(QueueFull::Pool);
        }
        let mine = st.waiting.get(key).map_or(0, |q| q.len());
        if mine >= self.max_queued_per_key && !st.uncapped.contains(key) {
            return Err(QueueFull::Key);
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if mine == 0 {
            st.turn.push_back(key.to_string());
        }
        st.waiting.entry(key.to_string()).or_default().push_back(id);
        st.len += 1;
        Ok(Ticket { queue: self, id, key: key.to_string() })
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap().len
    }

    /// 1-based place of ticket `id` of `key` in the line: the requests
    /// that will go before it (older ones of its own tier; for an ordinary
    /// key, every priority one too), plus one.
    pub fn position(&self, key: &str, id: u64) -> usize {
        let guard = self.state.lock().unwrap();
        let st = &*guard;
        let mine = st.priority.contains(key);
        let mut ahead = 0;
        for (k, q) in &st.waiting {
            let prio = st.priority.contains(k);
            if mine && !prio {
                continue;
            }
            ahead += q.iter().filter(|t| (prio && !mine) || **t < id).count();
        }
        1 + ahead
    }

    pub fn is_priority(&self, key: &str) -> bool {
        self.state.lock().unwrap().priority.contains(key)
    }

    /// `key`'s waiting requests go before everyone else's.
    pub fn set_priority(&self, key: &str) {
        self.state.lock().unwrap().priority.insert(key.to_string());
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn is_first(&self, id: u64) -> bool {
        self.state.lock().unwrap().next(self.max_active_per_key) == Some(id)
    }

    /// `ticket` takes a slot: it leaves the queue, its key goes to the back
    /// of the turn order and counts one more request running.
    fn take(&self, ticket: &Ticket<'_>) -> Running<'_> {
        let mut st = self.state.lock().unwrap();
        st.remove(&ticket.key, ticket.id);
        *st.running.entry(ticket.key.clone()).or_insert(0) += 1;
        if st.waiting.contains_key(&ticket.key) {
            st.turn.retain(|k| *k != ticket.key);
            st.turn.push_back(ticket.key.clone());
        }
        Running { queue: self, key: ticket.key.clone() }
    }

    fn leave(&self, key: &str, id: u64) {
        self.state.lock().unwrap().remove(key, id);
    }

    /// Put an accepted request back at the head of the line after its
    /// cluster failed: it was first, so it stays first.
    fn rejoin_first(&self, ticket: &Ticket<'_>) {
        let mut st = self.state.lock().unwrap();
        let q = st.waiting.entry(ticket.key.clone()).or_default();
        if q.contains(&ticket.id) {
            return;
        }
        q.push_front(ticket.id);
        st.len += 1;
        st.turn.retain(|k| *k != ticket.key);
        st.turn.push_front(ticket.key.clone());
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.queue.leave(&self.key, self.id);
    }
}

pub static QUEUE: LazyLock<Queue> = LazyLock::new(|| {
    let q = Queue::default();
    q.set_active_cap(DEMO_HOLDER, DEMO_ACTIVE);
    q.set_priority(DEMO_HOLDER);
    q
});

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

/// Wait until `ticket` has its turn and a slot is free. `None` after
/// [`MAX_WAIT`].
pub async fn wait_turn<'q>(
    hub: &Arc<PoolHub>,
    queue: &'q Queue,
    ticket: &Ticket<'q>,
    deadline: Instant,
) -> Option<(FrontSlot, Running<'q>)> {
    loop {
        let notified = hub.front_notify.notified();
        if queue.is_first(ticket.id) {
            let keep_free = if queue.is_priority(&ticket.key) { 0 } else { BATCH_KEEPS_FREE };
            if let Some(slot) = hub.reserve_front_slot_keeping(keep_free) {
                let running = queue.take(ticket);
                hub.front_notify.notify_waiters();
                return Some((slot, running));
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

/// The error type of a refusal, kept on the response for the history
/// (never sent: extensions stay in the hub).
#[derive(Clone)]
pub(crate) struct ErrorKind(pub(crate) String);

/// Marks a response whose outcome is already in the history.
#[derive(Clone)]
struct Recorded;

/// A plan as the history names it.
fn plan_name(plan: &crate::credits::KeyPlan) -> &'static str {
    match plan.plan {
        crate::credits::Plan::Internal => "internal",
        crate::credits::Plan::Metered => "metered",
        crate::credits::Plan::Demo => "demo",
        crate::credits::Plan::Credits => "credits",
    }
}

fn record_outcome(hub: &PoolHub, plan: &str, r: &mut Response, ttfb_ms: Option<u64>) {
    if r.extensions().get::<Recorded>().is_some() {
        return;
    }
    let kind = r.extensions().get::<ErrorKind>().map(|k| k.0.as_str()).unwrap_or("");
    let outcome = crate::history::outcome(r.status().as_u16(), kind);
    hub.history.record_request(crate::hub::unix_now(), plan, outcome, ttfb_ms);
    r.extensions_mut().insert(Recorded);
}

pub(crate) fn openai_error(code: StatusCode, kind: &str, message: &str, retry_after: Option<u64>) -> Response {
    crate::metrics::count_rejection(kind);
    let mut r = (code, Json(serde_json::json!({ "error": { "message": message, "type": kind } }))).into_response();
    r.extensions_mut().insert(ErrorKind(kind.to_string()));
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

/// The request body, read only after the key was checked and never past
/// [`MAX_BODY`] (INT-5): axum's `Bytes` extractor read up to its own 2 MiB
/// default before anything else ran, for anyone, and refused larger bodies
/// in plain text instead of the OpenAI error format.
pub async fn read_body(body: Body) -> Result<Bytes, Response> {
    match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => Ok(b),
        Err(e) => {
            let too_large = std::error::Error::source(&e)
                .is_some_and(|s| s.is::<http_body_util::LengthLimitError>())
                || e.to_string().contains("length limit");
            Err(if too_large {
                openai_error(StatusCode::PAYLOAD_TOO_LARGE, "invalid_request_error", "request body too large", None)
            } else {
                openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", "could not read the request body", None)
            })
        }
    }
}

/// Holder name of requests that came in through the open demo (POOL39).
pub const DEMO_HOLDER: &str = "demo";
/// Demo requests one address may send per hour.
pub const DEMO_PER_IP_HOUR: usize = 30;
/// Demo requests running at once: internal keys always find room.
pub const DEMO_ACTIVE: u32 = 1;

/// `2026-12-01T18:00:00Z` (or with a `+hh:mm` / `-hh:mm` offset, and
/// optional fractional seconds) as Unix seconds.
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, time) = s.split_once(['T', 't', ' '])?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let (clock, offset) = if let Some(c) = time.strip_suffix(['Z', 'z']) {
        (c, 0i64)
    } else {
        let at = time.rfind(['+', '-'])?;
        let (c, o) = time.split_at(at);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let (oh, om) = o[1..].split_once(':')?;
        (c, sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60))
    };
    let clock = clock.split('.').next()?;
    let mut c = clock.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (h, mi, se) = (c.next()??, c.next()??, c.next()??);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    // Days from civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se - offset).ok()
}

/// Whether the open demo is on at `now`: `HYVERK_DEMO_OPEN_UNTIL` names a
/// time still ahead. Read at each request, so it ends on its own at that
/// time; unset, unparseable or past, it is off.
pub fn demo_open(until: Option<&str>, now: u64) -> bool {
    until.and_then(parse_rfc3339).is_some_and(|t| now < t)
}

static DEMO_RECENT: LazyLock<Mutex<HashMap<std::net::IpAddr, Vec<Instant>>>> = LazyLock::new(Default::default);

/// Admits a demo request from `ip` when it sent fewer than `per_hour` in
/// the last hour. Addresses group by /64 for IPv6, as one host holds a
/// whole /64.
pub fn demo_admit(recent: &Mutex<HashMap<std::net::IpAddr, Vec<Instant>>>, ip: Option<std::net::IpAddr>, per_hour: usize, now: Instant) -> bool {
    let Some(ip) = ip.map(crate::hub::ip_group) else { return false };
    let mut recent = recent.lock().unwrap();
    recent.retain(|_, v| {
        v.retain(|t| now.duration_since(*t) < Duration::from_secs(3600));
        !v.is_empty()
    });
    let v = recent.entry(ip).or_default();
    if v.len() >= per_hour {
        return false;
    }
    v.push(now);
    true
}

/// `POST /v1/chat/completions`. Each answer lands in the dashboard
/// history once: refusals here, failures after the queue in [`answer`],
/// dispatched answers when they end ([`Spend`]).
pub async fn chat(State(s): State<AppState>, ip: crate::api::ClientIp, headers: HeaderMap, body: Body) -> Response {
    let hub = s.hub.clone();
    let (r, plan) = chat_inner(s, ip, headers, body).await;
    finish(&hub, r, plan)
}

/// Record a refused or failed request. A streamed answer was accepted (200
/// plus keepalives): its outcome is recorded when it ends.
pub(crate) fn finish(hub: &PoolHub, mut r: Response, plan: &'static str) -> Response {
    if r.extensions().get::<ErrorKind>().is_some() || r.status() != StatusCode::OK {
        record_outcome(hub, plan, &mut r, None);
    }
    r
}

async fn chat_inner(
    s: AppState,
    crate::api::ClientIp(ip): crate::api::ClientIp,
    headers: HeaderMap,
    body: Body,
) -> (Response, &'static str) {
    let keys = KEYS.current();
    let open = demo_open(std::env::var("HYVERK_DEMO_OPEN_UNTIL").ok().as_deref(), crate::hub::unix_now());
    let holder = match authorise(&keys, &headers) {
        Some(h) => h,
        // The open demo (POOL39): no key at all is the demo key, within its
        // per-address rate. A wrong key is still refused.
        None if open && !headers.contains_key(header::AUTHORIZATION) => {
            if !demo_admit(&DEMO_RECENT, ip, DEMO_PER_IP_HOUR, Instant::now()) {
                return (openai_error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded", "demo limit reached for your address; try again later", Some(600)), "demo");
            }
            DEMO_HOLDER
        }
        None => return (openai_error(StatusCode::UNAUTHORIZED, "invalid_api_key", "missing or unknown API key", None), "none"),
    };
    let plan = KEYS.plan(holder);
    let body = match read_body(body).await {
        Ok(b) => b,
        Err(r) => return (r, plan_name(&plan)),
    };
    serve(s, holder.to_string(), plan, body).await
}

/// An authenticated caller's chat request, from its quota or balance to the
/// answer. `holder` is an issued key's name, or a signed caller's account
/// ([`crate::credits::account_holder`]) with [`KeyPlan::credits`].
pub(crate) async fn serve(s: AppState, holder: String, plan: KeyPlan, body: Bytes) -> (Response, &'static str) {
    let holder = holder.as_str();
    let label = plan_name(&plan);
    // What a signed caller has left, when it pays with credits.
    let mut left = None;
    if let Some(wallet) = s.hub.ledger.key_wallet(holder) {
        // An issued key bound to a wallet (POOL47): no free tier and no
        // daily quota; the wallet's balance is the limit.
        let b = s.hub.ledger.balance(&wallet);
        // Internal consumers never stop: a
        // key marked `overdraft` is served in the red, uncapped, and the
        // wallet carries the debt. Any other bound key stops at zero.
        if !s.hub.ledger.may_overdraw(holder) {
            if b.balance <= 0 {
                return (crate::agent::out_of_credits(&b), label);
            }
            left = Some(b.balance as u64);
        }
    } else if plan.plan == crate::credits::Plan::Credits {
        let b = s.hub.ledger.balance(holder.strip_prefix(crate::credits::ACCOUNT_PREFIX).unwrap_or(holder));
        if b.balance <= 0 {
            return (crate::agent::out_of_credits(&b), label);
        }
        left = Some(b.balance as u64);
    } else if let Err(q) = s.hub.ledger.allow(holder, &plan, crate::hub::unix_now()) {
        return (openai_error(
            StatusCode::TOO_MANY_REQUESTS,
            "insufficient_quota",
            &format!("this key used its {} tokens for today; it resets at 00:00 UTC", q.quota),
            Some(3600),
        ), label);
    }
    let Ok(serde_json::Value::Object(mut parsed)) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return (openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", "body must be a JSON object", None), label);
    };
    let stream = parsed.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    // Only the fields we know go to a head (SEC-2).
    let dropped = hyverk_pool::protocol::allow_chat_fields(&mut parsed);
    // An answer never costs more than the caller has: the head stops at the
    // balance (the prompt is not known yet, so the last answer may still
    // leave it slightly below zero).
    if let Some(left) = left {
        let asked = parsed.get("max_tokens").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
        parsed.insert("max_tokens".into(), asked.min(left).max(16).into());
    }
    if !dropped.is_empty() {
        info!(holder, dropped = ?dropped, "Front door: unknown request fields dropped");
    }
    let body = match serde_json::to_vec(&parsed) {
        Ok(b) => Bytes::from(b),
        Err(_) => return (openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", "body must be a JSON object", None), label),
    };
    drop(parsed);
    // A hub that is stopping takes nothing new; what it holds, it finishes.
    if s.hub.is_draining() || !s.hub.is_serving() {
        return (not_serving(), label);
    }
    let ticket = match QUEUE.join(holder) {
        Ok(t) => t,
        Err(QueueFull::Pool) => {
            return (openai_error(StatusCode::SERVICE_UNAVAILABLE, "pool_busy", "the pool queue is full; try again shortly", Some(10)), label)
        }
        Err(QueueFull::Key) => {
            return (
                openai_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_exceeded",
                    "this key has too many requests waiting; wait for some to finish",
                    Some(10),
                ),
                label,
            )
        }
    };
    let holder = holder.to_string();
    // One id per request, in every log line about it and in the header the
    // head and the client get back (POOL38). Never the prompt or answer.
    let rid = identity::random_nonce()[..16].to_string();
    info!(rid, holder, stream, bytes = body.len(), "Front door request accepted");
    if stream {
        // Accepted: the answer starts now, so the wait in the queue and for
        // the first token is not silence to the proxies on the way.
        let mut r = with_keepalive(answer(s, holder, label, rid.clone(), ticket, body, stream), KEEPALIVE_EVERY);
        r.headers_mut().insert("x-request-id", HeaderValue::from_str(&rid).expect("hex"));
        return (r, label);
    }
    let mut r = answer(s, holder, label, rid.clone(), ticket, body, stream).await;
    r.headers_mut().insert("x-request-id", HeaderValue::from_str(&rid).expect("hex"));
    (r, label)
}

/// Take an accepted request through the queue to a cluster.
async fn answer(s: AppState, holder: String, plan: &'static str, rid: String, ticket: Ticket<'static>, body: Bytes, stream: bool) -> Response {
    let hub = s.hub.clone();
    let mut r = answer_inner(s, holder, plan, rid, ticket, body, stream).await;
    // Failures after the queue; a dispatched answer is recorded by its Spend.
    if r.extensions().get::<ErrorKind>().is_some() {
        record_outcome(&hub, plan, &mut r, None);
    }
    r
}

async fn answer_inner(s: AppState, holder: String, plan: &'static str, rid: String, ticket: Ticket<'static>, body: Bytes, stream: bool) -> Response {
    let holder = holder.as_str();
    let rid = rid.as_str();
    let accepted = Instant::now();
    let deadline = accepted + MAX_WAIT;
    let mut last_error = String::new();
    for attempt in 1..=ATTEMPTS {
        if attempt > 1 {
            let pause = BACKOFF[(attempt - 2).min(BACKOFF.len() - 1)];
            if Instant::now() + pause >= deadline {
                break;
            }
            tokio::time::sleep(pause).await;
        }
        let Some((slot, running)) = wait_turn(&s.hub, &QUEUE, &ticket, deadline).await else {
            warn!(rid, holder, waited_s = accepted.elapsed().as_secs(), "Front door: no slot in time");
            return openai_error(StatusCode::SERVICE_UNAVAILABLE, "pool_timeout", "the pool had no free slot in time", Some(30));
        };
        let generation = slot.generation;
        let Some(budget) = first_byte_budget(stream, accepted.elapsed()) else {
            warn!(rid, holder, waited_s = accepted.elapsed().as_secs(), "Front door: request used up its total time");
            return openai_error(StatusCode::GATEWAY_TIMEOUT, "pool_timeout", "the pool did not answer in time", Some(30));
        };
        match forward(&s, slot, running, holder, plan, rid, body.clone(), budget, accepted).await {
            Ok(mut resp) => {
                resp.extensions_mut().insert(Recorded);
                info!(rid, holder, generation, attempt, queued_ms = accepted.elapsed().as_millis() as u64, "Front door request dispatched");
                return resp;
            }
            Err(e) => {
                warn!(rid, holder, generation, attempt, error = %e, "Front door: cluster failed before answering; retrying");
                last_error = e;
                QUEUE.rejoin_first(&ticket);
            }
        }
    }
    // The cause the client can act on, not a generic line.
    let msg = format!("the pool failed to answer after several attempts: {last_error}");
    openai_error(StatusCode::BAD_GATEWAY, "pool_error", msg.trim_end_matches(": "), Some(30))
}

#[allow(clippy::too_many_arguments)]
/// Send the request to the slot's cluster. `Err` means nothing reached the
/// client yet, so the caller may try another cluster.
async fn forward(
    s: &AppState,
    slot: FrontSlot,
    running: Running<'static>,
    holder: &str,
    plan: &'static str,
    rid: &str,
    body: Bytes,
    first_byte: Duration,
    queued_at: Instant,
) -> Result<Response, String> {
    let (stream, _head, mut guard) = s.hub.open_front_link(slot.generation).map_err(|e: LinkError| e.as_str().to_string())?;
    let accepted = guard.take_accepted();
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
        .header("x-request-id", rid)
        .body(Full::new(body))
        .map_err(|e| e.to_string())?;
    let resp = tokio::time::timeout(first_byte, sender.send_request(req))
        .await
        .map_err(|_| "the head took too long to answer".to_string())?
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if retry_elsewhere(status, resp.headers()) {
        // The head's own words, short: what the client sees if every
        // attempt fails this way.
        let detail = http_body_util::Limited::new(resp.into_body(), 2048)
            .collect()
            .await
            .map(|b| String::from_utf8_lossy(&b.to_bytes()).replace(['\n', '\r'], " "))
            .unwrap_or_default();
        return Err(format!("the head answered {status} ({})", detail.trim()));
    }
    let content_type = resp.headers().get(header::CONTENT_TYPE).cloned();
    let sse = content_type.as_ref().and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("text/event-stream"));
    // Everything that keeps the request alive travels with the body: when
    // the client hangs up, axum drops it, the link closes and the head
    // cancels the generation.
    let meter = Arc::new(Mutex::new(UsageMeter::default()));
    let spend = Spend {
        hub: s.hub.clone(),
        holder: holder.to_string(),
        rid: rid.to_string(),
        generation: slot.generation,
        status: status.as_u16(),
        started: Instant::now(),
        meter: meter.clone(),
        plan,
        ttfb_ms: queued_at.elapsed().as_millis() as u64,
    };
    let keep = (slot, running, guard, conn, sender, spend);
    let upstream = resp.into_body().into_data_stream().inspect(move |c| {
        if let Ok(c) = c {
            meter.lock().unwrap().feed(c);
        }
    });
    let body = relay_body(upstream, keep, sse);
    let mut out = Response::builder().status(status);
    if let Some(ct) = content_type {
        out = out.header(header::CONTENT_TYPE, ct);
    }
    out.body(Body::from_stream(body)).map_err(|e| e.to_string())
}

/// The head's answer, passed on. When it breaks in the middle, a stream
/// ends with an error event; a whole JSON answer ends with an error on the
/// body, so the connection aborts and the client sees a failure instead of
/// a clean 200 with truncated JSON (INT-5). `keep` (slot, link, ...) goes
/// with the first failure or the end.
pub fn relay_body<S, E, K>(upstream: S, keep: K, sse: bool) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>>
where
    S: futures_util::Stream<Item = Result<Bytes, E>> + Unpin + Send + 'static,
    E: std::fmt::Display,
    K: Send + 'static,
{
    futures_util::stream::unfold((upstream, Some(keep), false), move |(mut up, keep, done)| async move {
        if done {
            return None;
        }
        match up.next().await {
            Some(Ok(chunk)) => Some((Ok(chunk), (up, keep, false))),
            Some(Err(e)) => {
                warn!(error = %e, "Front door: stream broke mid-answer");
                drop(keep);
                let item = if sse {
                    Ok(Bytes::from_static(
                        b"data: {\"error\":{\"message\":\"the pool lost the cluster in the middle of the answer\",\"type\":\"pool_error\"}}\n\n",
                    ))
                } else {
                    Err(std::io::Error::other("the pool lost the cluster in the middle of the answer"))
                };
                Some((item, (up, None, true)))
            }
            None => None,
        }
    })
}

/// Books an answer's tokens to its key when the answer ends, completed,
/// broken or abandoned by the client (POOL37).
struct Spend {
    hub: Arc<PoolHub>,
    holder: String,
    rid: String,
    generation: u64,
    status: u16,
    started: Instant,
    meter: Arc<Mutex<UsageMeter>>,
    plan: &'static str,
    /// From acceptance to the head's response headers.
    ttfb_ms: u64,
}

impl Drop for Spend {
    fn drop(&mut self) {
        let (prompt, completion) = self.meter.lock().unwrap().tokens();
        self.hub.ledger.spend(&self.holder, prompt, completion, crate::hub::unix_now());
        // A 5xx with nothing generated is the head's engine failing the
        // request; anything else is an answer (a client error is the
        // client's).
        let failed = self.status >= 500 && completion == 0;
        self.hub.record_answer(self.generation, !failed);
        let outcome = crate::history::outcome(self.status, "");
        self.hub.history.record_request(crate::hub::unix_now(), self.plan, outcome, Some(self.ttfb_ms));
        // One line per request with everything an operator needs (POOL38).
        info!(
            rid = %self.rid,
            holder = %self.holder,
            generation = self.generation,
            status = self.status,
            prompt_tokens = prompt,
            completion_tokens = completion,
            answer_ms = self.started.elapsed().as_millis() as u64,
            "Front door request done"
        );
    }
}

/// `GET /pool/v1/credits` (POOL37). With a front-door key: what that key
/// spent, its plan and today's quota; an internal key sees the whole
/// ledger. Signed by a node (the pool's request signature): what that node
/// earned. Signed with `MeshKore-Sig` (POOL46): that caller's balance.
pub async fn credits(State(s): State<AppState>, headers: HeaderMap) -> Response {
    // A signed caller (POOL46): its credit balance.
    if let Some(view) = crate::agent::credits_view(&s, &headers) {
        return match view {
            Ok(body) => Json(body).into_response(),
            Err(r) => r,
        };
    }
    if let Some(holder) = authorise(&KEYS.current(), &headers) {
        let plan = KEYS.plan(holder);
        let usage = s.hub.ledger.key(holder);
        let today = crate::credits::utc_day(crate::hub::unix_now());
        let used_today = if usage.day == today { usage.day_tokens } else { 0 };
        let mut body = serde_json::json!({
            "holder": holder,
            "plan": plan,
            "usage": usage,
            "today": { "used_tokens": used_today, "quota_tokens": plan.daily_tokens },
        });
        // Bound to a wallet (POOL47): what the wallet holds, and what each
        // machine that earns into it has earned.
        if let Some(wallet) = s.hub.ledger.key_wallet(holder) {
            let nodes: Vec<serde_json::Value> = s
                .hub
                .ledger
                .wallet_nodes(&wallet)
                .into_iter()
                .map(|(n, c)| serde_json::json!({ "node": &n[..n.len().min(12)], "earned": c.credits.floor() as u64, "tokens_served": c.tokens_served }))
                .collect();
            body["wallet"] = serde_json::json!({
                "id": format!("{}{wallet}", crate::credits::WALLET_PREFIX),
                "credits": s.hub.ledger.balance(&wallet),
                "nodes": nodes,
                "unit": "1 credit = 1 token (prompt tokens plus answer tokens)",
            });
        }
        if plan.is_internal() {
            body["ledger"] = serde_json::to_value(s.hub.ledger.snapshot()).unwrap_or_default();
        }
        return Json(body).into_response();
    }
    match crate::api::authenticate_node(&s, &headers, "GET", "/pool/v1/credits") {
        Ok(node) => Json(serde_json::json!({
            "node": node,
            "earned": s.hub.ledger.node(&node),
            // What this node's key can spend asking the network (POOL46).
            "credits": s.hub.ledger.balance(&node),
            "unit": "1 credit = 1 token (prompt tokens plus answer tokens)",
        }))
        .into_response(),
        Err(_) => openai_error(StatusCode::UNAUTHORIZED, "invalid_api_key", "a front-door key or a node signature is required", None),
    }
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

    /// POOL47: `wallet=mkw_<hex>` on a key's line binds it. Negative
    /// controls: a line without it, one with a secret in its place and one
    /// with a broken id bind nothing.
    #[test]
    fn key_file_binds_a_key_to_a_wallet_by_public_id_only() {
        let hash = hex::encode(Sha256::digest(b"k"));
        let w = "cd".repeat(32);
        let text = format!(
            "ours {hash} internal wallet=mkw_{w}\nfree {hash} internal\nleak {hash} wallet=mkwsec_{w}\nbroken {hash} wallet=mkw_12\n"
        );
        let wallets = parse_wallets(&text);
        assert_eq!(wallets.get("ours"), Some(&w));
        assert_eq!(wallets.len(), 1, "{wallets:?}");
        // `overdraft` counts only beside a wallet that parsed.
        let od = parse_overdraft(&format!("ours {hash} internal wallet=mkw_{w} overdraft\nplain {hash} wallet=mkw_{w}\nnone {hash} overdraft\nleak {hash} wallet=mkwsec_{w} overdraft\n"));
        assert_eq!(od, ["ours".to_string()].into_iter().collect());
        // The plan on the line still parses beside the wallet.
        assert!(parse_plans(&text)["ours"].is_internal());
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

    /// POOL37: a plan column does not break the key, our holders are
    /// internal, the rest metered. Negative control: a bad hash has no plan.
    #[test]
    fn key_lines_carry_plans() {
        let h = hex::encode(Sha256::digest(b"k"));
        let text = format!("reddit-classifier {h}\nlab {h} internal\nalice {h} metered daily=9\nbob {h}\nbad zz internal\n");
        assert_eq!(parse_keys(&text).len(), 4);
        let plans = parse_plans(&text);
        assert!(plans["reddit-classifier"].is_internal() && plans["lab"].is_internal());
        assert_eq!(plans["alice"].daily_tokens, Some(9));
        assert_eq!(plans["bob"].plan, crate::credits::Plan::Metered);
        assert!(!plans.contains_key("bad"));
    }

    /// POOL39: the demo is open only before its end time. Negative
    /// controls: unset, garbage or past is closed.
    #[test]
    fn the_demo_opens_until_its_time() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-01T18:00:00Z"), Some(1_796_148_000));
        assert_eq!(parse_rfc3339("2026-12-01T19:00:00+01:00"), Some(1_796_148_000));
        assert_eq!(parse_rfc3339("2026-12-01T18:00:00.250Z"), Some(1_796_148_000));
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        let at = 1_796_148_000;
        assert!(demo_open(Some("2026-12-01T18:00:00Z"), at - 1));
        assert!(!demo_open(Some("2026-12-01T18:00:00Z"), at), "ends on its own");
        assert!(!demo_open(None, at));
        assert!(!demo_open(Some("tomorrow"), at));
    }

    /// POOL39: a demo address is rate limited per hour, IPv6 by /64.
    /// Negative control: another address is not held by the first.
    #[test]
    fn demo_requests_are_limited_per_address() {
        let recent = Mutex::new(HashMap::new());
        let now = Instant::now();
        let a: std::net::IpAddr = "2001:db8:1:2::10".parse().unwrap();
        let same64: std::net::IpAddr = "2001:db8:1:2::99".parse().unwrap();
        let other: std::net::IpAddr = "203.0.113.5".parse().unwrap();
        assert!(demo_admit(&recent, Some(a), 2, now));
        assert!(demo_admit(&recent, Some(same64), 2, now));
        assert!(!demo_admit(&recent, Some(a), 2, now), "the /64 used its two");
        assert!(demo_admit(&recent, Some(other), 2, now));
        assert!(!demo_admit(&recent, None, 2, now), "no address, no demo");
        assert!(demo_admit(&recent, Some(a), 2, now + Duration::from_secs(3601)), "an hour later");
    }

    /// POOL39: the demo key runs one request at a time while others pass.
    /// The try-it page shows this place while every slot is busy
    /// (queue, never refuse for being busy).
    #[test]
    fn a_waiting_request_knows_its_place() {
        let q = Queue::default();
        let a = q.join("bulk").unwrap();
        let b = q.join("bulk").unwrap();
        let d = q.join(DEMO_HOLDER).unwrap();
        assert_eq!((q.position("bulk", a.id), q.position("bulk", b.id), q.position(DEMO_HOLDER, d.id)), (1, 2, 3));
        drop(a);
        assert_eq!(q.position(DEMO_HOLDER, d.id), 2);
        drop(b);
        assert_eq!(q.position(DEMO_HOLDER, d.id), 1);
    }

    /// 30 batch requests wait, a person tries the
    /// page: the try goes first when a slot frees. Without priority
    /// (negative control) it waits its round-robin turn behind the batch key.
    #[test]
    fn a_try_goes_ahead_of_batch_work() {
        let q = Queue::default();
        q.set_uncapped(["batch".to_string()]);
        let batch: Vec<_> = (0..30).map(|_| q.join("batch").unwrap()).collect();
        let other = q.join("other").unwrap();
        let demo = q.join(DEMO_HOLDER).unwrap();
        assert_ne!(q.state.lock().unwrap().next(MAX_ACTIVE_PER_KEY), Some(demo.id), "control: no priority yet");
        q.set_priority(DEMO_HOLDER);
        assert_eq!(q.state.lock().unwrap().next(MAX_ACTIVE_PER_KEY), Some(demo.id));
        assert_eq!(q.position(DEMO_HOLDER, demo.id), 1);
        assert_eq!(q.position("batch", batch[0].id), 2, "the try goes before the oldest batch request");
        drop((batch, other));
    }

    #[test]
    fn the_demo_runs_one_at_a_time() {
        let q = Queue::with_caps(8, 4);
        q.set_active_cap(DEMO_HOLDER, 1);
        let d1 = q.join(DEMO_HOLDER).unwrap();
        let d2 = q.join(DEMO_HOLDER).unwrap();
        let _r = q.take(&d1);
        let k = q.join("reddit-classifier").unwrap();
        assert!(q.is_first(k.id), "the demo's second waits; the key goes first");
        assert!(!q.is_first(d2.id));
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

    /// No time limit on a request: a request an hour
    /// or a day into its wait still has the whole allowance. Negative
    /// control: the budget is still one total, not per attempt, so it
    /// shrinks by what the request has already used.
    #[test]
    fn a_request_is_never_cut_for_time() {
        let h = |n: u64| Duration::from_secs(n * 3600);
        assert!(first_byte_budget(true, Duration::ZERO).is_some_and(|b| b > h(24 * 365)));
        assert!(first_byte_budget(false, h(24)).is_some_and(|b| b > h(24 * 365)));
        let fresh = first_byte_budget(true, Duration::ZERO).unwrap();
        assert_eq!(first_byte_budget(true, h(1)), Some(fresh), "within one allowance it is not shorter");
        let late = MAX_WAIT + FIRST_BYTE_STREAM - h(1);
        assert_eq!(first_byte_budget(true, late), Some(h(1)), "one total");
    }

    #[test]
    fn the_shipped_key_file_parses() {
        // Every non-comment line of the real file must be a valid entry.
        let text = include_str!(env!("HYVERK_API_KEYS_SRC"));
        let lines = text.lines().filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#')).count();
        assert_eq!(parse_keys(text).len(), lines);
    }

    #[test]
    fn queue_is_fifo_bounded_and_forgets_dropped_tickets() {
        let q = Queue::with_caps(MAX_QUEUE, u32::MAX);
        let a = q.join("k").unwrap();
        let b = q.join("k").unwrap();
        assert!(q.is_first(a.id) && !q.is_first(b.id));
        drop(a); // the client hung up while waiting
        assert!(q.is_first(b.id));
        let run = q.take(&b); // b took a slot
        q.rejoin_first(&b); // its cluster failed: b goes back to the front
        drop(run);
        let c = q.join("k").unwrap();
        assert!(q.is_first(b.id) && !q.is_first(c.id));
        drop(b);
        drop(c);
        let held: Vec<_> = (0..MAX_QUEUE).map(|i| q.join(&format!("k{}", i % 3)).unwrap()).collect();
        assert_eq!(q.join("k").err(), Some(QueueFull::Pool), "full queue refuses");
        drop(held);
        assert_eq!(q.len(), 0);
    }

    /// ESC-6: keys take turns, a key at its concurrency cap is passed over,
    /// and a key cannot fill the queue alone. Negative controls: within a
    /// key the order stays FIFO, and an uncapped (internal) key is never
    /// held at the cap.
    #[test]
    fn keys_take_turns_within_their_caps() {
        let q = Queue::with_caps(3, 2);
        let a1 = q.join("a").unwrap();
        let a2 = q.join("a").unwrap();
        let a3 = q.join("a").unwrap();
        assert_eq!(q.join("a").err(), Some(QueueFull::Key), "a has three waiting");
        let b1 = q.join("b").unwrap();
        assert!(q.is_first(a1.id), "a came first");
        let ra1 = q.take(&a1);
        assert!(q.is_first(b1.id), "then b, before a's second");
        let rb1 = q.take(&b1);
        assert!(q.is_first(a2.id), "b has nothing left: a again, in order");
        let ra2 = q.take(&a2);
        assert!(!q.is_first(a3.id), "a runs two: its cap holds the third back");
        drop(ra1);
        assert!(q.is_first(a3.id), "one of a's ended: its next goes");
        drop((ra2, rb1, a3));

        let q = Queue::with_caps(3, 1);
        q.set_uncapped(["internal".to_string()]);
        let i1 = q.join("internal").unwrap();
        let i2 = q.join("internal").unwrap();
        let _r = q.take(&i1);
        assert!(q.is_first(i2.id), "internal keys are not held at the cap");
        let more: Vec<_> = (0..5).map(|_| q.join("internal").unwrap()).collect();
        assert_eq!(more.len(), 5, "nor at the per-key queue cap");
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

    /// INT-5: a whole answer cut in the middle fails the body instead of
    /// ending it cleanly. Negative controls: a whole answer that completes
    /// passes untouched, and a stream that breaks ends with an error event.
    #[tokio::test]
    async fn a_cut_answer_fails_instead_of_ending_clean() {
        let cut = || {
            futures_util::stream::iter(vec![Ok::<Bytes, String>(Bytes::from_static(b"{\"cho")), Err("reset".to_string())])
        };
        let whole: Vec<_> = relay_body(cut(), (), false).collect().await;
        assert_eq!(whole.len(), 2);
        assert!(whole[1].is_err(), "the client sees the failure");
        let body = Body::from_stream(relay_body(cut(), (), false));
        assert!(body.collect().await.is_err(), "and the response body errors");

        let ok = futures_util::stream::iter(vec![Ok::<Bytes, String>(Bytes::from_static(b"{}"))]);
        let got: Vec<_> = relay_body(ok, (), false).collect().await;
        assert!(got.len() == 1 && got[0].is_ok());

        let sse: Vec<_> = relay_body(cut(), (), true).collect().await;
        assert!(sse.iter().all(|c| c.is_ok()));
        assert!(String::from_utf8_lossy(sse[1].as_ref().unwrap()).contains("pool_error"));
    }

    /// INT-5: bodies over the limit get the OpenAI error format; smaller
    /// ones are read whole. Negative control: 1 byte under passes.
    #[tokio::test]
    async fn bodies_are_capped_in_the_openai_format() {
        let big = Body::from(vec![b' '; MAX_BODY + 1]);
        let r = read_body(big).await.unwrap_err();
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let v: serde_json::Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(v["error"]["type"], "invalid_request_error");
        assert_eq!(read_body(Body::from(vec![b' '; MAX_BODY])).await.unwrap().len(), MAX_BODY);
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

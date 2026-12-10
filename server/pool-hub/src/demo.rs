//! `POST /pool/v1/try`: the public try-it page.
//!
//! This is a demonstration, not an API. The pool has no public endpoint;
//! people use it through their own node. Here the hub opens an API link to
//! the current head itself, the same kind of link a member opens, and sends
//! one short chat request through it. The answer comes back with a summary
//! of what served it: tokens, time, cluster, model, machines and their
//! memory, summed and never per machine.
//!
//! The answer streams to the page as the model writes it (server-sent
//! events: `delta` with text, then `done` with the summary, or `error`),
//! with the model's reasoning switched off so the first words show in
//! seconds. There is no time limit: a slow copy answers slowly, it is not
//! cut. It is never refused for being busy
//!: it waits in the front door's queue as the
//! `demo` holder, one running at a time, and the page shows its place in
//! line (`queued` events) until a slot frees. Only a full queue or a wait
//! past [`MAX_QUEUE_WAIT`] ends it, with a time to retry. Limits that
//! protect the pool stay: a few per address per hour, short prompts and
//! answers. Nothing is stored or logged: not the prompt, not
//! the answer.

use crate::api::ClientIp;
use crate::hub::DemoCluster;
use crate::relay::ACCEPT_TIMEOUT;
use crate::AppState;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{ready, Sink, Stream, StreamExt};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub const MAX_PROMPT_CHARS: usize = 2000;
pub const MAX_ANSWER_TOKENS: u32 = 400;
const PER_IP_PER_HOUR: usize = 10;
/// Tries the whole page may take in an hour, all addresses together.
const GLOBAL_PER_HOUR: usize = 300;
const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// Longest a demo request waits for a slot before it is told to retry.
pub const MAX_QUEUE_WAIT: Duration = Duration::from_secs(120);
/// Seconds a refused demo request is told to wait.
const RETRY_AFTER_SECS: u64 = 30;
static RECENT: LazyLock<Mutex<HashMap<IpAddr, Vec<Instant>>>> = LazyLock::new(Default::default);
static GLOBAL: LazyLock<Mutex<Vec<Instant>>> = LazyLock::new(Default::default);
/// Addresses with a try waiting or running: one at a time each.
static IN_FLIGHT: LazyLock<Mutex<std::collections::HashSet<IpAddr>>> = LazyLock::new(Default::default);

/// Holds an address's one try; dropping it lets the next one in.
struct InFlight(IpAddr);

impl InFlight {
    fn take(ip: IpAddr) -> Option<Self> {
        // Not `then_some(Self(ip))`: that builds the guard even when the
        // address is taken, and its drop would lock the set held here.
        let fresh = IN_FLIGHT.lock().unwrap().insert(ip);
        if fresh { Some(Self(ip)) } else { None }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.lock().unwrap().remove(&self.0);
    }
}

#[derive(Deserialize)]
pub struct TryRequest {
    prompt: String,
}

#[derive(Serialize)]
struct Summary {
    prompt_tokens: u64,
    completion_tokens: u64,
    elapsed_ms: u64,
    tokens_per_sec: Option<f64>,
    finish_reason: Option<String>,
    cluster: DemoCluster,
}

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(serde_json::json!({ "error": msg }))).into_response()
}

const HOUR: Duration = Duration::from_secs(3600);

/// Seconds until the oldest of a full window leaves it.
fn wait_for(window: &[Instant], now: Instant) -> u64 {
    window.iter().min().map_or(60, |t| HOUR.saturating_sub(now.duration_since(*t)).as_secs().max(1))
}

/// Admits `ip` when it sent fewer than [`PER_IP_PER_HOUR`] tries in the
/// last hour and the page as a whole fewer than `global_cap`, and records
/// this one. `Err` carries the seconds to wait.
fn admit_with(ip: Option<IpAddr>, now: Instant, global_cap: usize) -> Result<(), Option<u64>> {
    let Some(ip) = ip else { return Err(None) };
    let mut recent = RECENT.lock().unwrap();
    recent.retain(|_, v| {
        v.retain(|t| now.duration_since(*t) < HOUR);
        !v.is_empty()
    });
    let v = recent.entry(ip).or_default();
    if v.len() >= PER_IP_PER_HOUR {
        return Err(Some(wait_for(v, now)));
    }
    let mut all = GLOBAL.lock().unwrap();
    all.retain(|t| now.duration_since(*t) < HOUR);
    if all.len() >= global_cap {
        return Err(Some(wait_for(&all, now)));
    }
    all.push(now);
    v.push(now);
    Ok(())
}

fn admit(ip: Option<IpAddr>, now: Instant) -> bool {
    admit_with(ip, now, usize::MAX).is_ok()
}

fn too_many(msg: &str, retry_after: u64) -> Response {
    let mut r = (StatusCode::TOO_MANY_REQUESTS, Json(serde_json::json!({ "error": msg, "retry_after": retry_after })))
        .into_response();
    r.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from(retry_after));
    r
}

pub async fn try_it(State(s): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<TryRequest>) -> Response {
    let prompt = req.prompt.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return error(StatusCode::BAD_REQUEST, "prompt must be 1 to 2000 characters");
    }
    let Some(addr) = ip else {
        return error(StatusCode::FORBIDDEN, "no client address");
    };
    // One try at a time per address, before it counts against the hour.
    let Some(in_flight) = InFlight::take(addr) else {
        return too_many("you already have a question waiting or running", 15);
    };
    match admit_with(ip, Instant::now(), GLOBAL_PER_HOUR) {
        Ok(()) => {}
        Err(wait) => {
            let wait = wait.unwrap_or(60);
            let mins = wait.div_ceil(60);
            return too_many(&format!("limit of {PER_IP_PER_HOUR} questions an hour reached; try again in {mins} min"), wait);
        }
    }
    if !s.hub.demo_serving() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "the pool is not serving a model right now");
    }
    let queue: &'static crate::front::Queue = &crate::front::QUEUE;
    let Ok(ticket) = queue.join(crate::front::DEMO_HOLDER) else {
        let mut r = error(StatusCode::TOO_MANY_REQUESTS, "the pool is very busy; try again in a minute");
        r.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from(RETRY_AFTER_SECS));
        return r;
    };
    let prompt = prompt.to_string();
    let body = serde_json::json!({
        "messages": [{ "role": "user", "content": prompt }],
        "max_tokens": MAX_ANSWER_TOKENS,
        "stream": true,
        "stream_options": { "include_usage": true },
        // A reasoning model thinks for minutes before its first word on a
        // slow copy; the demo answers directly.
        "chat_template_kwargs": { "enable_thinking": false },
    });
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(64);
    let hub = s.hub.clone();
    let relay = s.relay.clone();
    tokio::spawn(async move {
        let _in_flight = in_flight;
        let deadline = Instant::now() + MAX_QUEUE_WAIT;
        // Wait for a slot, telling the page its place whenever it moves.
        let mut told = 0;
        let turn = loop {
            let place = queue.position(crate::front::DEMO_HOLDER, ticket.id);
            if place != told {
                told = place;
                if tx.send(event("queued", serde_json::json!({ "position": place, "max_wait_secs": MAX_QUEUE_WAIT.as_secs() }))).await.is_err() {
                    return;
                }
            }
            let step = (Instant::now() + Duration::from_secs(2)).min(deadline);
            if let Some(t) = crate::front::wait_turn(&hub, queue, &ticket, step).await {
                break Some(t);
            }
            if Instant::now() >= deadline || tx.is_closed() {
                break None;
            }
        };
        drop(ticket);
        let Some((slot, _running)) = turn else {
            let _ = tx
                .send(event(
                    "error",
                    serde_json::json!({ "error": "the pool is busy; try again in a minute", "retry_after": RETRY_AFTER_SECS }),
                ))
                .await;
            return;
        };
        let fail = |msg: &str| event("error", serde_json::json!({ "error": msg, "retry_after": RETRY_AFTER_SECS }));
        let Some(cluster) = hub.demo_cluster(slot.generation) else {
            let _ = tx.send(fail("the pool is not serving a model right now")).await;
            return;
        };
        let (stream, _head, mut guard) = match hub.open_front_link(slot.generation) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(fail(e.as_str())).await;
                return;
            }
        };
        let accepted = guard.take_accepted();
        let socket = match tokio::time::timeout(ACCEPT_TIMEOUT, accepted).await {
            Ok(Ok(ws)) => ws,
            _ => {
                relay.forget(&stream);
                let _ = tx.send(fail("the head did not accept the link")).await;
                return;
            }
        };
        // The cluster goes out as soon as the turn starts, so the page shows
        // the model and its machines while the answer is still being read.
        let _ = tx.send(event("started", serde_json::json!({ "cluster": cluster }))).await;
        // The slot and the link stay held until the answer is done.
        let generation = slot.generation;
        let _slot = slot;
        let _guard = guard;
        let started = Instant::now();
        let mut fold = Fold::default();
        let r = stream_answer(socket, body.to_string(), |text| {
            let tx = tx.clone();
            async move { tx.send(event("delta", serde_json::json!({ "text": text }))).await.is_ok() }
        }, &mut fold)
        .await;
        // A head that ends the stream with no text and no finish reason
        // failed the request (its engine errors at once, e.g. "Compute
        // error"): say so instead of an empty answer, and count it so a
        // copy failing every request gets reformed. A page that left is
        // not counted either way.
        let empty = fold.completion_tokens == 0 && fold.finish_reason.is_none() && !fold.any_text;
        if !tx.is_closed() {
            hub.record_answer(generation, r.is_ok() && !empty);
        }
        let r = match r {
            Ok(()) if empty => Err("the pool's engine failed this request; the copy restarts after repeated failures, try again in a minute".to_string()),
            r => r,
        };
        let last = match r {
            Ok(()) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let tokens_per_sec = fold
                    .tokens_per_sec
                    .or_else(|| (elapsed_ms > 0).then(|| fold.completion_tokens as f64 * 1000.0 / elapsed_ms as f64));
                let summary = Summary {
                    prompt_tokens: fold.prompt_tokens,
                    completion_tokens: fold.completion_tokens,
                    elapsed_ms,
                    tokens_per_sec,
                    finish_reason: fold.finish_reason,
                    cluster,
                };
                event("done", serde_json::json!({ "summary": summary }))
            }
            Err(e) => event("error", serde_json::json!({ "error": e })),
        };
        let _ = tx.send(last).await;
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx).map(Ok::<_, std::convert::Infallible>);
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))).into_response();
    resp.headers_mut().insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
    resp
}

fn event(name: &str, data: serde_json::Value) -> Event {
    Event::default().event(name).data(data.to_string())
}

/// What the streamed chunks say about the answer as a whole.
#[derive(Debug, Default, PartialEq)]
struct Fold {
    prompt_tokens: u64,
    completion_tokens: u64,
    tokens_per_sec: Option<f64>,
    finish_reason: Option<String>,
    /// Whether any piece of text came (a head may send no usage).
    any_text: bool,
}

impl Fold {
    /// One `data:` payload of the head's stream; returns its text, if any.
    fn chunk(&mut self, data: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(data).ok()?;
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.prompt_tokens = u["prompt_tokens"].as_u64().unwrap_or(self.prompt_tokens);
            self.completion_tokens = u["completion_tokens"].as_u64().unwrap_or(self.completion_tokens);
        }
        if let Some(t) = v["timings"]["predicted_per_second"].as_f64() {
            self.tokens_per_sec = Some(t);
        }
        let choice = &v["choices"][0];
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(f.to_string());
        }
        let text = choice["delta"]["content"].as_str().filter(|t| !t.is_empty()).map(str::to_string);
        self.any_text |= text.is_some();
        text
    }
}

/// One streamed HTTP/1.1 request over the link to the head's gate; `emit`
/// gets each piece of text as it arrives and returns false once the page
/// has gone. No time limit: only a dead link or a closed page ends it.
async fn stream_answer<F, Fut>(socket: WebSocket, body: String, mut emit: F, fold: &mut Fold) -> Result<(), String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let io = hyper_util::rt::TokioIo::new(AxumWsIo::new(socket));
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.map_err(|e| e.to_string())?;
    let conn = tokio::spawn(conn);
    let req = hyper::Request::post("/v1/chat/completions")
        .header("host", "head")
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if !status.is_success() {
        conn.abort();
        return Err(format!("the head answered {status}"));
    }
    let mut body = Limited::new(resp.into_body(), MAX_RESPONSE_BYTES);
    let mut buf = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| e.to_string())?;
        let Ok(data) = frame.into_data() else { continue };
        buf.extend_from_slice(&data);
        while let Some(at) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=at).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(payload) = line.trim().strip_prefix("data:").map(str::trim) else { continue };
            if payload == "[DONE]" {
                continue;
            }
            if let Some(text) = fold.chunk(payload) {
                if !emit(text).await {
                    conn.abort();
                    return Ok(());
                }
            }
        }
    }
    conn.abort();
    Ok(())
}

/// An axum WebSocket as a byte stream: each binary frame is a chunk.
pub struct AxumWsIo {
    ws: WebSocket,
    rd: Bytes,
}

impl AxumWsIo {
    pub fn new(ws: WebSocket) -> Self {
        Self { ws, rd: Bytes::new() }
    }
}

fn io_err(e: axum::Error) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, e)
}

/// Same bound as the node's link frames.
const MAX_FRAME: usize = 256 * 1024;

impl AsyncRead for AxumWsIo {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        loop {
            if !self.rd.is_empty() {
                let n = self.rd.len().min(buf.remaining());
                let chunk = self.rd.split_to(n);
                buf.put_slice(&chunk);
                return Poll::Ready(Ok(()));
            }
            match ready!(Pin::new(&mut self.ws).poll_next(cx)) {
                Some(Ok(Message::Binary(b))) => self.rd = b,
                Some(Ok(Message::Close(_))) | None => return Poll::Ready(Ok(())),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Poll::Ready(Err(io_err(e))),
            }
        }
    }
}

impl AsyncWrite for AxumWsIo {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(Pin::new(&mut self.ws).poll_ready(cx)).map_err(io_err)?;
        let n = buf.len().min(MAX_FRAME);
        Pin::new(&mut self.ws).start_send(Message::Binary(Bytes::copy_from_slice(&buf[..n]))).map_err(io_err)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_flush(cx).map_err(io_err)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_close(cx).map_err(io_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_address_limit_resets_after_an_hour() {
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..PER_IP_PER_HOUR {
            assert!(admit(Some(ip), t0));
        }
        assert!(!admit(Some(ip), t0));
        assert!(admit(Some(ip), t0 + Duration::from_secs(3601)));
        assert!(!admit(None, t0), "no address, no demo");
    }

    /// The 11th try in an hour from one address is
    /// refused with the time to wait; one address holds one try at a time;
    /// the page as a whole has an hourly cap.
    #[test]
    fn eleventh_try_waits_and_one_at_a_time() {
        let ip: IpAddr = "198.51.100.9".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..10 {
            assert_eq!(admit_with(Some(ip), t0, usize::MAX), Ok(()));
        }
        let Err(Some(wait)) = admit_with(Some(ip), t0 + Duration::from_secs(600), usize::MAX) else { panic!("11th admitted") };
        assert_eq!(wait, 3000);
        let other: IpAddr = "198.51.100.10".parse().unwrap();
        let g = GLOBAL.lock().unwrap().len();
        assert!(admit_with(Some(other), t0, g).is_err(), "global cap");
        let held = InFlight::take(other).unwrap();
        assert!(InFlight::take(other).is_none());
        drop(held);
        assert!(InFlight::take(other).is_some());
    }

    /// The head's streamed chunks fold into the answer's text and summary;
    /// chunks without text (role, usage, finish) give none.
    #[test]
    fn streamed_chunks_fold_into_text_and_summary() {
        let mut f = Fold::default();
        assert_eq!(f.chunk(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#), None);
        assert_eq!(f.chunk(r#"{"choices":[{"delta":{"content":"Hola"}}]}"#).as_deref(), Some("Hola"));
        assert_eq!(f.chunk(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#), None);
        assert_eq!(
            f.chunk(r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":34},"timings":{"predicted_per_second":1.25}}"#),
            None
        );
        assert_eq!(
            f,
            Fold { prompt_tokens: 12, completion_tokens: 34, tokens_per_sec: Some(1.25), finish_reason: Some("stop".into()), any_text: true }
        );
        assert_eq!(f.chunk("not json"), None, "garbage is skipped, not fatal");
    }
}

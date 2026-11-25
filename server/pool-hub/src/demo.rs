//! `POST /pool/v1/try`: the public try-it page.
//!
//! This is a demonstration, not an API. The pool has no public endpoint;
//! people use it through their own node. Here the hub opens an API link to
//! the current head itself, the same kind of link a member opens, and sends
//! one short chat request through it. The answer comes back with a summary
//! of what served it: tokens, time, cluster, model, machines and their
//! memory, summed and never per machine.
//!
//! Limits: one request at a time across the hub, a few per address per
//! hour, short prompts and answers. Nothing is stored or logged: not the
//! prompt, not the answer.

use crate::api::ClientIp;
use crate::hub::{DemoCluster, LinkError};
use crate::relay::ACCEPT_TIMEOUT;
use crate::AppState;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{ready, Sink, Stream};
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
use tokio::sync::Semaphore;

pub const MAX_PROMPT_CHARS: usize = 2000;
pub const MAX_ANSWER_TOKENS: u32 = 400;
const PER_IP_PER_HOUR: usize = 6;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_RESPONSE_BYTES: usize = 1 << 20;

static ONE_AT_A_TIME: Semaphore = Semaphore::const_new(1);
static RECENT: LazyLock<Mutex<HashMap<IpAddr, Vec<Instant>>>> = LazyLock::new(Default::default);

#[derive(Deserialize)]
pub struct TryRequest {
    prompt: String,
}

#[derive(Serialize)]
struct TryResponse {
    answer: String,
    summary: Summary,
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

/// Admits `ip` when it sent fewer than [`PER_IP_PER_HOUR`] requests in the
/// last hour, and records this one.
fn admit(ip: Option<IpAddr>, now: Instant) -> bool {
    let Some(ip) = ip else { return false };
    let mut recent = RECENT.lock().unwrap();
    recent.retain(|_, v| {
        v.retain(|t| now.duration_since(*t) < Duration::from_secs(3600));
        !v.is_empty()
    });
    let v = recent.entry(ip).or_default();
    if v.len() >= PER_IP_PER_HOUR {
        return false;
    }
    v.push(now);
    true
}

pub async fn try_it(State(s): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<TryRequest>) -> Response {
    let prompt = req.prompt.trim();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return error(StatusCode::BAD_REQUEST, "prompt must be 1 to 2000 characters");
    }
    let Ok(_slot) = ONE_AT_A_TIME.try_acquire() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "another demo request is running; try again in a moment");
    };
    if !admit(ip, Instant::now()) {
        return error(StatusCode::TOO_MANY_REQUESTS, "demo limit reached for your address; try again later");
    }

    let (stream, head, guard, cluster) = match s.hub.open_demo_link() {
        Ok(v) => v,
        Err(LinkError::NotServing) => {
            return error(StatusCode::SERVICE_UNAVAILABLE, "the pool is not serving a model right now")
        }
        Err(LinkError::Busy) => {
            return error(StatusCode::TOO_MANY_REQUESTS, "every engine slot is busy; try again in a moment")
        }
        Err(e) => return error(StatusCode::SERVICE_UNAVAILABLE, e.as_str()),
    };
    let accepted = s.relay.expect(stream.clone(), head);
    let socket = match tokio::time::timeout(ACCEPT_TIMEOUT, accepted).await {
        Ok(Ok(ws)) => ws,
        _ => {
            s.relay.forget(&stream);
            return error(StatusCode::GATEWAY_TIMEOUT, "the head did not accept the link");
        }
    };

    let body = serde_json::json!({
        "messages": [{ "role": "user", "content": prompt }],
        "max_tokens": MAX_ANSWER_TOKENS,
        "stream": false,
    });
    let started = Instant::now();
    let result = tokio::time::timeout(ANSWER_TIMEOUT, ask(socket, body.to_string())).await;
    drop(guard);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let v = match result {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return error(StatusCode::BAD_GATEWAY, &e),
        Err(_) => return error(StatusCode::GATEWAY_TIMEOUT, "the model took too long"),
    };

    let choice = &v["choices"][0];
    let usage = &v["usage"];
    let completion_tokens = usage["completion_tokens"].as_u64().unwrap_or(0);
    let tokens_per_sec = v["timings"]["predicted_per_second"]
        .as_f64()
        .or_else(|| (elapsed_ms > 0).then(|| completion_tokens as f64 * 1000.0 / elapsed_ms as f64));
    Json(TryResponse {
        answer: choice["message"]["content"].as_str().unwrap_or_default().to_string(),
        summary: Summary {
            prompt_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
            completion_tokens,
            elapsed_ms,
            tokens_per_sec,
            finish_reason: choice["finish_reason"].as_str().map(str::to_string),
            cluster,
        },
    })
    .into_response()
}

/// One HTTP/1.1 request over the link to the head's gate.
async fn ask(socket: WebSocket, body: String) -> Result<serde_json::Value, String> {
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
    let bytes = Limited::new(resp.into_body(), MAX_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    conn.abort();
    if !status.is_success() {
        return Err(format!("the head answered {status}"));
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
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
}

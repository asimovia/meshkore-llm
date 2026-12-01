//! The whole pool as one MeshKore agent (POOL46).
//!
//! Individual nodes are not agents. The service is: any agent on the
//! MeshKore network reads one card, calls one URL and gets an answer from
//! whichever machines hold the model at that moment.
//!
//! - `GET /.well-known/agent.json`: the A2A card. Its availability is the
//!   pool's real state, read when the card is asked for.
//! - `POST /v1/ask` and `POST /v1/chat-completions`: the two skills, at the
//!   path the standard fixes (`POST <card.url>/v1/<skill-id>`, §26). A call
//!   with no credentials gets 401 (the §27 probe sees the route served).
//!   While two machines can run the model the agent is available: a call
//!   made while the copy forms waits for it ([`admit`]); 503 only when the
//!   machines are not there.
//! - Callers sign with their own key (`MeshKore-Sig`, the network's
//!   identity header) and pay in credits, one per token. A person gets one
//!   welcome package ([`WelcomePolicy`]); the node with the same key adds
//!   what it earned by lending. No money, no token, no account to create.
//! - A heartbeat keeps the registry entry current when the operator has set
//!   the agent's id and key in the environment; without them it does not
//!   run.

use crate::credits::{account_holder, network_of, Balance, KeyPlan, Welcome, WelcomePolicy};
use crate::front::{authorise, openai_error, KEYS};
use crate::AppState;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use hyverk_pool::identity;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

pub const CARD_PATH: &str = "/.well-known/agent.json";
pub const SKILL_ASK: &str = "ask";
pub const SKILL_CHAT: &str = "chat-completions";
pub const ASK_PATH: &str = "/v1/ask";
pub const CHAT_PATH: &str = "/v1/chat-completions";

/// The identity header every MeshKore agent signs with.
pub const SIG_HEADER: &str = "meshkore-sig";
/// Signed requests remembered against replay. Kept apart from the nodes'
/// replay cache, so strangers cannot fill the one the pool itself needs.
const MAX_NONCES: usize = 50_000;
/// Longest prompt `ask` takes, in bytes.
pub const MAX_PROMPT_BYTES: usize = 256 * 1024;
/// Whole answers are read back to build the `ask` reply.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// The registry marks an agent offline after five quiet minutes.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(240);

/// What the hub calls itself to the registry and the mirror.
pub const USER_AGENT: &str = concat!("meshkore-llm-hub/", env!("CARGO_PKG_VERSION"));

/// Where the agent is reached. One place decides it for the card, the
/// registry entry and the contact links.
pub fn public_url() -> String {
    std::env::var("HYVERK_PUBLIC_URL")
        .ok()
        .map(|u| u.trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "https://llm.meshkore.com".to_string())
}

// ── Identity ──────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub enum SigError {
    Malformed,
    Stale,
    Mismatch,
}

/// The string a caller signs: `MK1`, method, path, body hash, time, nonce.
pub fn canonical(method: &str, path: &str, body: &[u8], ts: u64, nonce: &str) -> String {
    identity::meshkore_canonical(method, path, body, ts, nonce)
}

/// Check `MeshKore-Sig: v1 <pubkey_b64> <ts> <nonce> <sig_b64>` against this
/// request. Returns the caller's public key in hex (the form a node id has)
/// and the nonce, which the caller of this function must refuse to see twice.
pub fn verify_sig(value: &str, method: &str, path: &str, body: &[u8], now: u64) -> Result<(String, String), SigError> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let [version, pubkey, ts, nonce, sig] = parts[..] else { return Err(SigError::Malformed) };
    if version != "v1" || nonce.is_empty() || nonce.len() > 128 {
        return Err(SigError::Malformed);
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let pubkey: [u8; 32] = b64.decode(pubkey).ok().and_then(|v| v.try_into().ok()).ok_or(SigError::Malformed)?;
    let sig: [u8; 64] = b64.decode(sig).ok().and_then(|v| v.try_into().ok()).ok_or(SigError::Malformed)?;
    let ts: u64 = ts.parse().map_err(|_| SigError::Malformed)?;
    if ts.abs_diff(now) > identity::MAX_SKEW_SECS {
        return Err(SigError::Stale);
    }
    let pubkey = hex::encode(pubkey);
    identity::verify(&pubkey, canonical(method, path, body, ts, nonce).as_bytes(), &hex::encode(sig))
        .map_err(|_| SigError::Mismatch)?;
    Ok((pubkey, nonce.to_string()))
}

/// Nonces of signed requests still inside the accepted window.
#[derive(Default)]
pub struct Nonces(Mutex<HashMap<String, u64>>);

impl Nonces {
    /// False when this key already used this nonce, or when the cache is
    /// full of live entries (refusing is safer than forgetting).
    pub fn remember(&self, pubkey: &str, nonce: &str, now: u64) -> bool {
        let mut seen = self.0.lock().unwrap();
        if seen.len() >= MAX_NONCES {
            seen.retain(|_, exp| *exp > now);
            if seen.len() >= MAX_NONCES {
                return false;
            }
        }
        seen.insert(format!("{pubkey}:{nonce}"), now + 2 * identity::MAX_SKEW_SECS).is_none()
    }
}

static NONCES: LazyLock<Nonces> = LazyLock::new(Nonces::default);

/// The welcome rules this hub runs with, read once from the environment.
pub static POLICY: LazyLock<WelcomePolicy> = LazyLock::new(WelcomePolicy::from_env);

/// Requests paid in credits, per network, in the running hour. Keys are
/// free to make, so what one network can spend is bounded here and not per
/// key.
#[derive(Default)]
pub struct CallGate(Mutex<(u64, HashMap<String, u32>)>);

impl CallGate {
    /// May this network send one more request this hour? Counts it when
    /// the answer is yes.
    pub fn admit(&self, network: &str, per_hour: u32, now: u64) -> bool {
        let mut g = self.0.lock().unwrap();
        let hour = now / 3600;
        if g.0 != hour {
            *g = (hour, HashMap::new());
        }
        let n = g.1.entry(network.to_string()).or_default();
        if *n >= per_hour {
            return false;
        }
        *n += 1;
        true
    }
}

static CALLS: LazyLock<CallGate> = LazyLock::new(CallGate::default);

/// A node joined: its key is the stable identity of a person who installed
/// the daemon, so it gets the welcome package now and can ask the network
/// from anywhere without having called first. Same rules as any caller.
///
/// `wallet` is what the node named in its hello (POOL47): the package goes
/// to the wallet the node earns into, once per wallet, so ten machines on
/// one wallet bring one package.
pub fn welcome_node(hub: &crate::hub::PoolHub, node_id: &str, wallet: Option<&str>, ip: Option<IpAddr>) {
    let now = crate::hub::unix_now();
    let named = wallet.and_then(crate::credits::parse_wallet);
    if wallet.is_some() && named.is_none() {
        warn!(node = &node_id[..node_id.len().min(12)], "Node named a wallet that is not a public wallet id; ignored");
    } else if !hub.ledger.bind(node_id, named.as_deref(), now) {
        info!(node = &node_id[..node_id.len().min(12)], "Node changed wallet too recently; it keeps the one it had");
    }
    let account = hub.ledger.wallet_of(node_id);
    if hub.ledger.welcome(&account, &network_of(ip), &POLICY, now) == Welcome::Granted {
        info!(node = &node_id[..node_id.len().min(12)], "Node joined: welcome credits granted");
    }
}

// ── Card ──────────────────────────────────────────────────────────────────

/// The A2A card. `serving` and `model` come from the pool as it is now.
pub fn public_card(url: &str, serving: bool, model: Option<(&str, &str)>, welcome_credits: u64) -> Value {
    let mut card = json!({
        "name": "MeshKore LLM",
        "url": url,
        "version": env!("CARGO_PKG_VERSION"),
        "description": "A network of computers that lend memory and together run one open-weight language model. The whole network is one agent: send a prompt, get the answer. Paid in credits, never money: 1 credit is 1 token, prompt and answer. A new caller gets a welcome package of free credits.",
        "defaultInputModes": ["application/json"],
        "defaultOutputModes": ["application/json", "text/event-stream"],
        "protocols": ["http", "a2a"],
        "pricing": {
            "unit": "token",
            "amount": 1,
            "currency": "credits",
            "credit": "1 credit = 1 token (prompt tokens plus answer tokens)",
            "welcome_credits": welcome_credits,
            "note": "Credits are not money and cannot be bought or sold; a wallet can only be merged into another wallet of its owner. A new caller gets the welcome package once, as one balance for prompt and answer tokens alike. The only way to get more is to lend a machine to the network; it earns automatically.",
        },
        "availability": { "now": serving },
        "auth": {
            "schemes": ["MeshKore-Sig"],
            "note": "Sign each request with your agent's Ed25519 key (MeshKore-Sig v1). The key is the account; nothing to register.",
            "identity": "https://meshkore.com/reference/agents/identity.md",
            "balance": format!("{url}/pool/v1/credits"),
        },
        "contact": {
            "http": format!("{url}{ASK_PATH}"),
            "a2a": format!("{url}{CARD_PATH}"),
        },
        "documentationUrl": "https://meshkore.com/llm.md",
        "skills": [
            {
                "id": SKILL_ASK,
                "name": "Ask the model",
                "description": "Send one prompt, get one answer. Body: {\"prompt\": string, \"system\"?: string, \"max_tokens\"?: integer, \"thinking\"?: boolean}.",
                "examples": [
                    "Classify this message as spam or not spam, and say why in one line: ...",
                    "Summarize this text in three sentences: ...",
                ],
                "returns": ["output", "model", "usage.prompt_tokens", "usage.completion_tokens", "credits.balance"],
            },
            {
                "id": SKILL_CHAT,
                "name": "Chat completions",
                "description": "OpenAI-compatible chat completions: {\"messages\": [...], \"stream\"?: boolean, ...}. The answer has the OpenAI shape; with \"stream\": true it is server-sent events.",
                "examples": [
                    "{\"messages\":[{\"role\":\"user\",\"content\":\"Draft a two-day plan for Lisbon.\"}]}",
                ],
                "returns": ["choices", "model", "usage.prompt_tokens", "usage.completion_tokens"],
            },
        ],
    });
    if let Some((id, name)) = model {
        card["model"] = json!({ "id": id, "name": name });
    }
    card
}

/// The short entry the registry indexes, pushed with each heartbeat.
pub fn discovery_card(url: &str, serving: bool) -> Value {
    json!({
        "name": "MeshKore LLM",
        "endpoint": url,
        "category": "ai-infra.llm-inference",
        "description": "A network of computers that together run one open-weight language model. Send a prompt, get the answer. Paid in credits, never money; new callers get free credits.",
        "tags": ["llm", "text-generation", "chat-completions", "summarization", "classification", "open-weights", "distributed-inference"],
        "accepts": ["application/json"],
        "produces": ["application/json", "text/event-stream"],
        "protocols": ["http", "a2a"],
        "pricing": { "unit": "token", "amount": 1, "currency": "credits" },
        "availability": { "now": serving },
        "owner_class": "core",
        "brand": "meshkore",
    })
}

fn open_cors(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, OPTIONS"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, authorization, meshkore-sig"));
    r
}

/// Preflight for the card and the skills: the mesh is open by design.
pub async fn preflight() -> Response {
    open_cors(StatusCode::NO_CONTENT.into_response())
}

/// `GET /.well-known/agent.json`.
pub async fn card(State(s): State<AppState>) -> Response {
    let st = s.hub.status();
    // Available, not only serving: a call made while the copy forms waits
    // for it (see [`admit`]), so the agent is there to be called.
    let available = s.hub.is_available();
    let model = match (&st.model_id, &st.model_name) {
        (Some(id), Some(name)) if available => Some((id.as_str(), name.as_str())),
        _ => None,
    };
    let mut r = Json(public_card(&public_url(), available, model, POLICY.credits)).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=60"));
    open_cors(r)
}

// ── Skills ────────────────────────────────────────────────────────────────

/// The answer to a signed caller with nothing left.
pub(crate) fn out_of_credits(b: &Balance) -> Response {
    let mut r = (
        StatusCode::PAYMENT_REQUIRED,
        Json(json!({ "error": {
            "type": "insufficient_credits",
            "message": "this key has no credits left. Nothing is for sale: the only way to get more is to lend a machine to the network (https://meshkore.com/llm#join).",
            "credits": b,
        }})),
    )
        .into_response();
    r.extensions_mut().insert(crate::front::ErrorKind("insufficient_credits".into()));
    r
}

/// Who signed this request, and whether it may ask: an issued key (ours and
/// our partners', as on the front door), or a MeshKore-Sig caller with its
/// credit account. `Err` is the refusal to send back.
#[allow(clippy::result_large_err)]
fn caller(s: &AppState, headers: &HeaderMap, ip: Option<IpAddr>, path: &str, body: &[u8]) -> Result<(String, KeyPlan), Response> {
    if let Some(holder) = authorise(&KEYS.current(), headers) {
        return Ok((holder.to_string(), KEYS.plan(holder)));
    }
    let Some(sig) = headers.get(SIG_HEADER).and_then(|v| v.to_str().ok()) else {
        return Err(unsigned());
    };
    let now = crate::hub::unix_now();
    let (pubkey, nonce) = verify_sig(sig, "POST", path, body, now).map_err(|e| {
        let why = match e {
            SigError::Malformed => "MeshKore-Sig is malformed; expected: v1 <pubkey_b64> <ts> <nonce> <sig_b64>",
            SigError::Stale => "MeshKore-Sig timestamp is more than 120 s from now",
            SigError::Mismatch => "MeshKore-Sig does not verify for this method, path and body",
        };
        openai_error(StatusCode::UNAUTHORIZED, "invalid_signature", why, None)
    })?;
    if !NONCES.remember(&pubkey, &nonce, now) {
        return Err(openai_error(StatusCode::UNAUTHORIZED, "invalid_signature", "nonce already used", None));
    }
    let network = network_of(ip);
    if !CALLS.admit(&network, POLICY.calls_per_hour, now) {
        return Err(openai_error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded", "too many requests from your network; slow down and try again later", Some(600)));
    }
    // The welcome package: once per key, and per person as far as a network
    // tells people apart.
    let welcome = s.hub.ledger.welcome(&pubkey, &network, &POLICY, now);
    if welcome == Welcome::Granted {
        info!(account = &pubkey[..12], "New caller: welcome credits granted");
    }
    let b = s.hub.ledger.balance(&pubkey);
    if b.balance <= 0 {
        // No package for this key, and it has earned nothing by lending.
        // The answer does not say which rule applied or when it lifts.
        if welcome == Welcome::Refused {
            return Err(openai_error(
                StatusCode::TOO_MANY_REQUESTS,
                "welcome_unavailable",
                "no welcome credits are available for this key right now; the package is one per person. Lend a machine to earn credits: https://meshkore.com/llm#join",
                Some(3600),
            ));
        }
        return Err(out_of_credits(&b));
    }
    Ok((account_holder(&pubkey), KeyPlan::credits()))
}

/// The answer to a call with no signature and no key.
fn unsigned() -> Response {
    openai_error(
        StatusCode::UNAUTHORIZED,
        "missing_signature",
        "sign the request with your agent key (MeshKore-Sig v1): https://meshkore.com/reference/agents/identity.md",
        None,
    )
}

/// How long a call waits for a copy that is forming or about to form. A
/// copy of the pinned model loads in about 15 minutes from cold; most waits
/// are a few seconds (a hub restart, a re-form already under way).
pub const WAKE_WAIT: Duration = Duration::from_secs(20 * 60);

/// What both skills do first: who calls (an unsigned or unpaid caller is
/// refused before anything else, so the mesh's probe, an empty unsigned
/// POST, gets 401 and sees the route served), then the pool. While the pool
/// is available ([`crate::hub::PoolHub::is_available`]: serving, forming, or
/// two machines that can hold the model) the call waits for the copy
/// instead of failing; 503 only when the machines are not there or the
/// hub is stopping.
pub(crate) async fn admit(s: &AppState, headers: &HeaderMap, ip: Option<IpAddr>, path: &str, body: Body) -> Result<(String, KeyPlan, Bytes), Response> {
    admit_within(s, headers, ip, path, body, WAKE_WAIT).await
}

/// [`admit`] with the wait as a parameter (tests).
pub(crate) async fn admit_within(
    s: &AppState,
    headers: &HeaderMap,
    ip: Option<IpAddr>,
    path: &str,
    body: Body,
    wait: Duration,
) -> Result<(String, KeyPlan, Bytes), Response> {
    if s.hub.is_draining() {
        return Err(crate::front::not_serving());
    }
    if !s.hub.is_available() {
        // The machines are not there. A probe with no credentials still
        // learns the route exists; nobody is granted anything meanwhile.
        let anonymous = !headers.contains_key(SIG_HEADER) && !headers.contains_key(header::AUTHORIZATION);
        return Err(if anonymous { unsigned() } else { crate::front::not_serving() });
    }
    let body = crate::front::read_body(body).await?;
    let (holder, plan) = caller(s, headers, ip, path, &body)?;
    if !wait_for_serving(&s.hub, wait).await {
        return Err(crate::front::not_serving());
    }
    Ok((holder, plan, body))
}

/// Wait until a copy serves, as long as the pool stays available and the
/// hub does not stop, for at most `limit`. True when it serves.
pub async fn wait_for_serving(hub: &crate::hub::PoolHub, limit: Duration) -> bool {
    let until = tokio::time::Instant::now() + limit;
    loop {
        if hub.is_serving() {
            return true;
        }
        if hub.is_draining() || !hub.is_available() || tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// `POST /v1/chat-completions`: the front door's chat, for signed callers.
pub async fn skill_chat(State(s): State<AppState>, crate::api::ClientIp(ip): crate::api::ClientIp, headers: HeaderMap, body: Body) -> Response {
    let hub = s.hub.clone();
    let (holder, plan, body) = match admit(&s, &headers, ip, CHAT_PATH, body).await {
        Ok(v) => v,
        Err(r) => return open_cors(crate::front::finish(&hub, r, "none")),
    };
    let (r, label) = crate::front::serve(s, holder, plan, body).await;
    open_cors(crate::front::finish(&hub, r, label))
}

/// The chat request `ask` turns a prompt into. Thinking is off unless
/// asked for: the caller wants the answer, not the reasoning before it.
pub fn ask_to_chat(req: &Value) -> Result<Value, &'static str> {
    let Some(obj) = req.as_object() else { return Err("body must be a JSON object") };
    let prompt = obj.get("prompt").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if prompt.is_empty() {
        return Err("\"prompt\" is required: a non-empty string");
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err("\"prompt\" is too long");
    }
    let mut messages = Vec::new();
    if let Some(system) = obj.get("system").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        messages.push(json!({ "role": "system", "content": system }));
    }
    messages.push(json!({ "role": "user", "content": prompt }));
    let thinking = obj.get("thinking").and_then(Value::as_bool).unwrap_or(false);
    let mut chat = json!({
        "messages": messages,
        "stream": false,
        "chat_template_kwargs": { "enable_thinking": thinking },
    });
    if let Some(n) = obj.get("max_tokens").and_then(Value::as_u64) {
        chat["max_tokens"] = n.into();
    }
    Ok(chat)
}

/// The `ask` reply built from a chat completion.
pub fn chat_to_ask(chat: &Value, balance: Option<&Balance>) -> Option<Value> {
    let output = chat.pointer("/choices/0/message/content")?.as_str()?;
    let mut out = json!({
        "output": output,
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "usage": {
            "prompt_tokens": chat.pointer("/usage/prompt_tokens").cloned().unwrap_or(Value::Null),
            "completion_tokens": chat.pointer("/usage/completion_tokens").cloned().unwrap_or(Value::Null),
        },
    });
    if let Some(b) = balance {
        out["credits"] = json!({ "balance": b.balance });
    }
    Some(out)
}

/// `POST /v1/ask`: one prompt in, one answer out.
pub async fn skill_ask(State(s): State<AppState>, crate::api::ClientIp(ip): crate::api::ClientIp, headers: HeaderMap, body: Body) -> Response {
    let hub = s.hub.clone();
    let (holder, plan, body) = match admit(&s, &headers, ip, ASK_PATH, body).await {
        Ok(v) => v,
        Err(r) => return open_cors(crate::front::finish(&hub, r, "none")),
    };
    let chat = match serde_json::from_slice::<Value>(&body).map_err(|_| "body must be a JSON object").and_then(|v| ask_to_chat(&v)) {
        Ok(c) => c,
        Err(why) => return open_cors(openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", why, None)),
    };
    let account = holder.strip_prefix(crate::credits::ACCOUNT_PREFIX).map(str::to_string);
    let chat = Bytes::from(serde_json::to_vec(&chat).expect("json"));
    let (r, label) = crate::front::serve(s, holder, plan, chat).await;
    let r = crate::front::finish(&hub, r, label);
    if r.status() != StatusCode::OK {
        return open_cors(r);
    }
    let (parts, body) = r.into_parts();
    let reply = match axum::body::to_bytes(body, MAX_ANSWER_BYTES).await {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
            // The balance after this answer was booked (its Spend ran when
            // the body ended).
            let b = account.as_deref().map(|a| hub.ledger.balance(a));
            chat_to_ask(&v, b.as_ref())
        }),
        Err(_) => None,
    };
    let Some(reply) = reply else {
        return open_cors(openai_error(StatusCode::BAD_GATEWAY, "bad_answer", "the model returned no answer text", Some(5)));
    };
    let mut out = Json(reply).into_response();
    if let Some(rid) = parts.headers.get("x-request-id") {
        out.headers_mut().insert("x-request-id", rid.clone());
    }
    open_cors(out)
}

/// What `GET /pool/v1/credits` says to a signed caller: its balance. Asking
/// neither opens an account nor grants anything.
#[allow(clippy::result_large_err)]
pub fn credits_view(s: &AppState, headers: &HeaderMap) -> Option<Result<Value, Response>> {
    let sig = headers.get(SIG_HEADER)?.to_str().ok()?;
    let now = crate::hub::unix_now();
    let checked = verify_sig(sig, "GET", "/pool/v1/credits", b"", now)
        .ok()
        .filter(|(pubkey, nonce)| NONCES.remember(pubkey, nonce, now));
    Some(match checked {
        Some((pubkey, _)) => Ok(json!({
            "account": format!("did:key:{pubkey}"),
            "credits": s.hub.ledger.balance(&pubkey),
            "unit": "1 credit = 1 token (prompt tokens plus answer tokens)",
            "welcome_credits": POLICY.credits,
        })),
        None => Err(openai_error(StatusCode::UNAUTHORIZED, "invalid_signature", "MeshKore-Sig does not verify for GET /pool/v1/credits", None)),
    })
}

/// `POST /pool/v1/credits/merge` with `{"to": "mkw_..."}`, signed by the
/// source wallet (POOL47): move everything it earned into `to` and retire
/// it, so the machines that named it earn into `to` from now on. This is
/// how a wallet is changed or rotated. Welcome credits do not move.
pub async fn merge(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    const PATH: &str = "/pool/v1/credits/merge";
    let now = crate::hub::unix_now();
    let signer = headers
        .get(SIG_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|sig| verify_sig(sig, "POST", PATH, &body, now).ok())
        .filter(|(pubkey, nonce)| NONCES.remember(pubkey, nonce, now));
    let Some((from, _)) = signer else {
        return openai_error(StatusCode::UNAUTHORIZED, "invalid_signature", "a merge is signed by the source wallet (MeshKore-Sig v1) and is good once", None);
    };
    let to = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v.get("to").and_then(Value::as_str).and_then(crate::credits::parse_wallet));
    let Some(to) = to else {
        return openai_error(StatusCode::BAD_REQUEST, "invalid_request_error", "\"to\" must be a wallet id: mkw_ and 64 hex characters", None);
    };
    match s.hub.ledger.merge(&from, &to) {
        Ok(moved) => {
            info!(from = &from[..12], to = &to[..12], moved, "Wallet merged");
            Json(json!({ "moved": moved, "from": s.hub.ledger.balance(&from), "to_wallet": format!("{}{to}", crate::credits::WALLET_PREFIX) })).into_response()
        }
        Err(e) => {
            let why = match e {
                crate::credits::MergeError::SameWallet => "a wallet cannot merge into itself",
                crate::credits::MergeError::Retired => "the destination wallet has itself merged away",
                crate::credits::MergeError::NothingToMove => "this wallet already merged and has nothing left to move",
            };
            openai_error(StatusCode::CONFLICT, "merge_refused", why, None)
        }
    }
}

// ── Registry heartbeat ────────────────────────────────────────────────────

/// What the heartbeat needs. `None` (no id or no key in the environment)
/// means the hub does not announce itself: nothing is registered by code.
pub struct Registry {
    pub api: String,
    pub agent_id: String,
    api_key: String,
}

impl Registry {
    pub fn from_env() -> Option<Self> {
        let get = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Some(Self {
            api: get("MESHKORE_API").unwrap_or_else(|| "https://api.meshkore.com".into()).trim_end_matches('/').to_string(),
            agent_id: get("MESHKORE_AGENT_ID")?,
            api_key: get("MESHKORE_AGENT_API_KEY")?,
        })
    }

    pub fn new(api: &str, agent_id: &str, api_key: &str) -> Self {
        Self { api: api.trim_end_matches('/').to_string(), agent_id: agent_id.into(), api_key: api_key.into() }
    }

    /// One beat, the registry's presence contract (as the greeter does it):
    /// a token from the id and key, the discovery card with the `endpoint`
    /// it is reached at, then `POST /v1/agents/me/heartbeat`, which is what
    /// the registry counts as live. All three every time: a beat after a
    /// hub or registry restart re-registers everything at once.
    pub async fn beat(&self, http: &reqwest::Client, url: &str, available: bool) -> Result<(), String> {
        let token: Value = http
            .post(format!("{}/v1/agents/token", self.api))
            .json(&json!({ "agent_id": self.agent_id, "api_key": self.api_key }))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("token: {}", e.without_url()))?
            .json()
            .await
            .map_err(|e| format!("token: {}", e.without_url()))?;
        let token = token.get("token").and_then(Value::as_str).ok_or("token: no token in the answer")?;
        let card = discovery_card(url, available);
        http.patch(format!("{}/v1/agents/me", self.api))
            .bearer_auth(token)
            .json(&json!({
                "endpoint": url,
                "description": card["description"],
                "capabilities": card["tags"],
                "agent_card": card,
            }))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("card: {}", e.without_url()))?;
        http.post(format!("{}/v1/agents/me/heartbeat", self.api))
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("heartbeat: {}", e.without_url()))?;
        Ok(())
    }

    /// What the registry shows: `Some(true)` when it lists the agent live.
    /// `None` when it cannot be read (then nothing is concluded).
    pub async fn is_live(&self, http: &reqwest::Client) -> Option<bool> {
        // The registry caches this page at the edge for 5 min per URL; a
        // fresh query string reads the row itself.
        let fresh = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let v: Value = http.get(format!("{}/v1/agents/{}?fresh={fresh}", self.api, self.agent_id)).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
        let a = v.get("agent").unwrap_or(&v);
        let live = a.get("live").and_then(|l| l.as_u64().map(|n| n > 0).or_else(|| l.as_bool()));
        let online = a.get("online").and_then(Value::as_bool);
        live.or(online)
    }
}

/// The client for the registry: with a User-Agent, which Cloudflare in front
/// of api.meshkore.com requires (it answers 403, error 1010, without one).
pub fn registry_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder().timeout(Duration::from_secs(20)).user_agent(USER_AGENT).build()
}

/// What the heartbeat loop last did, for `GET /pool/v1/agent`.
#[derive(Default, Clone, serde::Serialize)]
pub struct BeatState {
    /// Unix seconds of the last beat the registry accepted (0: none yet).
    pub last_ok: u64,
    /// Failed beats in a row now.
    pub failures: u32,
    /// The last failure, without secrets (empty: none since start).
    pub last_error: String,
    /// Whether the heartbeat runs at all (the two secrets are set).
    pub enabled: bool,
}

static BEAT: Mutex<BeatState> = Mutex::new(BeatState { last_ok: 0, failures: 0, last_error: String::new(), enabled: false });

/// `GET /pool/v1/agent`: the agent's presence as the hub keeps it.
pub async fn presence(State(s): State<AppState>) -> Response {
    let b = BEAT.lock().unwrap().clone();
    let mut r = Json(json!({
        "agent_id": std::env::var("MESHKORE_AGENT_ID").unwrap_or_default(),
        "available": s.hub.is_available(),
        "serving": s.hub.is_serving(),
        "heartbeat": b,
    }))
    .into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    open_cors(r)
}

/// How often the registry's own view is checked (watchdog).
const WATCH_EVERY: Duration = Duration::from_secs(15 * 60);
/// First retry after a failed beat; doubles up to [`HEARTBEAT_EVERY`].
const RETRY_FIRST: Duration = Duration::from_secs(5);

/// The wait before the next beat: the steady period after a good one,
/// otherwise a backoff that doubles and never stops trying.
pub fn next_wait(failures: u32) -> Duration {
    if failures == 0 {
        return HEARTBEAT_EVERY;
    }
    RETRY_FIRST.saturating_mul(1 << failures.min(10).saturating_sub(1)).min(HEARTBEAT_EVERY)
}

/// Keep the agent live on the registry until `shutdown`, without ever
/// giving up (operator, 2026-11-27: no alerts; it heals itself). Beats at
/// start (so a restarted hub or host re-registers at once), every 4 min,
/// and with a doubling backoff after a failure. Every 15 min it reads the
/// registry's own view and beats at once if it does not show the agent
/// live. Does nothing when the environment names no agent.
pub fn spawn_heartbeat(hub: std::sync::Arc<crate::hub::PoolHub>, shutdown: CancellationToken) {
    let Some(reg) = Registry::from_env() else {
        info!("MeshKore registry heartbeat off: MESHKORE_AGENT_ID and MESHKORE_AGENT_API_KEY are not both set");
        return;
    };
    // api.meshkore.com sits behind Cloudflare, which refuses a request with
    // no User-Agent (error 1010); reqwest sends none by default. Without
    // this every beat failed with 403 and the agent never showed live.
    let Ok(http) = registry_client() else { return };
    BEAT.lock().unwrap().enabled = true;
    info!(agent = %reg.agent_id, "MeshKore registry heartbeat on");
    tokio::spawn(async move {
        let mut failures: u32 = 0;
        let mut watched = tokio::time::Instant::now();
        loop {
            let available = hub.is_available();
            match reg.beat(&http, &public_url(), available).await {
                Ok(()) => {
                    // One line per beat (every 4 min): the log is the proof
                    // the hub itself keeps the agent live.
                    info!(available, after_failures = failures, "MeshKore registry beat ok");
                    failures = 0;
                    BEAT.lock().unwrap().last_ok = crate::hub::unix_now();
                }
                Err(e) => {
                    BEAT.lock().unwrap().last_error = e.clone();
                    // Logged on the first failure and then every tenth, not each retry.
                    if failures % 10 == 0 {
                        warn!(error = %e, failures, "MeshKore registry heartbeat failed; retrying");
                    }
                    failures = failures.saturating_add(1);
                }
            }
            BEAT.lock().unwrap().failures = failures;
            let mut wait = next_wait(failures);
            if failures == 0 && watched.elapsed() >= WATCH_EVERY {
                watched = tokio::time::Instant::now();
                if reg.is_live(&http).await == Some(false) {
                    warn!("MeshKore registry shows the agent not live after a good beat; beating again");
                    wait = RETRY_FIRST;
                }
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyverk_pool::identity::NodeKey;

    fn header(key: &NodeKey, method: &str, path: &str, body: &[u8], ts: u64, nonce: &str) -> String {
        let b64 = base64::engine::general_purpose::STANDARD;
        let sig = hex::decode(key.sign(canonical(method, path, body, ts, nonce).as_bytes())).unwrap();
        format!("v1 {} {ts} {nonce} {}", b64.encode(hex::decode(key.node_id()).unwrap()), b64.encode(sig))
    }

    /// The header the network's agents send verifies, and names the same
    /// key a node with that secret would have. Negative controls: another
    /// path, another body, a late clock, a cut header.
    #[test]
    fn meshkore_sig_binds_method_path_body_and_time() {
        let key = NodeKey::generate();
        let h = header(&key, "POST", ASK_PATH, b"{}", 1000, "n1");
        assert_eq!(verify_sig(&h, "POST", ASK_PATH, b"{}", 1000), Ok((key.node_id(), "n1".to_string())));
        assert_eq!(verify_sig(&h, "POST", ASK_PATH, b"{}", 1100).map(|v| v.0), Ok(key.node_id()), "inside the window");
        assert_eq!(verify_sig(&h, "POST", CHAT_PATH, b"{}", 1000), Err(SigError::Mismatch));
        assert_eq!(verify_sig(&h, "GET", ASK_PATH, b"{}", 1000), Err(SigError::Mismatch));
        assert_eq!(verify_sig(&h, "POST", ASK_PATH, b"{ }", 1000), Err(SigError::Mismatch));
        assert_eq!(verify_sig(&h, "POST", ASK_PATH, b"{}", 1000 + identity::MAX_SKEW_SECS + 1), Err(SigError::Stale));
        assert_eq!(verify_sig("v1 abc 1000 n1", "POST", ASK_PATH, b"{}", 1000), Err(SigError::Malformed));
        assert_eq!(verify_sig(&h.replacen("v1", "v2", 1), "POST", ASK_PATH, b"{}", 1000), Err(SigError::Malformed));
        // Someone else's signature under this key's name.
        let other = header(&NodeKey::generate(), "POST", ASK_PATH, b"{}", 1000, "n1");
        let forged = format!("v1 {} 1000 n1 {}", h.split(' ').nth(1).unwrap(), other.split(' ').nth(4).unwrap());
        assert_eq!(verify_sig(&forged, "POST", ASK_PATH, b"{}", 1000), Err(SigError::Mismatch));
    }

    /// The header a node builds with its pool key is one the hub accepts,
    /// and it names the node's own id: what it earned is what it spends.
    #[test]
    fn a_nodes_own_header_verifies_as_that_node() {
        let key = NodeKey::generate();
        let h = key.meshkore_sig("GET", "/pool/v1/credits", b"", 500);
        assert_eq!(verify_sig(&h, "GET", "/pool/v1/credits", b"", 500).map(|v| v.0), Ok(key.node_id()));
        assert_eq!(verify_sig(&h, "GET", "/pool/v1/other", b"", 500), Err(SigError::Mismatch));
    }

    /// The canonical string is the one api.meshkore.com signs and checks.
    #[test]
    fn canonical_string_matches_the_network() {
        assert_eq!(
            canonical("POST", "/v1/ask", b"", 7, "x"),
            "MK1\nPOST\n/v1/ask\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n7\nx"
        );
    }

    #[test]
    fn a_nonce_is_good_once_per_key() {
        let n = Nonces::default();
        assert!(n.remember("a", "1", 10));
        assert!(!n.remember("a", "1", 11), "replay");
        assert!(n.remember("b", "1", 11), "another key, same nonce");
        // Full of live entries: refuse. Once they expire: room again.
        for i in 0..MAX_NONCES {
            n.0.lock().unwrap().insert(format!("x:{i}"), 1000);
        }
        assert!(!n.remember("c", "1", 20));
        assert!(n.remember("c", "1", 1001));
    }

    /// POOL47: an issued key bound to a wallet has no free tier. With the
    /// wallet empty it is refused with 402 before anything else, whatever
    /// its plan says. Negative control: the same key unbound is not asked
    /// for credits (it goes on to the pool, which here is not serving).
    #[tokio::test]
    async fn a_bound_key_is_refused_when_its_wallet_is_empty() {
        let s = app();
        let wallet = "5e".repeat(32);
        let body = || Bytes::from_static(b"{\"messages\":[]}");
        s.hub.ledger.set_key_wallets([("meshkore-agents".to_string(), wallet.clone())].into());
        let (r, _) = crate::front::serve(s.clone(), "meshkore-agents".into(), KeyPlan::internal(), body()).await;
        assert_eq!(r.status(), StatusCode::PAYMENT_REQUIRED);
        // Its machines earn: now it passes the wallet and reaches the pool.
        s.hub.ledger.bind("m1", Some(&wallet), 0);
        s.hub.ledger.credit(&[("m1".into(), 1)], 5000);
        let (r, _) = crate::front::serve(s.clone(), "meshkore-agents".into(), KeyPlan::internal(), body()).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "paid for; only the empty pool stops it");
        // Our own wallet never blocks our consumers: marked `overdraft`,
        // the key is served with the wallet empty and far in the red, and
        // the debt shows in the balance for later earnings to pay.
        let ours = "0d".repeat(32);
        s.hub.ledger.set_key_wallets([("meshkore-agents".to_string(), ours.clone()), ("partner".to_string(), wallet.clone())].into());
        s.hub.ledger.set_overdraft(["meshkore-agents".to_string()].into_iter().collect());
        s.hub.ledger.spend("meshkore-agents", 9000, 1000, 1);
        assert_eq!(s.hub.ledger.balance(&ours).balance, -10_000);
        let (r, _) = crate::front::serve(s.clone(), "meshkore-agents".into(), KeyPlan::internal(), body()).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "in the red and still let through to the pool");
        s.hub.ledger.credit(&[("m9".into(), 1)], 0);
        s.hub.ledger.bind("m9", Some(&ours), 0);
        s.hub.ledger.credit(&[("m9".into(), 1)], 4000);
        assert_eq!(s.hub.ledger.balance(&ours).balance, -6000, "earnings pay the debt down");
        // Negative control: someone else's wallet, bound without the mark,
        // is refused at zero, as before.
        s.hub.ledger.spend("partner", 5000, 0, 1);
        assert!(s.hub.ledger.balance(&wallet).balance <= 0);
        let (r, _) = crate::front::serve(s.clone(), "partner".into(), KeyPlan::internal(), body()).await;
        assert_eq!(r.status(), StatusCode::PAYMENT_REQUIRED);
        // And the mark on a key with no wallet changes nothing for others.
        assert!(!s.hub.ledger.may_overdraw("partner"));
        // Unbound: the old free tier, never asked for credits.
        s.hub.ledger.set_key_wallets(HashMap::new());
        let (r, _) = crate::front::serve(s.clone(), "reddit-classifier".into(), KeyPlan::internal(), body()).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A merge is signed by the source wallet and good once. Negative
    /// controls: no signature, someone else's signature for another body,
    /// and the same signed request sent twice.
    #[tokio::test]
    async fn a_merge_needs_the_source_wallets_signature_once() {
        let s = app();
        let (from, to) = (NodeKey::generate(), NodeKey::generate());
        s.hub.ledger.credit(&[(from.node_id(), 1)], 700);
        let body = serde_json::to_vec(&json!({ "to": format!("mkw_{}", to.node_id()) })).unwrap();
        let path = "/pool/v1/credits/merge";
        let call = |h: HeaderMap, b: Vec<u8>| merge(State(s.clone()), h, Bytes::from(b));
        let sig = |k: &NodeKey, b: &[u8]| {
            let mut h = HeaderMap::new();
            h.insert(SIG_HEADER, k.meshkore_sig("POST", path, b, crate::hub::unix_now()).parse().unwrap());
            h
        };
        assert_eq!(call(HeaderMap::new(), body.clone()).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(call(sig(&from, b"{}"), body.clone()).await.status(), StatusCode::UNAUTHORIZED, "signed for another body");
        assert_eq!(s.hub.ledger.balance(&to.node_id()).balance, 0, "nothing moved yet");

        let once = sig(&from, &body);
        assert_eq!(call(once.clone(), body.clone()).await.status(), StatusCode::OK);
        assert_eq!(s.hub.ledger.balance(&to.node_id()).balance, 700);
        assert_eq!(s.hub.ledger.balance(&from.node_id()).balance, 0);
        assert_eq!(call(once, body.clone()).await.status(), StatusCode::UNAUTHORIZED, "replay");
        // The destination cannot pull: only the source's key moves credits.
        let pull = serde_json::to_vec(&json!({ "to": format!("mkw_{}", to.node_id()) })).unwrap();
        s.hub.ledger.credit(&[("someone".into(), 1)], 50);
        assert_eq!(call(sig(&to, &pull), pull.clone()).await.status(), StatusCode::CONFLICT, "into itself");
        assert_eq!(call(sig(&from, b"x"), b"x".to_vec()).await.status(), StatusCode::BAD_REQUEST, "no destination");
    }

    /// What one network can send in an hour is bounded whatever keys it
    /// uses. Negative control: the request past the limit is refused, while
    /// another network and the next hour are not.
    #[test]
    fn calls_are_limited_per_network_and_hour() {
        let g = CallGate::default();
        for _ in 0..3 {
            assert!(g.admit("198.51.100.0/24", 3, 7200));
        }
        assert!(!g.admit("198.51.100.0/24", 3, 7300), "this network is over its hour");
        assert!(g.admit("203.0.113.0/24", 3, 7300), "another network is not");
        assert!(g.admit("198.51.100.0/24", 3, 10_800), "next hour");
    }

    fn app() -> AppState {
        let hub = std::sync::Arc::new(crate::hub::PoolHub::new(hyverk_pool::catalog::Catalog::builtin(), crate::hub::PoolConfig::default()));
        let relay = hub.relay.clone();
        let (_tx, feed) = tokio::sync::watch::channel::<std::sync::Arc<str>>("{}".into());
        AppState { hub, relay, feed }
    }

    fn signed(key: &NodeKey, body: &[u8], nonce: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(SIG_HEADER, header(key, "POST", ASK_PATH, body, crate::hub::unix_now(), nonce).parse().unwrap());
        h
    }

    fn refusal(r: Result<(String, KeyPlan), Response>) -> (StatusCode, String) {
        let r = r.expect_err("refused");
        (r.status(), r.extensions().get::<crate::front::ErrorKind>().map(|k| k.0.clone()).unwrap_or_default())
    }

    /// The loop a new caller goes through: unsigned is refused, the first
    /// signed request opens an account with free credits, a replay is
    /// refused, and with the credits spent the answer is 402. Negative
    /// control: the third new key from the same address gets no credits.
    #[test]
    fn a_new_signed_caller_gets_free_credits_once_and_then_pays() {
        let s = app();
        let ip: Option<IpAddr> = Some("192.0.2.41".parse().unwrap());
        assert_eq!(refusal(caller(&s, &HeaderMap::new(), ip, ASK_PATH, b"{}")).0, StatusCode::UNAUTHORIZED);

        let key = NodeKey::generate();
        let (holder, plan) = caller(&s, &signed(&key, b"{}", "a"), ip, ASK_PATH, b"{}").expect("admitted");
        assert_eq!(holder, account_holder(&key.node_id()));
        assert_eq!(plan, KeyPlan::credits());
        assert_eq!(s.hub.ledger.balance(&key.node_id()).balance, POLICY.credits as i64);

        assert_eq!(refusal(caller(&s, &signed(&key, b"{}", "a"), ip, ASK_PATH, b"{}")), (StatusCode::UNAUTHORIZED, "invalid_signature".into()));
        // A signature for another body does not pass for this one.
        assert_eq!(refusal(caller(&s, &signed(&key, b"{}", "b"), ip, ASK_PATH, b"{\"x\":1}")).0, StatusCode::UNAUTHORIZED);

        s.hub.ledger.spend(&holder, POLICY.credits, 0, crate::hub::unix_now());
        assert_eq!(refusal(caller(&s, &signed(&key, b"{}", "c"), ip, ASK_PATH, b"{}")), (StatusCode::PAYMENT_REQUIRED, "insufficient_credits".into()));
        // No second package for the same key, ever.
        assert_eq!(s.hub.ledger.balance(&key.node_id()).granted, POLICY.credits);

        // Same network, a new key right away: no package (one per person),
        // and nothing about it is kept.
        let late = NodeKey::generate();
        let same_net: Option<IpAddr> = Some("192.0.2.200".parse().unwrap());
        assert_eq!(refusal(caller(&s, &signed(&late, b"{}", "a"), same_net, ASK_PATH, b"{}")), (StatusCode::TOO_MANY_REQUESTS, "welcome_unavailable".into()));
        assert!(!s.hub.ledger.has_account(&late.node_id()), "a refused key leaves nothing in the ledger");
        // Another network is another person.
        assert!(caller(&s, &signed(&NodeKey::generate(), b"{}", "a"), Some("192.0.3.1".parse().unwrap()), ASK_PATH, b"{}").is_ok());
        // And a key whose node earned credits by lending pays with them.
        s.hub.ledger.credit(&[(late.node_id(), 1)], 500);
        assert!(caller(&s, &signed(&late, b"{}", "b"), same_net, ASK_PATH, b"{}").is_ok());
    }

    /// A node that joins gets its package then, once. Negative control: a
    /// second node from the same network joining right after gets none.
    #[test]
    fn a_node_is_welcomed_when_it_joins() {
        let s = app();
        let (a, b) = (NodeKey::generate(), NodeKey::generate());
        let ip: Option<IpAddr> = Some("192.0.9.5".parse().unwrap());
        welcome_node(&s.hub, &a.node_id(), None, ip);
        welcome_node(&s.hub, &a.node_id(), None, ip);
        assert_eq!(s.hub.ledger.balance(&a.node_id()).granted, POLICY.credits);
        welcome_node(&s.hub, &b.node_id(), None, Some("192.0.9.77".parse().unwrap()));
        assert_eq!(s.hub.ledger.balance(&b.node_id()).granted, 0, "same network, second key");
    }

    /// §26: every skill in the card is served at /v1/<id>, and the card's
    /// availability is the pool's state, not a constant.
    #[test]
    fn card_advertises_what_is_served_and_the_real_state() {
        let up = public_card("https://x.test", true, Some(("m1", "Model One")), 123);
        let ids: Vec<&str> = up["skills"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [SKILL_ASK, SKILL_CHAT]);
        assert_eq!(format!("/v1/{}", ids[0]), ASK_PATH);
        assert_eq!(format!("/v1/{}", ids[1]), CHAT_PATH);
        assert_eq!(up["url"], "https://x.test");
        assert_eq!(up["availability"]["now"], true);
        assert_eq!(up["model"]["id"], "m1");
        assert_eq!(up["pricing"]["currency"], "credits");
        assert_eq!(up["pricing"]["welcome_credits"], 123);
        assert!(up["pricing"]["credit"].as_str().unwrap().contains("1 credit = 1 token"));
        let down = public_card("https://x.test", false, None, 123);
        assert_eq!(down["availability"]["now"], false);
        assert!(down.get("model").is_none(), "no model named while none serves");
        assert_eq!(discovery_card("https://x.test", false)["availability"]["now"], false);
        assert_eq!(discovery_card("https://x.test", true)["endpoint"], "https://x.test");
    }

    #[test]
    fn ask_becomes_a_chat_request_and_back() {
        let chat = ask_to_chat(&json!({ "prompt": " hi ", "system": "be brief", "max_tokens": 50 })).unwrap();
        assert_eq!(chat["messages"], json!([{ "role": "system", "content": "be brief" }, { "role": "user", "content": "hi" }]));
        assert_eq!(chat["max_tokens"], 50);
        assert_eq!(chat["stream"], false);
        assert_eq!(chat["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(ask_to_chat(&json!({ "prompt": "x", "thinking": true })).unwrap()["chat_template_kwargs"]["enable_thinking"], true);
        assert!(ask_to_chat(&json!({ "prompt": "  " })).is_err());
        assert!(ask_to_chat(&json!({})).is_err(), "an empty body is a 400, not a 404: the route exists");
        assert!(ask_to_chat(&json!([1])).is_err());

        let answer = json!({ "model": "m1", "choices": [{ "message": { "content": "hello" } }], "usage": { "prompt_tokens": 3, "completion_tokens": 1 } });
        let b = Balance { granted: 10, earned: 0, spent: 4, merged_in: 0, merged_out: 0, balance: 6, pending: 0 };
        let out = chat_to_ask(&answer, Some(&b)).unwrap();
        assert_eq!(out, json!({ "output": "hello", "model": "m1", "usage": { "prompt_tokens": 3, "completion_tokens": 1 }, "credits": { "balance": 6 } }));
        // Every path the card promises in `returns` is in the reply.
        let card = public_card("u", true, None, 1);
        for path in card["skills"][0]["returns"].as_array().unwrap() {
            let pointer = format!("/{}", path.as_str().unwrap().replace('.', "/"));
            assert!(out.pointer(&pointer).is_some_and(|v| !v.is_null()), "{pointer} missing");
        }
        assert!(chat_to_ask(&json!({ "choices": [] }), None).is_none());
    }
}

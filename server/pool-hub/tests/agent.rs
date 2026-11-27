//! POOL46 over real HTTP: the card, the skills while nothing serves, and the
//! registry heartbeat against a stand-in registry.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use hyverk_pool::catalog::Catalog;
use hyverk_pool_hub::agent::{next_wait, registry_client, Registry, ASK_PATH, CARD_PATH, CHAT_PATH};
use hyverk_pool_hub::hub::PoolConfig;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    });
    format!("http://{addr}")
}

async fn hub() -> String {
    let state = hyverk_pool_hub::start(Catalog::builtin(), PoolConfig::default(), CancellationToken::new());
    serve(hyverk_pool_hub::router(state, false)).await
}

/// A hub with no machines: the card says it is not available now. The
/// mesh's probe (§27: an empty, unsigned POST) still gets 401 from both
/// skills, so the route is seen served and the agent is never marked broken
/// for a pool that is resting (operator, 2026-11-27); a signed caller gets
/// 503 with Retry-After. Negative control: a path the card does not
/// advertise is 404.
#[tokio::test]
async fn an_empty_pool_is_an_agent_that_says_it_is_not_serving() {
    let base = hub().await;
    let http = reqwest::Client::new();

    let card = http.get(format!("{base}{CARD_PATH}")).send().await.unwrap();
    assert_eq!(card.status(), 200);
    assert_eq!(card.headers()["access-control-allow-origin"], "*");
    let card: Value = card.json().await.unwrap();
    assert_eq!(card["availability"]["now"], false);
    assert!(card.get("model").is_none());
    for skill in card["skills"].as_array().unwrap() {
        let path = format!("/v1/{}", skill["id"].as_str().unwrap());
        assert!(path == ASK_PATH || path == CHAT_PATH);
        let r = http.post(format!("{base}{path}")).header("x-meshkore-probe", "conformance").json(&json!({})).send().await.unwrap();
        assert_eq!(r.status(), 401, "{path}: the probe sees the route, not a 5xx");
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
        let key = hyverk_pool::identity::NodeKey::generate();
        let sig = key.meshkore_sig("POST", &path, b"{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
        let r = http.post(format!("{base}{path}")).header("meshkore-sig", sig).header("content-type", "application/json").body("{}").send().await.unwrap();
        assert_eq!(r.status(), 503, "{path}: a real caller learns there are no machines");
        assert!(r.headers().contains_key("retry-after"));
        let pre = http.request(reqwest::Method::OPTIONS, format!("{base}{path}")).send().await.unwrap();
        assert_eq!(pre.status(), 204);
        assert!(pre.headers()["access-control-allow-headers"].to_str().unwrap().contains("meshkore-sig"));
    }
    let unknown = http.post(format!("{base}/v1/no-such-skill")).json(&json!({})).send().await.unwrap();
    assert_eq!(unknown.status(), 404);
    // Asking for a balance with a broken signature is refused, not answered.
    let bad = http.get(format!("{base}/pool/v1/credits")).header("meshkore-sig", "v1 x 1 n y").send().await.unwrap();
    assert_eq!(bad.status(), 401);
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// One beat is the registry's presence contract, in order: a token from the
/// agent's id and key; the discovery card with the `endpoint` the agent is
/// reached at; then `POST /v1/agents/me/heartbeat`, which is what makes the
/// registry list it live (the greeter does the same). Negative controls: a
/// refused key pushes no card and sends no heartbeat; a refused heartbeat
/// fails the beat (so the loop retries) instead of passing as live.
#[tokio::test]
async fn a_beat_is_token_card_with_endpoint_then_heartbeat() {
    let calls: Calls = Arc::default();
    let refuse_beat = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rb = refuse_beat.clone();
    let registry = Router::new()
        .route(
            "/v1/agents/token",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                c.lock().unwrap().push(("token".into(), b.clone()));
                if b["api_key"] == "right" {
                    Ok(Json(json!({ "token": "jwt-1" })))
                } else {
                    Err(axum::http::StatusCode::UNAUTHORIZED)
                }
            }),
        )
        .route(
            "/v1/agents/me",
            patch(|State(c): State<Calls>, h: HeaderMap, Json(b): Json<Value>| async move {
                assert_eq!(h["authorization"], "Bearer jwt-1");
                c.lock().unwrap().push(("card".into(), b));
                Json(json!({ "ok": true }))
            }),
        )
        .route(
            "/v1/agents/me/heartbeat",
            post(move |State(c): State<Calls>, h: HeaderMap| {
                let rb = rb.clone();
                async move {
                    assert_eq!(h["authorization"], "Bearer jwt-1");
                    c.lock().unwrap().push(("heartbeat".into(), Value::Null));
                    if rb.load(std::sync::atomic::Ordering::SeqCst) {
                        Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
                    } else {
                        Ok(Json(json!({ "ok": true })))
                    }
                }
            }),
        )
        .with_state(calls.clone());
    let api = serve(registry).await;
    let http = reqwest::Client::new();

    Registry::new(&api, "meshkore-llm", "right").beat(&http, "https://x.test", true).await.unwrap();
    {
        let seen = calls.lock().unwrap();
        let kinds: Vec<&str> = seen.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(kinds, ["token", "card", "heartbeat"]);
        assert_eq!(seen[0].1["agent_id"], "meshkore-llm");
        assert_eq!(seen[1].1["endpoint"], "https://x.test", "the registry needs the endpoint to list the agent live");
        let card = &seen[1].1["agent_card"];
        assert_eq!(card["endpoint"], "https://x.test");
        assert_eq!(card["availability"]["now"], true);
        assert_eq!(card["pricing"]["currency"], "credits");
        assert_eq!(seen[1].1["capabilities"], card["tags"]);
    }

    let err = Registry::new(&api, "meshkore-llm", "wrong").beat(&http, "https://x.test", false).await.unwrap_err();
    assert!(err.starts_with("token:"), "{err}");
    assert!(!err.contains("wrong"), "the key is never in an error message");
    assert_eq!(calls.lock().unwrap().len(), 4, "no card and no heartbeat after a refused token");

    refuse_beat.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = Registry::new(&api, "meshkore-llm", "right").beat(&http, "https://x.test", true).await.unwrap_err();
    assert!(err.starts_with("heartbeat:"), "{err}");
}

/// The watchdog reads the registry's own view: `live` 1 or 0 (or `online`).
/// Unreadable is `None`, never "not live".
#[tokio::test]
async fn the_watchdog_reads_live_from_the_registry() {
    let registry = Router::new()
        .route("/v1/agents/up", get(|| async { Json(json!({ "agent": { "live": 1 } })) }))
        .route("/v1/agents/down", get(|| async { Json(json!({ "agent": { "live": 0 } })) }))
        .route("/v1/agents/flag", get(|| async { Json(json!({ "agent": { "online": true } })) }));
    let api = serve(registry).await;
    let http = reqwest::Client::new();
    assert_eq!(Registry::new(&api, "up", "k").is_live(&http).await, Some(true));
    assert_eq!(Registry::new(&api, "down", "k").is_live(&http).await, Some(false));
    assert_eq!(Registry::new(&api, "flag", "k").is_live(&http).await, Some(true));
    assert_eq!(Registry::new(&api, "missing", "k").is_live(&http).await, None);
}

/// After a failure the beat is retried soon and ever more slowly, but never
/// slower than the steady period, and never given up.
#[test]
fn a_failed_beat_retries_with_backoff_forever() {
    use std::time::Duration;
    assert_eq!(next_wait(0), Duration::from_secs(240));
    assert_eq!(next_wait(1), Duration::from_secs(5));
    assert_eq!(next_wait(2), Duration::from_secs(10));
    assert_eq!(next_wait(4), Duration::from_secs(40));
    assert_eq!(next_wait(7), Duration::from_secs(240));
    assert_eq!(next_wait(u32::MAX), Duration::from_secs(240));
}

/// The registry's front (Cloudflare) refuses a request with no User-Agent
/// (403, error 1010). The hub's client sends one, so its beat goes through.
/// Negative control: reqwest's default client, which sends none, fails.
#[tokio::test]
async fn the_registry_client_names_itself() {
    let gate = |h: HeaderMap| async move {
        if h.contains_key("user-agent") { Ok(Json(json!({ "token": "t", "ok": true }))) } else { Err(axum::http::StatusCode::FORBIDDEN) }
    };
    let registry = Router::new()
        .route("/v1/agents/token", post(move |h: HeaderMap| gate(h)))
        .route("/v1/agents/me", patch(move |h: HeaderMap| gate(h)))
        .route("/v1/agents/me/heartbeat", post(move |h: HeaderMap| gate(h)));
    let api = serve(registry).await;
    let reg = Registry::new(&api, "meshkore-llm", "k");
    reg.beat(&registry_client().unwrap(), "https://x.test", true).await.unwrap();
    let err = reg.beat(&reqwest::Client::new(), "https://x.test", true).await.unwrap_err();
    assert!(err.starts_with("token:"), "{err}");
}

//! POOL46 over real HTTP: the card, the skills while nothing serves, and the
//! registry heartbeat against a stand-in registry.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{patch, post};
use axum::{Json, Router};
use hyverk_pool::catalog::Catalog;
use hyverk_pool_hub::agent::{Registry, ASK_PATH, CARD_PATH, CHAT_PATH};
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

/// A hub with no machines: the card says so, and both skills answer 503
/// before asking who is calling, which is what makes a prober (§27) mark
/// the agent as not operational. Negative control: a path the card does not
/// advertise is 404, so the 503 is the route speaking.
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
        let r = http.post(format!("{base}{path}")).json(&json!({})).send().await.unwrap();
        assert_eq!(r.status(), 503, "{path}");
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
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

/// One beat is the two calls the registry asks for, in order: a token from
/// the agent's id and key, then the discovery card under that token, with
/// the pool's state in it. Negative control: a registry that refuses the
/// key makes the beat fail, and no card is pushed.
#[tokio::test]
async fn heartbeat_asks_for_a_token_then_pushes_the_card() {
    let calls: Calls = Arc::default();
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
        .with_state(calls.clone());
    let api = serve(registry).await;
    let http = reqwest::Client::new();

    Registry::new(&api, "meshkore-llm", "right").beat(&http, "https://x.test", true).await.unwrap();
    {
        let seen = calls.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, "token");
        assert_eq!(seen[0].1["agent_id"], "meshkore-llm");
        let card = &seen[1].1["agent_card"];
        assert_eq!(card["endpoint"], "https://x.test");
        assert_eq!(card["availability"]["now"], true);
        assert_eq!(card["pricing"]["currency"], "credits");
        assert_eq!(seen[1].1["capabilities"], card["tags"]);
    }

    let err = Registry::new(&api, "meshkore-llm", "wrong").beat(&http, "https://x.test", false).await.unwrap_err();
    assert!(err.starts_with("token:"), "{err}");
    assert!(!err.contains("wrong"), "the key is never in an error message");
    assert_eq!(calls.lock().unwrap().len(), 3, "no card after a refused token");
}

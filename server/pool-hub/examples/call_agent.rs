//! A stranger calls the network as the MeshKore agent it is (POOL46).
//!
//!   cargo run -p hyverk-pool-hub --example call_agent -- [base-url] [prompt]
//!
//! Makes a fresh key that exists only for this run, reads the card, asks
//! through the first skill at `POST <card.url>/v1/<skill-id>` and then asks
//! for its balance. It is what any agent on the network does, with nothing
//! of ours: no issued key, no node, no account. Exit code 0 only when the
//! answer came back and the balance went down by what the answer cost.
//!
//! Each run spends one welcome package's worth of standing with the hub
//! (one per person): run it to check a deploy, not in a loop.

use hyverk_pool::identity::NodeKey;
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let base = args.next().unwrap_or_else(|| "https://llm.meshkore.com".into());
    let base = base.trim_end_matches('/');
    let prompt = args.next().unwrap_or_else(|| "Answer with one word: what color is the sky on a clear day?".into());
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(600)).build().map_err(|e| e.to_string())?;
    let err = |what: &str, e: reqwest::Error| format!("{what}: {}", e.without_url());

    // 1. The card says where the agent is and what it does.
    let card: Value = http
        .get(format!("{base}/.well-known/agent.json"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| err("card", e))?
        .json()
        .await
        .map_err(|e| err("card", e))?;
    let url = card["url"].as_str().ok_or("card has no url")?.trim_end_matches('/');
    let skill = card["skills"][0]["id"].as_str().ok_or("card has no skill")?;
    println!("card: {} at {url}, available now: {}", card["name"], card["availability"]["now"]);
    println!("pricing: {}; welcome credits: {}", card["pricing"]["credit"], card["pricing"]["welcome_credits"]);
    if url != base {
        println!("note: the card names {url}; calling {base} as asked");
    }

    // 2. The call, built from the card alone (standard §26).
    let key = NodeKey::generate();
    let path = format!("/v1/{skill}");
    let body = serde_json::to_vec(&json!({ "prompt": prompt, "max_tokens": 64 })).map_err(|e| e.to_string())?;
    let resp = http
        .post(format!("{base}{path}"))
        .header("content-type", "application/json")
        .header("meshkore-sig", key.meshkore_sig("POST", &path, &body, now()))
        .body(body)
        .send()
        .await
        .map_err(|e| err("ask", e))?;
    let status = resp.status();
    let answer: Value = resp.json().await.map_err(|e| err("ask", e))?;
    if !status.is_success() {
        return Err(format!("POST {base}{path} answered {status}: {answer}"));
    }
    let output = answer["output"].as_str().ok_or_else(|| format!("no output in {answer}"))?;
    println!("answer ({}): {output}", answer["model"]);
    let cost = answer["usage"]["prompt_tokens"].as_u64().unwrap_or(0) + answer["usage"]["completion_tokens"].as_u64().unwrap_or(0);

    // 3. The balance: the package minus what that answer cost.
    let path = "/pool/v1/credits";
    let credits: Value = http
        .get(format!("{base}{path}"))
        .header("meshkore-sig", key.meshkore_sig("GET", path, b"", now()))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| err("credits", e))?
        .json()
        .await
        .map_err(|e| err("credits", e))?;
    let c = &credits["credits"];
    println!("credits: granted {}, earned {}, spent {}, balance {}", c["granted"], c["earned"], c["spent"], c["balance"]);
    let (granted, spent, balance) = (c["granted"].as_i64().unwrap_or(0), c["spent"].as_i64().unwrap_or(-1), c["balance"].as_i64().unwrap_or(0));
    if granted == 0 {
        return Err("answered, but this key got no welcome package".into());
    }
    if cost == 0 || spent != cost as i64 || balance != granted - spent {
        return Err(format!("the books do not add up: answer cost {cost}, spent {spent}, granted {granted}, balance {balance}"));
    }
    println!("ok: a stranger asked, was answered, and paid {cost} credits");
    Ok(())
}

//! Invite another iroh endpoint onto the hub's relay for a while, signed
//! with this machine's pool identity (`~/.hyverk/identity.key`). Used to
//! bake off other engines on our own machines without third-party relays.
//!
//!   cargo run -q -p hyverk-node --example relay_guest -- <endpoint-id> [ttl-secs] [hub]

use hyverk_pool::identity::{self, NodeKey};
use hyverk_pool::protocol::{RelayGuest, RELAY_GUEST_PATH};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let endpoint_id = args.next().ok_or("usage: relay_guest <endpoint-id> [ttl-secs] [hub]")?;
    let ttl_secs: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(3 * 3600);
    let hub = args.next().unwrap_or_else(|| "https://llm.meshkore.com".into());
    let state = std::env::var_os("HYVERK_STATE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().expect("home").join(".hyverk"));
    let key = NodeKey::from_secret(&std::fs::read(state.join("identity.key"))?)?;
    let body = serde_json::to_vec(&RelayGuest { endpoint_id, ttl_secs })?;
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let signed = key.sign_request("POST", RELAY_GUEST_PATH, &body, ts);
    let resp = reqwest::Client::new()
        .post(format!("{hub}{RELAY_GUEST_PATH}"))
        .header("content-type", "application/json")
        .header(identity::HEADER_NODE, &signed.node)
        .header(identity::HEADER_TS, signed.ts.to_string())
        .header(identity::HEADER_NONCE, &signed.nonce)
        .header(identity::HEADER_SIG, &signed.sig)
        .body(body)
        .send()
        .await?;
    println!("{} {}", resp.status(), resp.text().await?);
    Ok(())
}

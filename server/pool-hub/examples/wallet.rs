//! Make and use a credits wallet (POOL47).
//!
//!   cargo run -p hyverk-pool-hub --example wallet -- new <secret-file>
//!   cargo run -p hyverk-pool-hub --example wallet -- id <secret-file>
//!   cargo run -p hyverk-pool-hub --example wallet -- balance <secret-file> [hub]
//!   cargo run -p hyverk-pool-hub --example wallet -- merge <secret-file> <to-wallet-id> [hub]
//!
//! A wallet is an Ed25519 key pair. `new` writes the SECRET to the file you
//! name (mode 0600, refusing to overwrite) and prints only the public id,
//! `mkw_...`, which is what daemons and the hub's key file take.
//!
//! The secret file belongs in the cluster's credentials folder. Never in a
//! service's environment, a secret store of a host, or a machine that
//! lends: nothing that runs needs it. It is used by a person, here, to
//! look at the balance or to merge the wallet into another.

use hyverk_pool::identity::NodeKey;
use hyverk_pool_hub::credits::{parse_wallet, WALLET_PREFIX, WALLET_SECRET_PREFIX};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn load(path: &str) -> Result<NodeKey, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let hex_part = text.trim().strip_prefix(WALLET_SECRET_PREFIX).ok_or("not a wallet secret file")?;
    let bytes = hex::decode(hex_part).map_err(|_| "not a wallet secret file")?;
    NodeKey::from_secret(&bytes).map_err(|e| e.to_string())
}

fn create(path: &str) -> Result<NodeKey, String> {
    use std::io::Write;
    let key = NodeKey::generate();
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).map_err(|e| format!("{path}: {e} (an existing wallet is never overwritten)"))?;
    writeln!(f, "{WALLET_SECRET_PREFIX}{}", hex::encode(key.secret_bytes())).map_err(|e| e.to_string())?;
    Ok(key)
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let hub = |i: usize| arg(i).unwrap_or("https://llm.meshkore.com").trim_end_matches('/').to_string();
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build().map_err(|e| e.to_string())?;
    match (arg(0), arg(1)) {
        (Some("new"), Some(path)) => {
            let key = create(path)?;
            println!("{WALLET_PREFIX}{}", key.node_id());
            eprintln!("secret written to {path} (not shown). Keep it in the credentials folder only.");
        }
        (Some("id"), Some(path)) => println!("{WALLET_PREFIX}{}", load(path)?.node_id()),
        (Some("balance"), Some(path)) => {
            let key = load(path)?;
            let p = "/pool/v1/credits";
            let r = http
                .get(format!("{}{p}", hub(2)))
                .header("meshkore-sig", key.meshkore_sig("GET", p, b"", now()))
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            println!("{} {}", r.status(), r.text().await.unwrap_or_default());
        }
        (Some("merge"), Some(path)) => {
            let key = load(path)?;
            let to = arg(2).and_then(parse_wallet).ok_or("merge needs the destination wallet id (mkw_...)")?;
            let p = "/pool/v1/credits/merge";
            let body = format!("{{\"to\":\"{WALLET_PREFIX}{to}\"}}").into_bytes();
            let r = http
                .post(format!("{}{p}", hub(3)))
                .header("content-type", "application/json")
                .header("meshkore-sig", key.meshkore_sig("POST", p, &body, now()))
                .body(body)
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            println!("{} {}", r.status(), r.text().await.unwrap_or_default());
        }
        _ => return Err("usage: wallet new|id|balance|merge <secret-file> [...]; see the top of examples/wallet.rs".into()),
    }
    Ok(())
}

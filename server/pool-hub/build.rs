//! Picks the trust lists compiled into the hub. `api-keys.txt` and
//! `trusted-nodes.txt` are deployment data kept out of the public repo
//! (gitignored); a public clone builds with the `.example.txt` files beside
//! them, which trust no node and accept no key.
use std::path::Path;

fn pick(env: &str, real: &str, example: &str) {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let real_path = Path::new(&dir).join(real);
    let chosen = if real_path.exists() { real_path } else { Path::new(&dir).join(example) };
    if !chosen.ends_with(real) {
        println!("cargo:warning=hyverk-pool-hub: no {real}, building with {example} (no trusted nodes / keys)");
    }
    println!("cargo:rerun-if-changed={real}");
    println!("cargo:rerun-if-changed={example}");
    println!("cargo:rustc-env={env}={}", chosen.display());
}

fn main() {
    pick("HYVERK_API_KEYS_SRC", "api-keys.txt", "api-keys.example.txt");
    pick("HYVERK_TRUSTED_NODES_SRC", "trusted-nodes.txt", "trusted-nodes.example.txt");
}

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

/// SEO80 · `/i18n.js`: `site/i18n/core.js` (the `T()` lookup) followed by
/// every page dictionary in `site/i18n/*.js`, so a new dictionary needs no
/// code change.
fn i18n_bundle() {
    let dir = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("site/i18n");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("site/i18n")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "js") && !p.ends_with("core.js"))
        .collect();
    files.sort();
    let mut out = std::fs::read_to_string(dir.join("core.js")).expect("site/i18n/core.js");
    for f in files {
        println!("cargo:rerun-if-changed={}", f.display());
        out.push('\n');
        out.push_str(&std::fs::read_to_string(&f).unwrap());
    }
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("i18n.js");
    std::fs::write(dest, out).unwrap();
}

fn main() {
    pick("HYVERK_API_KEYS_SRC", "api-keys.txt", "api-keys.example.txt");
    pick("HYVERK_TRUSTED_NODES_SRC", "trusted-nodes.txt", "trusted-nodes.example.txt");
    i18n_bundle();
}

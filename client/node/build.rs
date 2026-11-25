use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8(out.stdout).ok()).flatten().map(|s| s.trim().to_string())
}

/// The product version in `client/tray/src-tauri/tauri.conf.json`: what the
/// app and the packages ship as.
fn product_version() -> Option<String> {
    let text = std::fs::read_to_string("../tray/src-tauri/tauri.conf.json").ok()?;
    let at = text.find("\"version\"")?;
    let rest = &text[at + "\"version\"".len()..];
    let start = rest.find('"')? + 1;
    let end = start + rest[start..].find('"')?;
    Some(rest[start..end].to_string()).filter(|v| !v.is_empty() && v.len() <= 16)
}

/// What the node reports as its version (hello, `/status`, `version`):
/// `HYVERK_VERSION` when the packaging scripts set it (exactly the shipped
/// version); otherwise a source build reports the product version it was
/// built from plus the commit, e.g. `0.1.21+8cc553c` (`.dirty` with local
/// changes), so the hub shows what each machine really runs. It used to
/// report the crate's own `0.1.0`.
fn build_version(hash: Option<&str>, dirty: bool) -> String {
    if let Some(v) = std::env::var("HYVERK_VERSION").ok().filter(|v| !v.is_empty()) {
        return v;
    }
    let base = product_version().unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap_or_default());
    match hash {
        Some(h) => format!("{base}+{h}{}", if dirty { ".dirty" } else { "" }),
        None => base,
    }
}

fn main() {
    // Embed git short hash so the dashboard can verify every node runs the same commit.
    // Falls back to "unknown" in environments without git (CI containers, etc.).
    let hash = git(&["rev-parse", "--short=7", "HEAD"]).filter(|s| !s.is_empty());
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    println!("cargo:rustc-env=GIT_HASH={}", hash.as_deref().unwrap_or("unknown"));
    let version: String = build_version(hash.as_deref(), dirty).chars().filter(|c| c.is_ascii_graphic()).take(32).collect();
    println!("cargo:rustc-env=HYVERK_BUILD_VERSION={version}");
    println!("cargo:rerun-if-env-changed=HYVERK_VERSION");
    // Source self-update (POOL44): where this checkout is, the triple it was
    // built for, and whether a packaging script built it (then never).
    if let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") {
        if let Ok(root) = std::path::Path::new(&dir).join("../..").canonicalize() {
            println!("cargo:rustc-env=HYVERK_SOURCE_ROOT={}", root.display());
        }
    }
    if let Ok(t) = std::env::var("TARGET") {
        println!("cargo:rustc-env=HYVERK_BUILD_TARGET={t}");
    }
    if std::env::var("HYVERK_PACKAGED").is_ok_and(|v| !v.is_empty()) {
        println!("cargo:rustc-env=HYVERK_PACKAGED=1");
    }
    println!("cargo:rerun-if-env-changed=HYVERK_PACKAGED");
    println!("cargo:rerun-if-changed=../tray/src-tauri/tauri.conf.json");
    // Re-run whenever HEAD changes (new commit / checkout)
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs");
}

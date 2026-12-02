//! `hyverk-node ctl` and `hyverk-node release`: what an agent (or a release
//! script) runs instead of clicking.
//!
//! `ctl` talks to the node's local API on 127.0.0.1, so it works the same
//! for a headless node and for the desktop app's node. `release` builds,
//! signs and checks the signed manifest the install scripts and the
//! self-update read ([`hyverk_pool::release`]).

use hyverk_pool::release;
use std::path::{Path, PathBuf};

pub const CTL_USAGE: &str = "\
Usage: hyverk-node ctl [--api-port PORT] COMMAND

Drive the running node through its local API (127.0.0.1:17080).

Commands:
  status             The node's state as JSON: lending, engine role and state,
                     pool, update, logs
  lend on|off        Lend or stop lending (saved)
  share F            Share of GPU memory to lend, 0.1 to 0.9 (saved)
  ram F              Share of free RAM to lend next to the GPU, 0 to 0.9
  battery on|off     Pause lending on battery (saved)
  update             Check for an update now (headless installs)
  wallet ID          Earn into this wallet from now on (mkw_…, saved)
  logs               Where the logs are
  wait [SECS]        Wait until the node is connected to the hub (default 120)";

pub const RELEASE_USAGE: &str = "\
Usage: hyverk-node release COMMAND

  keygen SECRET_FILE             New release key: writes the secret (hex) to
                                 SECRET_FILE, prints the public half
  manifest VERSION DIR           Write DIR/manifest.json for the artifacts in DIR
                                 (hyverk-node-VERSION-<platform>.tar.gz and
                                 MeshKore-LLM_VERSION_aarch64.dmg)
  sign SECRET_FILE MANIFEST      Write MANIFEST.sig
  verify MANIFEST [SIG] [--key HEX]
                                 Check a manifest against the built-in release
                                 key (or HEX)";

pub async fn ctl(args: Vec<String>) -> Result<(), String> {
    let mut port = 17080u16;
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--api-port" => port = it.next().and_then(|p| p.parse().ok()).ok_or("--api-port needs a port")?,
            "-h" | "--help" => {
                println!("{CTL_USAGE}");
                return Ok(());
            }
            _ => rest.push(a),
        }
    }
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
    let get = |path: &str| {
        let (http, url) = (http.clone(), format!("{base}{path}"));
        async move { http.get(&url).send().await.map_err(|e| unreachable(&url, e))?.json::<serde_json::Value>().await.map_err(|e| e.to_string()) }
    };
    let post = |path: &str, body: serde_json::Value| {
        let (http, url) = (http.clone(), format!("{base}{path}"));
        async move {
            let r = http.post(&url).json(&body).send().await.map_err(|e| unreachable(&url, e))?;
            let ok = r.status().is_success();
            let v = r.json::<serde_json::Value>().await.map_err(|e| e.to_string())?;
            if ok {
                Ok(v)
            } else {
                Err(v.to_string())
            }
        }
    };
    let on_off = |v: Option<&String>| match v.map(String::as_str) {
        Some("on" | "true" | "yes" | "1") => Ok(true),
        Some("off" | "false" | "no" | "0") => Ok(false),
        _ => Err("expected on or off".to_string()),
    };
    let fraction = |v: Option<&String>| v.and_then(|f| f.parse::<f32>().ok()).ok_or("expected a number such as 0.5".to_string());
    let out = match rest.first().map(String::as_str) {
        Some("status") | None => get("/status").await?,
        Some("lend") => post("/control/settings", serde_json::json!({ "lending": on_off(rest.get(1))? })).await?,
        Some("share") => post("/control/settings", serde_json::json!({ "memory_fraction": fraction(rest.get(1))? })).await?,
        Some("ram") => post("/control/settings", serde_json::json!({ "ram_fraction": fraction(rest.get(1))? })).await?,
        Some("battery") => post("/control/settings", serde_json::json!({ "pause_on_battery": on_off(rest.get(1))? })).await?,
        Some("update") => post("/control/update", serde_json::json!({})).await?,
        Some("wallet") => {
            let w = rest.get(1).ok_or("wallet needs an id: mkw_ and 64 hex")?;
            post("/control/wallet", serde_json::json!({ "wallet": w })).await?
        }
        Some("logs") => get("/status").await?.get("logs").cloned().unwrap_or_default(),
        Some("wait") => {
            let secs: u64 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(120);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            loop {
                if let Ok(s) = get("/status").await {
                    if s.pointer("/engine/connected").and_then(|c| c.as_bool()) == Some(true) {
                        break s;
                    }
                }
                if std::time::Instant::now() >= until {
                    return Err(format!("the node did not reach the hub in {secs} s"));
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
        Some(other) => return Err(format!("unknown command {other}\n\n{CTL_USAGE}")),
    };
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    Ok(())
}

fn unreachable(url: &str, e: reqwest::Error) -> String {
    format!("{url}: {e} (is the node running? see `hyverk-node ctl --help`)")
}

fn read_secret(path: &Path) -> Result<[u8; 32], String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    hex::decode(text.trim()).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| format!("{}: not a 32-byte hex secret", path.display()))
}

/// The manifest for the artifacts in `dir`, as `release manifest` writes it.
pub fn build_manifest(version: &str, dir: &Path, pub_date: &str) -> Result<release::Manifest, String> {
    if release::parse_version(version).is_none() {
        return Err(format!("bad version {version:?}"));
    }
    let mut artifacts = std::collections::BTreeMap::new();
    let prefix = format!("hyverk-node-{version}-");
    let dmg = format!("MeshKore-LLM_{version}_aarch64.dmg");
    // The Windows app (NSIS setup with the tray menu, POOL58).
    let setup = format!("MeshKore-LLM_{version}_x64-setup.exe");
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let platform = if let Some(p) = name.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".tar.gz")) {
            p.to_string()
        } else if name == dmg {
            "macos-arm64-app".to_string()
        } else if name == setup {
            "windows-x86_64-app".to_string()
        } else {
            continue;
        };
        let bytes = std::fs::read(e.path()).map_err(|e| e.to_string())?;
        artifacts.insert(
            platform,
            release::Artifact {
                url: format!("{}node/{name}", release::MIRROR_PREFIX),
                sha256: release::sha256_hex(&bytes),
                bytes: bytes.len() as u64,
            },
        );
    }
    if artifacts.is_empty() {
        return Err(format!("no artifacts for {version} in {}", dir.display()));
    }
    // The commit the release was built from, for source builds (POOL44).
    let source = std::env::var("HYVERK_SOURCE_COMMIT").ok().filter(|c| !c.is_empty()).map(|commit| release::Source { commit });
    Ok(release::Manifest {
        version: version.into(),
        pub_date: pub_date.into(),
        notes: format!("hyverk-node {version}"),
        artifacts,
        source,
    })
}

pub fn release_cmd(args: Vec<String>) -> Result<(), String> {
    let arg = |i: usize| args.get(i).cloned().ok_or_else(|| RELEASE_USAGE.to_string());
    match args.first().map(String::as_str) {
        Some("keygen") => {
            let path = PathBuf::from(arg(1)?);
            if path.exists() {
                return Err(format!("{} exists; refusing to overwrite a release key", path.display()));
            }
            let secret = hyverk_pool::identity::NodeKey::generate().secret_bytes();
            write_private(&path, &hex::encode(secret)).map_err(|e| e.to_string())?;
            println!("{}", release::public_hex(&secret));
            Ok(())
        }
        Some("manifest") => {
            let (version, dir) = (arg(1)?, PathBuf::from(arg(2)?));
            let date = std::env::var("RELEASE_DATE").unwrap_or_default();
            let m = build_manifest(&version, &dir, &date)?;
            let out = dir.join("manifest.json");
            std::fs::write(&out, serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            println!("{}", out.display());
            Ok(())
        }
        Some("sign") => {
            let secret = read_secret(Path::new(&arg(1)?))?;
            let manifest = PathBuf::from(arg(2)?);
            let body = std::fs::read(&manifest).map_err(|e| e.to_string())?;
            let sig = release::sign(&secret, &body);
            // Sign with the key this build trusts, or say so.
            let public = release::public_hex(&secret);
            if release::RELEASE_KEY_HEX != public {
                eprintln!("warning: this key ({public}) is not the release key built into this node ({})", release::RELEASE_KEY_HEX);
            }
            release::verify_manifest(&body, &sig, &public).map_err(|e| e.to_string())?;
            let out = PathBuf::from(format!("{}.sig", manifest.display()));
            std::fs::write(&out, format!("{sig}\n")).map_err(|e| e.to_string())?;
            println!("{}", out.display());
            Ok(())
        }
        Some("shards") => {
            // POOL71: `release shards <key> <file.gguf>...` writes and signs
            // `<file>.shards.json` next to each file, for the mirror.
            let secret = read_secret(Path::new(&arg(1)?))?;
            let public = release::public_hex(&secret);
            if release::RELEASE_KEY_HEX != public {
                return Err(format!("this key ({public}) is not the release key built into this node"));
            }
            for f in &args[2..] {
                let path = PathBuf::from(f);
                let name = path.file_name().and_then(|n| n.to_str()).ok_or("bad file name")?.to_string();
                let idx = super::seed::build_shard_index(&path, &name).map_err(|e| format!("{f}: {e}"))?;
                let body = serde_json::to_vec(&idx).map_err(|e| e.to_string())?;
                let sig = release::sign(&secret, &body);
                release::verify_bytes(&body, &sig, &public).map_err(|e| e.to_string())?;
                let out = PathBuf::from(format!("{f}.shards.json"));
                std::fs::write(&out, &body).map_err(|e| e.to_string())?;
                std::fs::write(format!("{f}.shards.json.sig"), format!("{sig}\n")).map_err(|e| e.to_string())?;
                println!("{} ({} tensors)", out.display(), idx.tensors.len());
            }
            Ok(())
        }
        Some("verify") => {
            let manifest = PathBuf::from(arg(1)?);
            let mut sig_path = PathBuf::from(format!("{}.sig", manifest.display()));
            let mut key = release::RELEASE_KEY_HEX.to_string();
            let mut i = 2;
            while let Some(a) = args.get(i) {
                if a == "--key" {
                    key = arg(i + 1)?;
                    i += 2;
                } else {
                    sig_path = PathBuf::from(a);
                    i += 1;
                }
            }
            let body = std::fs::read(&manifest).map_err(|e| e.to_string())?;
            let sig = std::fs::read_to_string(&sig_path).map_err(|e| format!("{}: {e}", sig_path.display()))?;
            let m = release::verify_manifest(&body, &sig, &key).map_err(|e| e.to_string())?;
            println!("ok {} ({} artifacts)", m.version, m.artifacts.len());
            Ok(())
        }
        _ => Err(RELEASE_USAGE.into()),
    }
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(text.as_bytes())?;
        f.write_all(b"\n")
    }
    #[cfg(not(unix))]
    std::fs::write(path, format!("{text}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// keygen → manifest → sign → verify, end to end on disk. Negative
    /// control: a manifest edited after signing does not verify.
    #[test]
    fn release_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let key = d.path().join("release.key");
        release_cmd(vec!["keygen".into(), key.display().to_string()]).unwrap();
        assert!(release_cmd(vec!["keygen".into(), key.display().to_string()]).is_err(), "never overwrites a key");
        let public = release::public_hex(&read_secret(&key).unwrap());

        std::fs::write(d.path().join("hyverk-node-0.1.22-linux-x86_64-vulkan.tar.gz"), b"tar").unwrap();
        std::fs::write(d.path().join("MeshKore-LLM_0.1.22_aarch64.dmg"), b"dmg").unwrap();
        std::fs::write(d.path().join("MeshKore-LLM_0.1.22_x64-setup.exe"), b"exe").unwrap();
        std::fs::write(d.path().join("MeshKore-LLM_0.1.21_x64-setup.exe"), b"old").unwrap();
        std::fs::write(d.path().join("hyverk-node-0.1.21-linux-x86_64-cpu.tar.gz"), b"old").unwrap();
        release_cmd(vec!["manifest".into(), "0.1.22".into(), d.path().display().to_string()]).unwrap();
        let mpath = d.path().join("manifest.json");
        let m: release::Manifest = serde_json::from_slice(&std::fs::read(&mpath).unwrap()).unwrap();
        assert_eq!(m.artifacts.keys().collect::<Vec<_>>(), ["linux-x86_64-vulkan", "macos-arm64-app", "windows-x86_64-app"]);
        assert_eq!(m.artifacts["linux-x86_64-vulkan"].sha256, release::sha256_hex(b"tar"));

        release_cmd(vec!["sign".into(), key.display().to_string(), mpath.display().to_string()]).unwrap();
        let verify = || release_cmd(vec!["verify".into(), mpath.display().to_string(), "--key".into(), public.clone()]);
        verify().unwrap();
        let mut body = std::fs::read(&mpath).unwrap();
        body.extend_from_slice(b" ");
        std::fs::write(&mpath, body).unwrap();
        assert!(verify().is_err(), "edited after signing");
    }
}

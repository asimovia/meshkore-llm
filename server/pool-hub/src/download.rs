//! Stable download links: `/download/macos`, `/download/linux` and
//! `/download/windows` answer 302 to the current release's file, read from
//! the signed node manifest on data.meshkore.com. Pages link here instead of
//! a versioned file name, so no link goes stale at a release.
//!
//! Only a manifest whose signature verifies against the release key built
//! into this hub is used, and only a URL under the mirror is ever sent. While
//! no verified manifest names a build for the system, the answer is 404 with
//! the join page, never a guess.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::Path;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use hyverk_pool::release::{self, Manifest};

/// How long a fetched manifest is trusted before it is read again.
const FRESH_FOR: Duration = Duration::from_secs(300);

/// Systems with a stable link, and the manifest entries each tries, in order.
pub fn artifact_keys(os: &str) -> Option<&'static [&'static str]> {
    Some(match os {
        // The desktop app (signed, notarized dmg).
        "macos" => &["macos-arm64-app"],
        // Headless packages: Vulkan runs on NVIDIA, AMD and Intel; CPU last.
        "linux" => &["linux-x86_64-vulkan", "linux-x86_64-cpu"],
        // The desktop app (setup with the tray menu) first, then headless.
        "windows" => &["windows-x86_64-app", "windows-x86_64-vulkan", "windows-x86_64-cpu"],
        _ => return None,
    })
}

/// The URL to send for `os`, from a verified manifest. `None` when the
/// release has no such build or names a file off the mirror.
pub fn pick_url(m: &Manifest, os: &str) -> Option<String> {
    artifact_keys(os)?
        .iter()
        .filter_map(|k| m.artifacts.get(*k))
        .map(|a| a.url.clone())
        .find(|u| u.starts_with(release::MIRROR_PREFIX) && !u.contains(".."))
}

static CACHE: Mutex<Option<(Instant, Manifest)>> = Mutex::new(None);

async fn manifest() -> Option<Manifest> {
    if let Some((at, m)) = CACHE.lock().unwrap().as_ref() {
        if at.elapsed() < FRESH_FOR {
            return Some(m.clone());
        }
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).user_agent(crate::agent::USER_AGENT).build().ok()?;
    let get = |url: &'static str| {
        let http = http.clone();
        async move { http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok() }
    };
    let body = get(release::MANIFEST_URL).await;
    let sig = get(release::SIGNATURE_URL).await;
    let fresh = match (body, sig) {
        (Some(b), Some(s)) => release::verify_manifest(&b, String::from_utf8_lossy(&s).trim(), release::RELEASE_KEY_HEX).ok(),
        _ => None,
    };
    let mut cache = CACHE.lock().unwrap();
    match fresh {
        Some(m) => {
            *cache = Some((Instant::now(), m.clone()));
            Some(m)
        }
        // The mirror is unreachable or the manifest does not verify: keep
        // serving the last verified one rather than nothing.
        None => cache.as_ref().map(|(_, m)| m.clone()),
    }
}

/// The artifact behind `os`'s stable link, from a verified manifest.
pub fn pick(m: &Manifest, os: &str) -> Option<(&'static str, release::Artifact)> {
    artifact_keys(os)?
        .iter()
        .filter_map(|k| m.artifacts.get(*k).map(|a| (*k, a.clone())))
        .find(|(_, a)| a.url.starts_with(release::MIRROR_PREFIX) && !a.url.contains(".."))
}

/// `GET /pool/v1/downloads`: what the join page offers per system, with
/// version, size and sha256 from the signed manifest (null: no build yet).
pub async fn downloads() -> Response {
    let m = manifest().await;
    let entry = |os: &str| {
        m.as_ref().and_then(|m| pick(m, os)).map(|(kind, a)| {
            serde_json::json!({
                "link": format!("/download/{os}"),
                "url": a.url,
                "file": a.url.rsplit('/').next().unwrap_or_default(),
                "kind": kind,
                "sha256": a.sha256,
                "bytes": a.bytes,
            })
        })
    };
    let body = serde_json::json!({
        "version": m.as_ref().map(|m| m.version.clone()),
        "macos": entry("macos"),
        "windows": entry("windows"),
        "linux": entry("linux"),
        // Official stores: none yet (POOL54). Filled in when the listings are live.
        "stores": { "mac_app_store": null, "microsoft_store": null },
    });
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
}

/// `GET /download/{os}`.
pub async fn download(Path(os): Path<String>) -> Response {
    if artifact_keys(&os).is_none() {
        return (StatusCode::NOT_FOUND, "unknown system: use /download/macos, /download/linux or /download/windows\n").into_response();
    }
    match manifest().await.as_ref().and_then(|m| pick_url(m, &os)) {
        Some(url) => (StatusCode::FOUND, [(header::LOCATION, url), (header::CACHE_CONTROL, "no-store".into())]).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            format!("no {os} build in the current release yet; see https://llm.meshkore.com/docs/join.md\n"),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyverk_pool::release::Artifact;

    fn manifest(entries: &[(&str, &str)]) -> Manifest {
        Manifest {
            version: "0.1.33".into(),
            pub_date: String::new(),
            notes: String::new(),
            artifacts: entries
                .iter()
                .map(|(k, u)| (k.to_string(), Artifact { url: u.to_string(), sha256: "00".into(), bytes: 1 }))
                .collect(),
            source: None,
        }
    }

    #[test]
    fn each_system_gets_its_own_build() {
        let m = manifest(&[
            ("macos-arm64", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.33-macos-arm64.tar.gz"),
            ("macos-arm64-app", "https://data.meshkore.com/downloads/node/MeshKore-LLM_0.1.33_aarch64.dmg"),
            ("linux-x86_64-cpu", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.33-linux-x86_64-cpu.tar.gz"),
            ("linux-x86_64-vulkan", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.33-linux-x86_64-vulkan.tar.gz"),
            ("windows-x86_64-vulkan", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.33-windows-x86_64-vulkan.tar.gz"),
        ]);
        assert!(pick_url(&m, "macos").unwrap().ends_with("MeshKore-LLM_0.1.33_aarch64.dmg"));
        assert!(pick_url(&m, "linux").unwrap().ends_with("linux-x86_64-vulkan.tar.gz"));
        assert!(pick_url(&m, "windows").unwrap().ends_with("windows-x86_64-vulkan.tar.gz"), "headless while there is no app");
        assert_eq!(pick_url(&m, "beos"), None);
        let with_app = manifest(&[
            ("windows-x86_64-vulkan", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.35-windows-x86_64-vulkan.tar.gz"),
            ("windows-x86_64-app", "https://data.meshkore.com/downloads/node/MeshKore-LLM_0.1.35_x64-setup.exe"),
        ]);
        assert!(pick_url(&with_app, "windows").unwrap().ends_with("x64-setup.exe"), "the app with its menu first");
    }

    #[test]
    fn a_missing_build_is_none_not_another_system() {
        // Negative control: a macOS-only release (0.1.24-0.1.32) has no
        // Linux or Windows link, and the macOS one is the app, not the
        // headless package.
        let m = manifest(&[("macos-arm64", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.32-macos-arm64.tar.gz")]);
        assert_eq!(pick_url(&m, "macos"), None);
        assert_eq!(pick_url(&m, "linux"), None);
        assert_eq!(pick_url(&m, "windows"), None);
    }

    #[test]
    fn a_url_off_the_mirror_is_never_sent() {
        let m = manifest(&[
            ("linux-x86_64-vulkan", "https://evil.example/hyverk-node.tar.gz"),
            ("linux-x86_64-cpu", "https://data.meshkore.com/downloads/../x"),
            ("macos-arm64-app", "http://data.meshkore.com/downloads/node/a.dmg"),
        ]);
        assert_eq!(pick_url(&m, "linux"), None);
        assert_eq!(pick_url(&m, "macos"), None);
    }

    #[test]
    fn the_cpu_build_stands_in_when_there_is_no_vulkan_one() {
        let m = manifest(&[("linux-x86_64-cpu", "https://data.meshkore.com/downloads/node/hyverk-node-0.1.33-linux-x86_64-cpu.tar.gz")]);
        assert!(pick_url(&m, "linux").unwrap().ends_with("linux-x86_64-cpu.tar.gz"));
    }
}

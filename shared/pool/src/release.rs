//! The signed release manifest (agentic join): which build of the node each
//! platform runs, where it is, and its SHA-256.
//!
//! `https://data.meshkore.com/downloads/node/manifest.json` plus
//! `manifest.json.sig`, the Ed25519 signature of the manifest's exact bytes
//! in hex, made with the release key. Its public half is
//! [`RELEASE_KEY_HEX`] (from `shared/pool/release-key.pub`), the same one the
//! install scripts and the docs carry. The node's self-update, the install
//! scripts and `hyverk-node release verify` all refuse a manifest that does
//! not verify, and any artifact URL outside our mirror.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Where releases live. Artifacts anywhere else are refused.
pub const MIRROR_PREFIX: &str = "https://data.meshkore.com/downloads/";
pub const MANIFEST_URL: &str = "https://data.meshkore.com/downloads/node/manifest.json";
pub const SIGNATURE_URL: &str = "https://data.meshkore.com/downloads/node/manifest.json.sig";

/// The release key's public half, 64 hex characters, or `UNSET` until the
/// operator generates it (`hyverk-node release keygen`).
pub const RELEASE_KEY_HEX: &str = trim_ascii(include_str!("../release-key.pub"));

pub const fn trim(s: &str) -> &str {
    trim_ascii(s)
}

const fn trim_ascii(s: &str) -> &str {
    let b = s.as_bytes();
    let (mut start, mut end) = (0, b.len());
    while start < end && b[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && b[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    match std::str::from_utf8(b.split_at(end).0.split_at(start).1) {
        Ok(t) => t,
        Err(_) => "",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Node version, `X.Y.Z`.
    pub version: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub notes: String,
    /// By platform key (see [`platform_key`]).
    pub artifacts: BTreeMap<String, Artifact>,
    /// The commit this release was built from, for nodes that build from
    /// source (POOL44). Covered by the signature like the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// Full 40-hex git commit id in our repository.
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub url: String,
    /// Lower-case hex SHA-256 of the file.
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ReleaseError {
    #[error("the release key is not set in this build")]
    KeyUnset,
    #[error("bad release key")]
    BadKey,
    #[error("bad signature encoding")]
    BadSignature,
    #[error("manifest signature does not verify")]
    Forged,
    #[error("manifest does not parse: {0}")]
    Parse(String),
    #[error("artifact {0} is not on our mirror")]
    OffMirror(String),
    #[error("artifact {0} has a malformed sha256")]
    BadDigest(String),
}

fn key(hex_key: &str) -> Result<VerifyingKey, ReleaseError> {
    if hex_key.is_empty() || hex_key.eq_ignore_ascii_case("unset") {
        return Err(ReleaseError::KeyUnset);
    }
    let bytes: [u8; 32] = hex::decode(hex_key).ok().and_then(|b| b.try_into().ok()).ok_or(ReleaseError::BadKey)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| ReleaseError::BadKey)
}

/// Check `sig_hex` over `bytes` with `key_hex` and parse the manifest.
pub fn verify_manifest(bytes: &[u8], sig_hex: &str, key_hex: &str) -> Result<Manifest, ReleaseError> {
    let key = key(key_hex)?;
    let sig: [u8; 64] =
        hex::decode(sig_hex.trim()).ok().and_then(|b| b.try_into().ok()).ok_or(ReleaseError::BadSignature)?;
    key.verify_strict(bytes, &Signature::from_bytes(&sig)).map_err(|_| ReleaseError::Forged)?;
    let m: Manifest = serde_json::from_slice(bytes).map_err(|e| ReleaseError::Parse(e.to_string()))?;
    if parse_version(&m.version).is_none() {
        return Err(ReleaseError::Parse(format!("version {:?}", m.version)));
    }
    if let Some(s) = &m.source {
        if s.commit.len() != 40 || !s.commit.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
            return Err(ReleaseError::Parse(format!("source commit {:?}", s.commit)));
        }
    }
    for (name, a) in &m.artifacts {
        if !a.url.starts_with(MIRROR_PREFIX) || a.url.contains("..") {
            return Err(ReleaseError::OffMirror(name.clone()));
        }
        if a.sha256.len() != 64 || !a.sha256.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
            return Err(ReleaseError::BadDigest(name.clone()));
        }
    }
    Ok(m)
}

/// Check `sig_hex` over any `bytes` with `key_hex` (a model's shard index,
/// POOL71).
pub fn verify_bytes(bytes: &[u8], sig_hex: &str, key_hex: &str) -> Result<(), ReleaseError> {
    let key = key(key_hex)?;
    let sig: [u8; 64] =
        hex::decode(sig_hex.trim()).ok().and_then(|b| b.try_into().ok()).ok_or(ReleaseError::BadSignature)?;
    key.verify_strict(bytes, &Signature::from_bytes(&sig)).map_err(|_| ReleaseError::Forged)
}

/// Sign `bytes` with a 32-byte secret; hex, as `manifest.json.sig` holds it.
pub fn sign(secret: &[u8; 32], bytes: &[u8]) -> String {
    hex::encode(SigningKey::from_bytes(secret).sign(bytes).to_bytes())
}

/// The public half of `secret`, hex.
pub fn public_hex(secret: &[u8; 32]) -> String {
    hex::encode(SigningKey::from_bytes(secret).verifying_key().to_bytes())
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// `X.Y.Z` (an optional `-suffix` is ignored) as numbers.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

/// `candidate` is a later release than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// The artifact names this machine can run, best first. `accel` is what the
/// installer found: `metal`, `cuda`, `vulkan` or `cpu`.
pub fn platform_keys(os: &str, arch: &str, accel: &str) -> Vec<String> {
    let arch = match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" | "x64" => "x86_64",
        other => other,
    };
    match os {
        "macos" | "darwin" => vec![format!("macos-{arch}")],
        "linux" | "windows" => {
            let order: &[&str] = match accel {
                "cuda" => &["cuda", "vulkan", "cpu"],
                "vulkan" => &["vulkan", "cpu"],
                _ => &["cpu"],
            };
            order.iter().map(|a| format!("{os}-{arch}-{a}")).collect()
        }
        _ => Vec::new(),
    }
}

/// The first of `keys` the manifest carries.
pub fn pick<'a>(m: &'a Manifest, keys: &[String]) -> Option<(&'a str, &'a Artifact)> {
    keys.iter().find_map(|k| m.artifacts.get_key_value(k.as_str()).map(|(k, a)| (k.as_str(), a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(url: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": "0.1.22",
            "pub_date": "2026-11-25T12:00:00Z",
            "artifacts": {
                "linux-x86_64-vulkan": { "url": url, "sha256": sha256_hex(b"tar"), "bytes": 3 }
            }
        }))
        .unwrap()
    }

    const SECRET: [u8; 32] = [7; 32];

    /// POOL44: the source commit travels under the signature; a malformed
    /// one is refused, and a manifest without one still verifies (older
    /// releases).
    #[test]
    fn the_source_commit_is_signed_and_checked() {
        let key = public_hex(&SECRET);
        let mut v: serde_json::Value = serde_json::from_slice(&manifest(
            "https://data.meshkore.com/downloads/node/hyverk-node-0.1.22-linux-x86_64-vulkan.tar.gz",
        ))
        .unwrap();
        v["source"] = serde_json::json!({ "commit": "a".repeat(40) });
        let body = serde_json::to_vec(&v).unwrap();
        let m = verify_manifest(&body, &sign(&SECRET, &body), &key).unwrap();
        assert_eq!(m.source.unwrap().commit, "a".repeat(40));
        v["source"] = serde_json::json!({ "commit": "main" });
        let body = serde_json::to_vec(&v).unwrap();
        assert!(matches!(verify_manifest(&body, &sign(&SECRET, &body), &key), Err(ReleaseError::Parse(_))));
    }

    /// A manifest signed with the release key verifies; any changed byte,
    /// another key, or an artifact off our mirror does not (negative controls).
    #[test]
    fn only_our_signed_manifest_verifies() {
        let key = public_hex(&SECRET);
        let body = manifest("https://data.meshkore.com/downloads/node/hyverk-node-0.1.22-linux-x86_64-vulkan.tar.gz");
        let sig = sign(&SECRET, &body);
        let m = verify_manifest(&body, &sig, &key).expect("verifies");
        assert_eq!(m.version, "0.1.22");

        let mut tampered = body.clone();
        let at = tampered.iter().position(|&b| b == b'2').unwrap();
        tampered[at] = b'3';
        assert_eq!(verify_manifest(&tampered, &sig, &key), Err(ReleaseError::Forged));
        assert_eq!(verify_manifest(&body, &sign(&[8; 32], &body), &key), Err(ReleaseError::Forged));
        assert_eq!(verify_manifest(&body, "zz", &key), Err(ReleaseError::BadSignature));
        assert_eq!(verify_manifest(&body, &sig, "UNSET"), Err(ReleaseError::KeyUnset));

        let off = manifest("https://evil.example/hyverk-node.tar.gz");
        assert_eq!(
            verify_manifest(&off, &sign(&SECRET, &off), &key),
            Err(ReleaseError::OffMirror("linux-x86_64-vulkan".into()))
        );
    }

    /// The vector the install scripts' own verifiers are tested against
    /// (scripts/test-install.sh): RFC 8032 test 2.
    #[test]
    fn rfc8032_vector() {
        let secret: [u8; 32] = hex::decode("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb").unwrap().try_into().unwrap();
        assert_eq!(public_hex(&secret), "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
        assert_eq!(
            sign(&secret, &[0x72]),
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        );
    }

    #[test]
    fn versions_and_platforms() {
        assert!(is_newer("0.1.22", "0.1.21"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert!(!is_newer("0.1.21", "0.1.21"));
        assert!(!is_newer("0.1.20", "0.1.21"));
        assert!(!is_newer("garbage", "0.1.21"));
        assert_eq!(parse_version("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(platform_keys("macos", "aarch64", "metal"), vec!["macos-arm64"]);
        assert_eq!(platform_keys("linux", "x86_64", "cuda"), vec!["linux-x86_64-cuda", "linux-x86_64-vulkan", "linux-x86_64-cpu"]);
        assert_eq!(platform_keys("windows", "x86_64", "vulkan"), vec!["windows-x86_64-vulkan", "windows-x86_64-cpu"]);
        let body = manifest("https://data.meshkore.com/downloads/node/x.tar.gz");
        let m: Manifest = serde_json::from_slice(&body).unwrap();
        assert_eq!(pick(&m, &platform_keys("linux", "x86_64", "cuda")).map(|(k, _)| k), Some("linux-x86_64-vulkan"));
        assert!(pick(&m, &platform_keys("linux", "x86_64", "cpu")).is_none());
    }
}

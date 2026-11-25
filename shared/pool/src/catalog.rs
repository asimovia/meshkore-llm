//! The models the pool can serve.
//!
//! The built-in catalog is `shared/pool/catalog.toml`, compiled into both the
//! coordinator and the node so they always agree on file names, sizes and
//! hashes. A coordinator can load a different file with `HYVERK_CATALOG`.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const BUILTIN: &str = include_str!("../catalog.toml");

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalog parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("catalog entry `{id}`: {reason}")]
    Invalid { id: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelFile {
    /// File name on disk. For split GGUF the first part is the one passed to
    /// the engine; llama.cpp finds the rest by name.
    pub name: String,
    pub bytes: u64,
    /// Lowercase hex sha256 of the file content.
    pub sha256: String,
    /// Download sources, tried in order.
    #[serde(default)]
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    /// Higher rank is served first when it fits.
    pub rank: u32,
    pub license: String,
    pub params_total_b: f32,
    pub params_active_b: f32,
    /// Context length per slot.
    pub context: u32,
    /// Concurrent request slots on the head.
    pub parallel: u32,
    pub overhead_pct: u32,
    /// Bytes llama.cpp keeps in the head's own memory, outside the layer
    /// split: the input layer (token embeddings and, for models that have
    /// one, the per-layer token embedding / n-gram table) always loads on
    /// the head's CPU. Placement reserves them on the head before it splits
    /// the layers. 0 when small enough for the overhead to cover.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub head_bytes: u64,
    pub files: Vec<ModelFile>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl ModelSpec {
    pub fn weights_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    /// Memory the whole pool needs to serve this model: the head's own
    /// part as it is, the layers plus `overhead_pct` for the KV cache and
    /// compute buffers that grow with them.
    pub fn footprint_bytes(&self) -> u64 {
        self.head_bytes + self.layer_footprint_bytes()
    }

    /// The part of [`Self::footprint_bytes`] the layer split spreads over
    /// the members.
    pub fn layer_footprint_bytes(&self) -> u64 {
        let w = self.weights_bytes().saturating_sub(self.head_bytes) as u128;
        (w * (100 + self.overhead_pct as u128) / 100) as u64
    }

    /// The file handed to the engine with `-m`.
    pub fn entry_file(&self) -> &ModelFile {
        &self.files[0]
    }
}

/// A model in several files is a split GGUF: llama.cpp is handed the first
/// and opens the others as `<prefix>-<i:05>-of-<n:05>.gguf` in the same
/// folder, so the names must follow that pattern, in order, with one prefix.
fn check_split_names(files: &[ModelFile]) -> Result<(), String> {
    if files.len() < 2 {
        return Ok(());
    }
    let n = files.len();
    let suffix = |i: usize| format!("-{i:05}-of-{n:05}.gguf");
    let prefix = files[0]
        .name
        .strip_suffix(&suffix(1))
        .ok_or_else(|| format!("split file {} must end in {}", files[0].name, suffix(1)))?;
    for (i, f) in files.iter().enumerate() {
        if f.name != format!("{prefix}{}", suffix(i + 1)) {
            return Err(format!("split file {} must be {prefix}{}", f.name, suffix(i + 1)));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    model: Vec<ModelSpec>,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    /// Sorted by rank, highest first.
    models: Vec<ModelSpec>,
}

/// Our mirror: every catalog file is served from here first.
pub const MIRROR: &str = "https://data.meshkore.com/models/";
/// The same bucket on its anonymous Cloudflare URL, for networks that block
/// meshkore.com.
pub const MIRROR_FALLBACK: &str = "https://pub-76f0605cccd4432aa5bbe39921fede4b.r2.dev/models/";

impl Catalog {
    /// Decision 2026-11-22 (R2 model mirror): every file of every model is
    /// served from our domain first, then our r2.dev URL, and only then
    /// upstream. Returns what breaks that rule.
    pub fn check_sources(&self) -> Result<(), String> {
        let mut bad = Vec::new();
        for m in self.ranked() {
            for f in &m.files {
                // Usually the object has the file's name; a file several
                // entries share byte for byte is stored once and they all
                // name that object (Qwen3.8-Flash-Next's fourth part).
                let object = f.urls.first().and_then(|u| u.strip_prefix(MIRROR)).filter(|o| {
                    !o.is_empty() && !o.contains('/') && !o.contains('?') && !o.contains('#')
                });
                let ok = object.is_some_and(|o| f.urls.len() >= 3 && f.urls[1] == format!("{MIRROR_FALLBACK}{o}"));
                if !ok {
                    let o = object.unwrap_or(&f.name);
                    bad.push(format!("{} / {}: sources must start with {MIRROR}{o} then {MIRROR_FALLBACK}{o}", m.id, f.name));
                }
            }
        }
        if bad.is_empty() { Ok(()) } else { Err(bad.join("; ")) }
    }

    pub fn builtin() -> Self {
        Self::parse(BUILTIN).expect("built-in catalog.toml is valid")
    }

    pub fn parse(src: &str) -> Result<Self, CatalogError> {
        let file: CatalogFile = toml::from_str(src)?;
        Self::from_models(file.model)
    }

    pub fn from_models(mut models: Vec<ModelSpec>) -> Result<Self, CatalogError> {
        let mut ids = HashSet::new();
        for m in &models {
            let invalid = |reason: &str| CatalogError::Invalid {
                id: m.id.clone(),
                reason: reason.to_string(),
            };
            if m.id.is_empty() || !m.id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
                return Err(invalid("id must be non-empty [A-Za-z0-9._-]"));
            }
            if !ids.insert(m.id.clone()) {
                return Err(invalid("duplicate id"));
            }
            if m.files.is_empty() {
                return Err(invalid("no files"));
            }
            if m.context == 0 || m.parallel == 0 {
                return Err(invalid("context and parallel must be positive"));
            }
            if m.head_bytes >= m.weights_bytes() {
                return Err(invalid("head_bytes must be less than the weights"));
            }
            if let Err(reason) = check_split_names(&m.files) {
                return Err(invalid(&reason));
            }
            for f in &m.files {
                if f.bytes == 0 {
                    return Err(invalid("file with zero bytes"));
                }
                if f.sha256.len() != 64 || !f.sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
                    return Err(invalid("sha256 must be 64 lowercase hex chars"));
                }
                if f.name.contains('/') || f.name.contains('\\') || f.name.starts_with('.') {
                    return Err(invalid("file name must be a plain name"));
                }
            }
        }
        models.sort_by(|a, b| b.rank.cmp(&a.rank).then_with(|| a.id.cmp(&b.id)));
        Ok(Self { models })
    }

    /// Models from most to least capable.
    pub fn ranked(&self) -> &[ModelSpec] {
        &self.models
    }

    pub fn get(&self, id: &str) -> Option<&ModelSpec> {
        self.models.iter().find(|m| m.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_parses_and_is_ranked() {
        let c = Catalog::builtin();
        let ranks: Vec<u32> = c.ranked().iter().map(|m| m.rank).collect();
        let mut sorted = ranks.clone();
        sorted.sort_by(|a, b| b.cmp(a));
        assert_eq!(ranks, sorted);
        // The floor since 2026-11-24: the 35B-A3B at Q6_K, above it the Q8.
        assert_eq!(c.ranked().last().map(|m| m.id.as_str()), Some("qwen3.6-35b-a3b-q6"));
        assert_eq!(c.ranked().first().map(|m| m.id.as_str()), Some("qwen3.8-flash-next-q3kxl"));
    }

    /// The three Qwen3.8-Flash-Next quants share their fourth file byte for
    /// byte, and point it at one mirror object.
    #[test]
    fn qwen38_quants_share_the_ngram_table() {
        let c = Catalog::builtin();
        let ids = ["qwen3.8-flash-next-q3kxl", "qwen3.8-flash-next-iq3xxs", "qwen3.8-flash-next-q2kxl"];
        let fourth: Vec<&ModelFile> = ids.iter().map(|id| &c.get(id).unwrap().files[3]).collect();
        for f in &fourth {
            assert_eq!(f.sha256, fourth[1].sha256);
            assert_eq!(f.bytes, 28_800_138_432);
            assert_eq!(f.urls[0], format!("{MIRROR}qwen3.8-flash-next-ud-iq3_xxs-00004-of-00004.gguf"));
            assert!(f.urls[2].starts_with("https://huggingface.co/unsloth/Qwen3.8-Flash-Next-GGUF/"));
        }
        assert!(fourth[0].name.starts_with("qwen3.8-flash-next-ud-q3_k_xl-"), "local name keeps the quant prefix");
        for id in ids {
            let m = c.get(id).unwrap();
            // The n-gram table (28.8 GB) and token_embd stay on the head.
            assert!(m.head_bytes > 29_000_000_000 && m.head_bytes < 29_400_000_000);
            assert_eq!(m.footprint_bytes(), m.head_bytes + (m.weights_bytes() - m.head_bytes) * 110 / 100);
        }
    }

    #[test]
    fn split_names_must_follow_llama_cpp() {
        let f = |name: &str| ModelFile { name: name.into(), bytes: 1, sha256: "a".repeat(64), urls: vec![] };
        let ok = [f("m-00001-of-00002.gguf"), f("m-00002-of-00002.gguf")];
        assert!(check_split_names(&ok).is_ok());
        assert!(check_split_names(&[f("single.gguf")]).is_ok());
        // Negative controls: out of order, a second prefix, a wrong count.
        assert!(check_split_names(&[f("m-00002-of-00002.gguf"), f("m-00001-of-00002.gguf")]).is_err());
        assert!(check_split_names(&[f("m-00001-of-00002.gguf"), f("n-00002-of-00002.gguf")]).is_err());
        assert!(check_split_names(&[f("m-00001-of-00003.gguf"), f("m-00002-of-00003.gguf")]).is_err());
        assert!(check_split_names(&[f("m.gguf"), f("m-00002-of-00002.gguf")]).is_err());
    }

    #[test]
    fn builtin_is_served_from_our_mirror_first() {
        Catalog::builtin().check_sources().unwrap();
    }

    #[test]
    fn upstream_first_fails_the_mirror_check() {
        // Negative control: the 35B entry as it shipped in 0.1.5 and 0.1.6,
        // upstream only, must be rejected.
        let mut c = Catalog::builtin();
        for m in c.models.iter_mut() {
            for f in m.files.iter_mut() {
                f.urls.retain(|u| !u.starts_with(MIRROR) && !u.starts_with(MIRROR_FALLBACK));
            }
        }
        assert!(c.check_sources().unwrap_err().contains("data.meshkore.com"));
        // Mirror present but not first is rejected too.
        let mut c = Catalog::builtin();
        c.models[0].files[0].urls.rotate_left(1);
        assert!(c.check_sources().is_err());
        // A shared object on the mirror but another one on r2.dev.
        let mut c = Catalog::builtin();
        let u = &mut c.models[0].files[3].urls[1];
        *u = u.replace("iq3_xxs", "q3_k_xl");
        assert!(c.check_sources().is_err());
    }

    #[test]
    fn footprint_adds_overhead() {
        let c = Catalog::builtin();
        let m = c.get("qwen3.6-35b-a3b-q8").unwrap();
        assert_eq!(m.footprint_bytes(), m.weights_bytes() * 115 / 100);
        // More than one 48 GB Mac lends at 90% (35 GiB), less than two do.
        assert!(m.footprint_bytes() > 35 * crate::GIB && m.footprint_bytes() < 58 * crate::GIB);
    }

    #[test]
    fn rejects_bad_hash_and_path_names() {
        let bad_hash = r#"
            [[model]]
            id = "x"
            name = "x"
            rank = 1
            license = "MIT"
            params_total_b = 1.0
            params_active_b = 1.0
            context = 1024
            parallel = 1
            overhead_pct = 10
            [[model.files]]
            name = "x.gguf"
            bytes = 10
            sha256 = "ABC"
        "#;
        assert!(Catalog::parse(bad_hash).is_err());

        let traversal = bad_hash
            .replace("\"ABC\"", &format!("\"{}\"", "a".repeat(64)))
            .replace("x.gguf", "../etc/passwd");
        assert!(Catalog::parse(&traversal).is_err());
    }
}

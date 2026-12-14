//! The models the pool can serve.
//!
//! The built-in catalog is `shared/pool/catalog.toml`, compiled into both the
//! coordinator and the node so they always agree on file names, sizes and
//! hashes. A coordinator can load a different file with `HYVERK_CATALOG`.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const BUILTIN: &str = include_str!("../catalog.toml");
const PENDING: &str = include_str!("../catalog-pending.toml");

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
    /// Bytes on the head's CPU that llama.cpp maps from the file instead of
    /// loading (Qwen3.8's 28.8 GB n-gram table): outside the layer split,
    /// and not reserved in memory, since only the rows each token touches
    /// are read (measured 2026-11-26: under 600 MB resident). They cost the
    /// head disk, which the model files already take.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub head_mapped_bytes: u64,
    /// The oldest llama.cpp build that loads this model (its architecture
    /// landed then, POOL15/POOL76): `12969` for Qwen4. 0: any build the
    /// pool runs. A copy is only planned on nodes whose engine is at least
    /// this build.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub min_engine_build: u32,
    /// Off the catalog (operator, 2026-12-14): an older generation once a
    /// newer open model of its class is served. Never planned, offered or
    /// downloaded; [`Catalog::get`] still names it, so a copy that runs it
    /// is recognised and replaced instead of read as unknown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discontinued: bool,
    pub files: Vec<ModelFile>,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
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
        let w = self.weights_bytes().saturating_sub(self.head_bytes + self.head_mapped_bytes) as u128;
        (w * (100 + self.overhead_pct as u128) / 100) as u64
    }

    /// Same files, byte for byte: what a node checks before it runs a model
    /// the hub names. Placement figures (rank, overhead, reserves) may
    /// differ between a hub and a node of another release.
    pub fn same_files(&self, other: &ModelSpec) -> bool {
        self.id == other.id
            && self.files.len() == other.files.len()
            && self.files.iter().zip(&other.files).all(|(a, b)| a.name == b.name && a.bytes == b.bytes && a.sha256 == b.sha256)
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
    /// Marked `discontinued`: known by id, never ranked.
    discontinued: Vec<ModelSpec>,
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

    /// The built-in catalog plus the entries waiting for the mirror
    /// (`catalog-pending.toml`), for tests here and in the hub's.
    #[doc(hidden)]
    pub fn with_pending() -> Self {
        Self::parse(&format!("{BUILTIN}\n{PENDING}")).expect("catalog plus pending is valid")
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
            if m.head_bytes + m.head_mapped_bytes >= m.weights_bytes() {
                return Err(invalid("head_bytes and head_mapped_bytes must be less than the weights"));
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
        let (discontinued, models) = models.into_iter().partition(|m| m.discontinued);
        Ok(Self { models, discontinued })
    }

    /// Models from most to least capable, discontinued ones left out.
    pub fn ranked(&self) -> &[ModelSpec] {
        &self.models
    }

    pub fn get(&self, id: &str) -> Option<&ModelSpec> {
        self.models.iter().chain(&self.discontinued).find(|m| m.id == id)
    }

    /// Whether `id` names a discontinued model.
    pub fn is_discontinued(&self, id: &str) -> bool {
        self.discontinued.iter().any(|m| m.id == id)
    }

    /// The models an engine of `build` loads (POOL15): what placement may
    /// plan on a group of nodes on that build.
    pub fn for_engine(&self, build: u32) -> Self {
        let fits = |v: &[ModelSpec]| v.iter().filter(|m| m.min_engine_build <= build).cloned().collect();
        Self { models: fits(&self.models), discontinued: fits(&self.discontinued) }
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
        // Only the newest generation (2026-12-14): Qwen4 35B-A3B is the floor.
        assert_eq!(c.ranked().last().map(|m| m.id.as_str()), Some("qwen4-35b-a3b-q4kxl"));
        let q4 = c.get("qwen4-35b-a3b-q4kxl").unwrap();
        // Fits two 48 GB Macs lending half (2 x 24 GiB) with room to spare.
        assert!(q4.footprint_bytes() < 34 * crate::GIB, "{}", q4.footprint_bytes());
        assert_eq!(q4.head_mapped_bytes, 11_520_258_048);
        for old in ["qwen3.6-35b-a3b-q8", "qwen3.6-35b-a3b-q6"] {
            assert!(c.ranked().iter().all(|m| m.id != old) && c.is_discontinued(old) && c.get(old).is_some(), "{old}");
            assert!(c.for_engine(12977).get(old).is_some(), "{old}");
        }
        assert_eq!(c.ranked().first().map(|m| m.id.as_str()), Some("qwen3.8-flash-next-iq3xxs"));
        assert_eq!(Catalog::with_pending().ranked().first().map(|m| m.id.as_str()), Some("qwen3.8-flash-next-q3kxl"));
    }

    /// Qwen3.8-Flash-Next: a split GGUF in four parts whose fourth (the
    /// n-gram table, the same bytes in every quant) sits on the mirror
    /// once, and whose input layer stays on the head.
    #[test]
    fn qwen38_entries() {
        let c = Catalog::with_pending();
        for (id, tok) in [("qwen3.8-flash-next-iq3xxs", 521_472_000u64), ("qwen3.8-flash-next-q3kxl", 337_715_200)] {
            let m = c.get(id).unwrap();
            assert_eq!(m.files.len(), 4);
            let f = &m.files[3];
            assert_eq!(f.bytes, 28_800_138_432);
            assert_eq!(f.urls[0], format!("{MIRROR}qwen3.8-flash-next-ud-iq3_xxs-00004-of-00004.gguf"));
            // The n-gram table is mapped, not reserved; token_embd plus a
            // page-cache margin stay on the head.
            assert_eq!(m.head_mapped_bytes, 28_800_138_240);
            assert_eq!(m.head_bytes, tok + 2 * crate::GIB);
            let layers = m.weights_bytes() - m.head_bytes - m.head_mapped_bytes;
            assert_eq!(m.footprint_bytes(), m.head_bytes + layers * 110 / 100);
        }
        assert!(c.get("qwen3.8-flash-next-q3kxl").unwrap().rank > c.get("qwen3.8-flash-next-iq3xxs").unwrap().rank);
    }

    /// A node runs what the hub names when the bytes are the same, even
    /// if the two releases size it differently. Negative control: one
    /// different hash is another model.
    #[test]
    fn same_files_ignores_placement_figures() {
        let c = Catalog::builtin();
        let m = c.get("qwen3.8-flash-next-iq3xxs").unwrap().clone();
        let mut sized = m.clone();
        sized.head_bytes = 1;
        sized.overhead_pct = 50;
        assert!(m.same_files(&sized));
        let mut other = m.clone();
        other.files[1].sha256 = "0".repeat(64);
        assert!(!m.same_files(&other));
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
        assert!(m.discontinued);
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

    /// POOL15/POOL76: Qwen4 needs an engine from b12969 on; an engine of
    /// the old pin (b12606) is never offered it, and still gets every
    /// model it loads. Negative control: the new pin gets the Qwen4 rungs.
    #[test]
    fn qwen4_rungs_need_a_new_engine() {
        let c = Catalog::with_pending();
        let qwen4: Vec<&ModelSpec> = c.ranked().iter().filter(|m| m.id.starts_with("qwen4-")).collect();
        assert!(!qwen4.is_empty());
        assert!(qwen4.iter().all(|m| m.min_engine_build >= 12969 && m.head_mapped_bytes == 11_520_258_048));
        let old = c.for_engine(crate::protocol::LEGACY_ENGINE_BUILD);
        assert!(old.ranked().iter().all(|m| !m.id.starts_with("qwen4-")));
        assert_eq!(old.ranked().len(), c.ranked().len() - qwen4.len());
        let new = c.for_engine(12977);
        assert_eq!(new.ranked().len(), c.ranked().len());
    }
}

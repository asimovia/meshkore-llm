//! Model files on disk: find them, verify them, download what is missing.
//!
//! A file is only used when its size and sha256 match the catalog. Hashing a
//! 30 GB file takes tens of seconds, so a verified path is remembered in
//! `verified.json` keyed by path, size and mtime.
//!
//! Lookup order for each catalog file:
//!
//! 1. `[node.pool.model_files]` override from config (single-file models).
//! 2. `<state>/models/<model id>/<file name>`.
//! 3. Ollama's content-addressed store (`~/.ollama/models/blobs/sha256-<hash>`),
//!    single-file models only.
//! 4. The same bytes verified under another model's folder (a file several
//!    catalog entries share, like Qwen3.8-Flash-Next's n-gram table): hard
//!    linked into this model's folder, so switching quants downloads only
//!    what differs and pruning the old folder keeps the bytes.
//!
//! A split GGUF is handed to llama.cpp as its first part; llama.cpp opens
//! the others by name in the same folder. So the parts of a split model
//! only ever come from the model's own folder.
//!
//! Downloads resume from a `.part` file with an HTTP range request and hash
//! the bytes as they arrive. A stream that breaks is retried from where it
//! stopped (a 38 GB download over a home line breaks now and then), and a
//! download that cannot fit on the disk is refused before it starts.
//!
//! Once a model is verified, [`ModelStore::prune`] removes the other model
//! folders under `<state>/models/`, so the disk holds only what the pool
//! uses. Files outside that folder (config overrides, Ollama's store) are
//! never touched.

use hyverk_pool::catalog::{Catalog, ModelFile, ModelSpec};
use hyverk_pool::GIB;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{info, warn};

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{file}: no source left to try ({last})")]
    Unavailable { file: String, last: String },
    /// Every source this node may use was refused by the network (a proxy
    /// or firewall). The hub benches such a node for long (POOL27).
    #[error("{file}: model source blocked by this network ({last})")]
    Blocked { file: String, last: String },
    #[error("{file}: need {need_gib:.1} GiB free on {dir}, have {have_gib:.1} GiB")]
    NoSpace { file: String, dir: String, need_gib: f64, have_gib: f64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct VerifiedEntry {
    size: u64,
    mtime: u64,
    sha256: String,
    /// When the bytes were last hashed (Unix seconds). A copy that keeps
    /// its size and mtime can still rot on disk: it is hashed again once
    /// this is older than [`REVERIFY_AFTER`] (audit SEC-3). 0 in entries
    /// from older nodes, which are hashed again on first use.
    #[serde(default)]
    checked_at: u64,
}

/// How long a verified model file is trusted on size and mtime alone.
/// `HYVERK_MODEL_REVERIFY_DAYS` overrides the 7 days.
pub const REVERIFY_AFTER: std::time::Duration = std::time::Duration::from_secs(7 * 86_400);

fn reverify_after() -> u64 {
    std::env::var("HYVERK_MODEL_REVERIFY_DAYS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(REVERIFY_AFTER.as_secs(), |d| d * 86_400)
}

/// Whether `entry` still vouches for a file of that size, mtime and hash
/// at `now`.
fn still_trusted(entry: Option<&VerifiedEntry>, wanted: &VerifiedEntry, now: u64, max_age: u64) -> bool {
    entry.is_some_and(|e| {
        e.size == wanted.size
            && e.mtime == wanted.mtime
            && e.sha256 == wanted.sha256
            && e.checked_at > 0
            && now.saturating_sub(e.checked_at) < max_age
    })
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub struct ModelStore {
    dir: PathBuf,
    overrides: HashMap<String, PathBuf>,
    ollama_blobs: Option<PathBuf>,
    http: reqwest::Client,
    verified: Mutex<HashMap<String, VerifiedEntry>>,
    /// One fetch at a time: the head's prefetch and its assignment would
    /// otherwise write the same `.part` (POOL41).
    busy: tokio::sync::Mutex<()>,
    /// Download only from our own domain (`own_sources_only` in pool.toml),
    /// for machines on networks that allow nothing else.
    own_sources_only: bool,
    /// The hub's keep list (POOL89), once one arrived this run: it replaces
    /// the node's own reserve choice.
    hub_keep: Mutex<Option<Vec<String>>>,
}

use hyverk_pool::protocol::KEEP_MODELS;

const PROGRESS_EVERY: Duration = Duration::from_secs(1);
const WRITE_BUFFER: usize = 8 * 1024 * 1024;
/// Free space kept on top of a download: 2 GiB plus 2% of the file.
const SPACE_MARGIN: u64 = 2 * GIB;
/// Attempts per URL while a download keeps breaking mid-stream: no limit
///. It resumes from its `.part` each time, after
/// a pause that grows to a minute. A source that refuses (404, a blocked
/// network, a hash that does not match) is left at once, as before.
const ATTEMPTS_PER_URL: u32 = u32::MAX;
const MAX_RETRY_PAUSE_SECS: u64 = 60;

/// One failed attempt at a URL. `Retry` resumes the same URL; `Next` moves
/// on to the next source.
enum Failure {
    Retry(String),
    Next(String),
    /// A proxy or firewall refused it. Never retried: on managed networks
    /// every refused request can raise a security alert for the owner.
    Blocked(String),
}

/// What `/status` shows about model storage.
#[derive(Debug, Clone, Serialize)]
pub struct DiskReport {
    pub models_dir: String,
    /// The assigned model does not fit: free this much on `volume`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<hyverk_pool::protocol::DiskShort>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    /// What the models may take in all (POOL69): the owner's choice,
    /// bounded by the free space minus the system's margin.
    pub limit_bytes: Option<u64>,
    /// Free space kept for the system.
    pub margin_bytes: Option<u64>,
    /// What each catalog model takes on disk, so the owner sees what fits.
    pub needs: Vec<ModelNeed>,
    /// Bytes under each model folder, partial downloads included.
    pub models: Vec<StoredModel>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ModelNeed {
    pub id: String,
    pub name: String,
    pub bytes: u64,
}

/// The catalog's models and their size on disk, set once at start.
static NEEDS: Mutex<Vec<ModelNeed>> = Mutex::new(Vec::new());

pub fn set_needs(catalog: &Catalog) {
    *NEEDS.lock().unwrap() = catalog
        .ranked()
        .iter()
        .map(|m| ModelNeed { id: m.id.clone(), name: m.name.clone(), bytes: m.files.iter().map(|f| f.bytes).sum() })
        .collect();
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredModel {
    pub id: String,
    pub bytes: u64,
    pub partial: bool,
}

impl ModelStore {
    pub fn new(dir: PathBuf, overrides: HashMap<String, PathBuf>) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let verified = std::fs::read(dir.join("verified.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let ollama_blobs = dirs::home_dir()
            .map(|h| h.join(".ollama").join("models").join("blobs"))
            .filter(|p| p.is_dir());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(std::io::Error::other)?;
        Ok(Self {
            dir,
            overrides,
            ollama_blobs,
            http,
            verified: Mutex::new(verified),
            busy: tokio::sync::Mutex::new(()),
            own_sources_only: false,
            hub_keep: Mutex::new(None),
        })
    }

    pub fn own_sources_only(mut self, on: bool) -> Self {
        self.own_sources_only = on;
        self
    }

    /// Catalog models whose files are all present with the right size. Cheap:
    /// no hashing. Used as a placement hint, verified again before use.
    pub fn cached_models(&self, catalog: &Catalog) -> Vec<String> {
        catalog
            .ranked()
            .iter()
            .filter(|m| m.files.iter().all(|f| self.locate(m, f).is_some()))
            .map(|m| m.id.clone())
            .collect()
    }

    /// Path of the entry file once every file of `model` is present and
    /// verified, downloading what is missing. `progress` gets (done, total)
    /// bytes across all files, at most once a second.
    pub async fn ensure(&self, model: &ModelSpec, progress: impl FnMut(u64, u64)) -> Result<PathBuf, ModelError> {
        let mut paths = self.ensure_all(model, progress).await?;
        Ok(paths.swap_remove(0))
    }

    /// [`Self::ensure`], returning every file's path in catalog order. The
    /// parts of a split model are side by side, as llama.cpp needs them.
    pub async fn ensure_all(
        &self,
        model: &ModelSpec,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<Vec<PathBuf>, ModelError> {
        let _one_at_a_time = self.busy.lock().await;
        let total = model.weights_bytes();
        let mut done_before = 0u64;
        let mut paths = Vec::with_capacity(model.files.len());
        for file in &model.files {
            let path = match self.verified_local(model, file).await? {
                Some(p) => p,
                None => {
                    let base = done_before;
                    self.download(model, file, |d| progress(base + d, total)).await?
                }
            };
            done_before += file.bytes;
            progress(done_before, total);
            paths.push(path);
        }
        if model.files.len() > 1 {
            let dir = self.model_dir(model);
            if let Some((p, f)) = paths.iter().zip(&model.files).find(|(p, f)| **p != dir.join(&f.name)) {
                return Err(ModelError::Io(std::io::Error::other(format!(
                    "split part {} found at {} instead of beside the others in {}",
                    f.name,
                    p.display(),
                    dir.display()
                ))));
            }
        }
        Ok(paths)
    }

    /// Bytes of `model` not on disk yet (shared parts another model holds
    /// count as present), and whether the disk has room for them.
    pub fn room_for(&self, model: &ModelSpec) -> (u64, bool) {
        let prefix = format!("{}/", self.dir.to_string_lossy());
        let shared = |f: &ModelFile| {
            self.verified.lock().unwrap().iter().any(|(k, e)| {
                k.starts_with(&prefix) && e.sha256 == f.sha256 && e.size == f.bytes && Path::new(k).is_file()
            })
        };
        let missing: u64 =
            model.files.iter().filter(|f| self.locate(model, f).is_none() && !shared(f)).map(|f| f.bytes).sum();
        if missing == 0 {
            return (0, true);
        }
        (missing, check_space(&self.model_dir(model).join("x"), missing).is_ok())
    }

    /// Make room for `model` when the disk is short (POOL43): first link
    /// the parts another model shares with it, then, if removing the other
    /// models frees enough and `may_remove` allows it, remove them before
    /// the download. Never removes anything when that would still not be
    /// enough. A worker passes `may_remove: false`: it keeps the model it
    /// has (the reserve, POOL69) and takes its share over the link until
    /// the copy serves; a head cannot serve without the file and passes
    /// `true`. Space is the disk's free space within the owner's cap
    /// (`max_disk_gb`). `true`: the model fits now.
    pub fn make_room(&self, model: &ModelSpec, may_remove: bool) -> bool {
        let fits = self.room_for(model).1 || {
            let free = usable_free(&self.dir).unwrap_or(0);
            self.make_room_with(model, free, may_remove)
        };
        if fits {
            set_short(None);
        }
        fits
    }

    /// [`Self::make_room`] against `free` bytes on the disk.
    fn make_room_with(&self, model: &ModelSpec, free: u64, may_remove: bool) -> bool {
        for f in &model.files {
            if self.locate(model, f).is_none() {
                self.link_shared(model, f);
            }
        }
        let missing: u64 = model.files.iter().filter(|f| self.locate(model, f).is_none()).map(|f| f.bytes).sum();
        let need = missing + SPACE_MARGIN + missing / 50;
        if missing == 0 || free >= need {
            return true;
        }
        let others: u64 = stored_models(&self.dir).iter().filter(|m| m.id != model.id).map(|m| m.bytes).sum();
        if !may_remove || free + others < need {
            set_short(Some(hyverk_pool::protocol::DiskShort {
                needs_free_bytes: need,
                free_bytes: disk_space(&self.dir).map(|(f, _)| f),
                volume: volume_of(&self.dir),
                over_link: false,
            }));
            warn!(
                model = %model.id,
                need_gib = need / GIB,
                free_gib = free / GIB,
                others_gib = others / GIB,
                may_remove,
                "Not enough disk for the model without removing the ones on disk; keeping them"
            );
            return false;
        }
        info!(model = %model.id, freed_gib = others / GIB, "Disk short: removing the old models before the download");
        self.remove_all_but(&model.id);
        true
    }

    fn locate(&self, model: &ModelSpec, file: &ModelFile) -> Option<PathBuf> {
        let single = model.files.len() == 1;
        let mut candidates = Vec::with_capacity(3);
        if let Some(p) = self.overrides.get(&file.name).filter(|_| single) {
            candidates.push(p.clone());
        }
        candidates.push(self.model_dir(model).join(&file.name));
        if single {
            if let Some(blobs) = &self.ollama_blobs {
                candidates.push(blobs.join(format!("sha256-{}", file.sha256)));
            }
        }
        candidates
            .into_iter()
            .find(|p| std::fs::metadata(p).map(|m| m.is_file() && m.len() == file.bytes).unwrap_or(false))
    }

    /// The same bytes, verified under another model's folder, hard linked
    /// into this model's folder under this file's name. The link carries
    /// the verified entry over (same inode, same size and mtime).
    fn link_shared(&self, model: &ModelSpec, file: &ModelFile) -> Option<PathBuf> {
        let dst = self.model_dir(model).join(&file.name);
        let prefix = format!("{}/", self.dir.to_string_lossy());
        let (src, entry) = {
            let v = self.verified.lock().unwrap();
            v.iter()
                .filter(|(k, e)| k.starts_with(&prefix) && e.sha256 == file.sha256 && e.size == file.bytes)
                .map(|(k, e)| (PathBuf::from(k), e.clone()))
                .find(|(p, e)| {
                    *p != dst
                        && std::fs::metadata(p).is_ok_and(|m| {
                            let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                            m.is_file() && m.len() == e.size && mtime.map_or(0, |d| d.as_secs()) == e.mtime
                        })
                })?
        };
        std::fs::create_dir_all(dst.parent()?).ok()?;
        let _ = std::fs::remove_file(&dst);
        if let Err(e) = std::fs::hard_link(&src, &dst) {
            warn!(src = %src.display(), error = %e, "Could not link a shared model file; downloading it");
            return None;
        }
        info!(file = %file.name, from = %src.display(), "Model file shared with another model, linked");
        self.remember(dst.to_string_lossy().to_string(), entry);
        Some(dst)
    }

    async fn verified_local(&self, model: &ModelSpec, file: &ModelFile) -> Result<Option<PathBuf>, ModelError> {
        let Some(path) = self.locate(model, file).or_else(|| self.link_shared(model, file)) else { return Ok(None) };
        let meta = std::fs::metadata(&path)?;
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let key = path.to_string_lossy().to_string();
        let now = unix_secs();
        let wanted = VerifiedEntry { size: meta.len(), mtime, sha256: file.sha256.clone(), checked_at: now };
        if still_trusted(self.verified.lock().unwrap().get(&key), &wanted, now, reverify_after()) {
            return Ok(Some(path));
        }

        info!(path = %path.display(), gib = file.bytes as f64 / GIB as f64, "Verifying model file");
        let started = Instant::now();
        let digest = hash_file(&path).await?;
        if digest != file.sha256 {
            warn!(path = %path.display(), "Hash mismatch; ignoring this copy");
            return Ok(None);
        }
        info!(path = %path.display(), secs = started.elapsed().as_secs(), "Model file verified");
        self.remember(key, wanted);
        Ok(Some(path))
    }

    async fn download(
        &self,
        model: &ModelSpec,
        file: &ModelFile,
        mut progress: impl FnMut(u64),
    ) -> Result<PathBuf, ModelError> {
        let dir = self.model_dir(model);
        tokio::fs::create_dir_all(&dir).await?;
        let final_path = dir.join(&file.name);
        let part = dir.join(format!("{}.part", file.name));

        // Refuse up front, with a message the owner can act on, instead of
        // failing every source one by one.
        let have = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0).min(file.bytes);
        check_space(&part, file.bytes - have)?;

        let mut last = "no urls in catalog this node may use".to_string();
        let mut blocked = false;
        let urls: Vec<String> = source_order(&file.urls)
            .into_iter()
            .filter(|u| !self.own_sources_only || source_rank(u) == 0)
            .collect();
        'urls: for url in &urls {
            let mut attempt = 0;
            loop {
                attempt += 1;
                match self.fetch(url, file, &part, &mut progress).await {
                    Ok(()) => break,
                    Err(Failure::Retry(e)) if attempt < ATTEMPTS_PER_URL => {
                        let wait = Duration::from_secs(2u64.pow(attempt.min(6)).min(MAX_RETRY_PAUSE_SECS));
                        warn!(%url, attempt, error = %e, retry_in_secs = wait.as_secs(), "Download broke; resuming");
                        tokio::time::sleep(wait).await;
                    }
                    Err(Failure::Blocked(e)) => {
                        warn!(%url, error = %e, "Model source blocked by the network; not retrying it");
                        blocked = true;
                        last = e;
                        continue 'urls;
                    }
                    Err(Failure::Retry(e)) | Err(Failure::Next(e)) => {
                        warn!(%url, error = %e, "Model source failed");
                        blocked = false;
                        last = e;
                        continue 'urls;
                    }
                }
            }
            tokio::fs::rename(&part, &final_path).await?;
            let meta = std::fs::metadata(&final_path)?;
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            self.remember(
                final_path.to_string_lossy().to_string(),
                VerifiedEntry { size: meta.len(), mtime, sha256: file.sha256.clone(), checked_at: unix_secs() },
            );
            info!(file = %file.name, source = %source_label(url), %url, "Model file downloaded and verified");
            return Ok(final_path);
        }
        if blocked {
            return Err(ModelError::Blocked { file: file.name.clone(), last });
        }
        Err(ModelError::Unavailable { file: file.name.clone(), last })
    }

    /// One attempt from one URL. Resumes `part` when the server honours the
    /// range; restarts from zero when it does not.
    async fn fetch(
        &self,
        url: &str,
        file: &ModelFile,
        part: &Path,
        progress: &mut impl FnMut(u64),
    ) -> Result<(), Failure> {
        use Failure::{Next, Retry};
        let io = |e: std::io::Error| Next(e.to_string());
        let mut have = tokio::fs::metadata(part).await.map(|m| m.len()).unwrap_or(0);
        if have > file.bytes {
            have = 0;
        }
        if have == file.bytes {
            // A complete part from an earlier run: check it, no request.
            let digest = hash_file(part).await.map_err(io)?;
            if digest == file.sha256 {
                progress(have);
                return Ok(());
            }
            let _ = tokio::fs::remove_file(part).await;
            have = 0;
        }
        check_space(part, file.bytes - have).map_err(|e| Next(e.to_string()))?;

        let mut req = self.http.get(url);
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = req.send().await.map_err(|e| {
            let text = error_chain(&e);
            if is_tls_interception(&text) { Failure::Blocked(text) } else { Retry(text) }
        })?;
        let status = resp.status();
        let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT;
        let header = |h| resp.headers().get(h).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if let Some(why) = network_refusal(status.as_u16(), &header(reqwest::header::CONTENT_TYPE), &header(reqwest::header::SERVER)) {
            return Err(Failure::Blocked(why));
        }
        if !(status.is_success()) {
            let e = format!("HTTP {status}");
            return Err(if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS { Retry(e) } else { Next(e) });
        }

        let mut hasher = Sha256::new();
        let mut out = if resumed && have > 0 {
            hash_prefix(part, have, &mut hasher).await.map_err(io)?;
            tokio::fs::OpenOptions::new().append(true).open(part).await.map_err(io)?
        } else {
            have = 0;
            tokio::fs::File::create(part).await.map_err(io)?
        };
        let mut writer = tokio::io::BufWriter::with_capacity(WRITE_BUFFER, &mut out);

        let mut written = have;
        let mut last_report = Instant::now();
        loop {
            let chunk = match resp.chunk().await {
                Ok(Some(c)) => c,
                Ok(None) => break,
                Err(e) => {
                    // Keep what arrived: the retry resumes after it.
                    let _ = writer.flush().await;
                    return Err(Retry(format!("{e} after {written} of {} bytes", file.bytes)));
                }
            };
            if written + chunk.len() as u64 > file.bytes {
                drop(writer);
                let _ = tokio::fs::remove_file(part).await;
                return Err(Next("server sent more bytes than the catalog size".into()));
            }
            hasher.update(&chunk);
            writer.write_all(&chunk).await.map_err(io)?;
            written += chunk.len() as u64;
            if last_report.elapsed() >= PROGRESS_EVERY {
                progress(written);
                last_report = Instant::now();
            }
        }
        writer.flush().await.map_err(io)?;
        drop(writer);
        out.sync_all().await.map_err(io)?;

        if written != file.bytes {
            return Err(Retry(format!("stream ended at {written} of {} bytes", file.bytes)));
        }
        let digest = hex::encode(hasher.finalize());
        if digest != file.sha256 {
            let _ = tokio::fs::remove_file(part).await;
            return Err(Next("sha256 mismatch; partial file discarded".into()));
        }
        progress(written);
        Ok(())
    }

    /// Where a head that holds only its share keeps the model's files,
    /// sparse (POOL71 phase 2).
    pub fn head_dir(&self, model: &ModelSpec) -> PathBuf {
        self.model_dir(model).join("head")
    }

    /// Where a worker keeps the tensors it fetched (POOL71).
    pub fn shard_dir(&self, model: &ModelSpec) -> PathBuf {
        self.model_dir(model).join("shard")
    }

    fn model_dir(&self, model: &ModelSpec) -> PathBuf {
        self.dir.join(&model.id)
    }

    /// Remove every model folder except `keep`'s and one reserve (POOL69):
    /// the biggest other complete model that still fits the owner's cap
    /// next to it, so the pool can switch to it without a download. Call only once `keep` is verified on disk, or with a
    /// `keep` the node serves over the link. Returns the folders removed.
    pub fn prune(&self, keep: &str) -> Vec<StoredModel> {
        if let Some(list) = self.hub_keep.lock().unwrap().clone() {
            return self.remove_where(|id| id != keep && !list.iter().any(|m| m == id));
        }
        let stored = stored_models(&self.dir);
        let reserve = pick_reserve(&stored, keep, models_cap(&self.dir)).map(|m| m.id.clone());
        if let Some(r) = &reserve {
            info!(keep, reserve = %r, "Keeping one smaller model as the reserve");
        }
        self.remove_where(|id| id != keep && Some(id) != reserve.as_deref())
    }

    /// The hub's keep list (POOL89): keep the models it names (at most
    /// [`KEEP_MODELS`], in its order of need) and the ones in `in_use` (the
    /// role's model, a download running now), remove every other folder.
    /// From then on [`Self::prune`] keeps the hub's list instead of picking
    /// its own reserve. Returns the folders removed.
    pub fn set_keep(&self, models: &[String], in_use: &[String]) -> Vec<StoredModel> {
        let list: Vec<String> = models.iter().take(KEEP_MODELS).cloned().collect();
        *self.hub_keep.lock().unwrap() = Some(list.clone());
        self.remove_where(|id| !list.iter().any(|m| m == id) && !in_use.iter().any(|m| m == id))
    }

    /// Remove every model folder except `keep`'s, the reserve included.
    fn remove_all_but(&self, keep: &str) -> Vec<StoredModel> {
        self.remove_where(|id| id != keep)
    }

    fn remove_where(&self, gone: impl Fn(&str) -> bool) -> Vec<StoredModel> {
        let mut removed = Vec::new();
        for m in stored_models(&self.dir) {
            if !gone(&m.id) {
                continue;
            }
            let path = self.dir.join(&m.id);
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {
                    info!(model = %m.id, gib = m.bytes as f64 / GIB as f64, "Removed a model the pool no longer uses");
                    removed.push(m);
                }
                Err(e) => warn!(path = %path.display(), error = %e, "Could not remove an old model"),
            }
        }
        if !removed.is_empty() {
            let prefix = self.dir.to_string_lossy().to_string();
            let mut v = self.verified.lock().unwrap();
            v.retain(|k, _| !removed.iter().any(|m| k.starts_with(&format!("{prefix}/{}/", m.id))));
            if let Ok(json) = serde_json::to_vec_pretty(&*v) {
                let _ = std::fs::write(self.dir.join("verified.json"), json);
            }
        }
        removed
    }

    fn remember(&self, key: String, entry: VerifiedEntry) {
        let mut v = self.verified.lock().unwrap();
        v.insert(key, entry);
        if let Ok(json) = serde_json::to_vec_pretty(&*v) {
            let tmp = self.dir.join("verified.json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(tmp, self.dir.join("verified.json"));
            }
        }
    }
}

async fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let len = tokio::fs::metadata(path).await?.len();
    hash_prefix(path, len, &mut hasher).await?;
    Ok(hex::encode(hasher.finalize()))
}

async fn hash_prefix(path: &Path, len: u64, hasher: &mut Sha256) -> std::io::Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut buf = vec![0u8; WRITE_BUFFER];
    let mut left = len;
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = f.read(&mut buf[..want]).await?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "file shorter than expected"));
        }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

/// Decision 2026-11-22: our domain first, then our r2.dev URL, upstream
/// last, whatever order the catalog lists them in. Stable within a class.
/// Whether a response is a network's refusal rather than the source's
/// answer: a proxy asking for credentials, a forbidden or legally blocked
/// page, or an HTML page where a model file or a plain error was expected.
/// Cloudflare's own error pages (our mirror) are HTML too and stay retryable.
fn network_refusal(status: u16, content_type: &str, server: &str) -> Option<String> {
    let html = content_type.starts_with("text/html");
    match status {
        407 => Some("HTTP 407: the network proxy wants credentials".into()),
        403 | 451 => Some(format!("HTTP {status}: refused by the network or the source")),
        200..=299 if html => Some(format!("HTTP {status} with an HTML page instead of the model file")),
        500..=599 if html && !server.contains("cloudflare") => {
            Some(format!("HTTP {status} with an HTML page from {}", if server.is_empty() { "an unnamed server" } else { server }))
        }
        _ => None,
    }
}

/// A TLS failure that means someone else's certificate: a company proxy
/// that inspects traffic with its own CA, which the node does not trust.
fn is_tls_interception(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("certificate") || e.contains("unknownissuer") || e.contains("unknown issuer")
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(c) = src {
        s.push_str(": ");
        s.push_str(&c.to_string());
        src = c.source();
    }
    s
}

pub fn source_order(urls: &[String]) -> Vec<String> {
    let mut v = urls.to_vec();
    v.sort_by_key(|u| source_rank(u));
    v
}

fn source_rank(url: &str) -> u8 {
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("");
    if host == "data.meshkore.com" {
        0
    } else if host.ends_with(".r2.dev") {
        1
    } else {
        2
    }
}

fn source_label(url: &str) -> &'static str {
    match source_rank(url) {
        0 => "mirror",
        1 => "mirror-r2dev",
        _ => "upstream",
    }
}

/// (available, total) bytes of the disk that holds `dir`.
/// `\\?\C:\x` as `C:\x`: Windows' canonical form does not start with the
/// mount point sysinfo reports, so free space read as unknown on the PC.
fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

/// The disk `dir` is on, as its owner names it: `C:` or a mount point.
/// Never a full path (it would name the owner's account).
pub fn volume_of(dir: &Path) -> String {
    let dir = plain_path(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let mount = disks
        .list()
        .iter()
        .map(|d| d.mount_point().to_string_lossy().to_string())
        .filter(|m| dir.starts_with(m))
        .max_by_key(|m| m.len())
        .unwrap_or_default();
    let v = mount.trim_end_matches(['\\', '/']);
    if v.is_empty() { "/".into() } else { v.chars().take(64).collect() }
}

/// The model the hub assigned does not fit this disk (POOL41): what
/// `/status` and the hub show the owner. One store per process.
static SHORT: Mutex<Option<hyverk_pool::protocol::DiskShort>> = Mutex::new(None);

/// The node serves without the model on disk (a worker over the link).
pub fn short_over_link() {
    if let Some(s) = SHORT.lock().unwrap().as_mut() {
        s.over_link = true;
    }
}

pub fn disk_short() -> Option<hyverk_pool::protocol::DiskShort> {
    SHORT.lock().unwrap().clone()
}

/// The node serves without the whole file and needs no free space for it
/// (POOL71): nothing to report.
pub fn clear_short() {
    set_short(None);
}

fn set_short(v: Option<hyverk_pool::protocol::DiskShort>) {
    *SHORT.lock().unwrap() = v;
}

impl ModelStore {
    /// Every model folder for the telemetry (POOL73): complete when every
    /// file of the catalog entry is here and checked, plus the shard
    /// tensors a worker keeps.
    pub fn models_on_disk(&self, catalog: &Catalog) -> Vec<hyverk_pool::protocol::ModelOnDisk> {
        stored_models(&self.dir)
            .into_iter()
            .map(|m| {
                let shard_tensors = std::fs::read_dir(self.dir.join(&m.id).join("shard"))
                    .map(|d| d.filter_map(Result::ok).filter(|e| !e.file_name().to_string_lossy().ends_with(".part")).count() as u64)
                    .unwrap_or(0);
                let complete = !m.partial && catalog.get(&m.id).is_some_and(|spec| self.room_for(spec).0 == 0);
                hyverk_pool::protocol::ModelOnDisk { id: m.id, bytes: m.bytes, complete, shard_tensors }
            })
            .collect()
    }

    /// What the models take and what is free, for the hub (POOL69).
    pub fn disk_use(&self) -> hyverk_pool::protocol::DiskUse {
        hyverk_pool::protocol::DiskUse {
            models_bytes: stored_models(&self.dir).iter().map(|m| m.bytes).sum(),
            free_bytes: disk_space(&self.dir).map(|(f, _)| f),
            limit_bytes: models_cap(&self.dir),
        }
    }

    /// Free space on the disk that holds the models.
    pub fn disk_free_bytes(&self) -> Option<u64> {
        disk_space(&self.dir).map(|(free, _)| free)
    }
}

/// The owner's cap on the disk the models take (POOL69): a share of the
/// whole disk chosen in the app (5 % steps), else pool.toml's
/// `max_disk_gb`, and in every case no more than what leaves the system
/// its margin free: 10 % of the disk, at least 20 GB and at most 50 GB
///, even on a machine given 90 %.
static APP_PCT: AtomicU64 = AtomicU64::new(0);
static FILE_LIMIT_GB: AtomicU64 = AtomicU64::new(0);
const GB: u64 = 1_000_000_000;
/// What the system keeps free for itself, whatever the owner chose.
const MARGIN_MIN: u64 = 20 * GB;
const MARGIN_MAX: u64 = 50 * GB;

pub fn set_app_disk_pct(pct: u8) {
    APP_PCT.store(u64::from(pct.min(90)), Ordering::Relaxed);
}

pub fn set_file_disk_limit_gb(gb: Option<u64>) {
    FILE_LIMIT_GB.store(gb.unwrap_or(0), Ordering::Relaxed);
}

/// Free space the system keeps on a disk of `total` bytes.
pub fn os_margin(total: u64) -> u64 {
    (total / 10).clamp(MARGIN_MIN, MARGIN_MAX)
}

/// Bytes the models may take in all: the owner's choice, bounded by the
/// models already there plus the free space minus the system's margin.
fn cap_of(app_pct: u64, file_gb: u64, used: u64, free: u64, total: u64) -> u64 {
    let room = (used + free).saturating_sub(os_margin(total));
    let chosen = if app_pct > 0 {
        Some(total / 100 * app_pct)
    } else if file_gb > 0 {
        Some(file_gb.saturating_mul(GB))
    } else {
        None
    };
    chosen.map_or(room, |c| c.min(room))
}

/// The cap on the models under `root`, `None` when the disk is unknown.
pub fn models_cap(root: &Path) -> Option<u64> {
    let (free, total) = disk_space(root)?;
    let used: u64 = stored_models(root).iter().map(|m| m.bytes).sum();
    // Tests run on the developer's own disk, whose free space says nothing
    // about the code under test; `cap_of` has its own tests.
    if cfg!(test) {
        return Some(used + free);
    }
    Some(cap_of(APP_PCT.load(Ordering::Relaxed), FILE_LIMIT_GB.load(Ordering::Relaxed), used, free, total))
}

/// Room for more model bytes under `root`: what the cap leaves once the
/// models already there count.
fn usable_free(root: &Path) -> Option<u64> {
    let cap = models_cap(root)?;
    let used: u64 = stored_models(root).iter().map(|m| m.bytes).sum();
    Some(cap.saturating_sub(used))
}

/// The reserve kept next to `keep`: the biggest other complete model that
/// fits the cap with it. Serving the main model, that is the smaller
/// fallback; serving the fallback, it is the main model, so the pool goes
/// back to it without a download (2026-12-02: a node serving the 35B
/// deleted the 125B it would serve again).
fn pick_reserve<'a>(stored: &'a [StoredModel], keep: &str, limit: Option<u64>) -> Option<&'a StoredModel> {
    let kept = stored.iter().find(|m| m.id == keep).map_or(0, |m| m.bytes);
    stored
        .iter()
        .filter(|m| m.id != keep && !m.partial && m.bytes > 0)
        .filter(|m| limit.is_none_or(|l| kept + m.bytes <= l))
        .max_by_key(|m| m.bytes)
}

fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let dir = plain_path(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
    disks
        .list()
        .iter()
        .filter(|d| dir.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| (d.available_space(), d.total_space()))
}

fn check_space(path: &Path, need: u64) -> Result<(), ModelError> {
    let dir = path.parent().unwrap_or(path);
    // `path` is `<models>/<model>/<file>`: the cap counts all of `<models>`.
    let root = dir.parent().unwrap_or(dir);
    let Some(available) = usable_free(root) else { return Ok(()) };
    let need = need + SPACE_MARGIN + need / 50;
    if available < need {
        return Err(ModelError::NoSpace {
            file: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            dir: dir.display().to_string(),
            need_gib: need as f64 / GIB as f64,
            have_gib: available as f64 / GIB as f64,
        });
    }
    Ok(())
}

/// Model folders under `dir` and the bytes in each.
fn stored_models(dir: &Path) -> Vec<StoredModel> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<StoredModel> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| {
            let files: Vec<_> = std::fs::read_dir(e.path()).into_iter().flatten().filter_map(Result::ok).collect();
            // A worker's fetched tensors and a head's sparse files (POOL71)
            // count too, by the space they really take.
            let shard: u64 = ["shard", "head"]
                .iter()
                .flat_map(|d| std::fs::read_dir(e.path().join(d)).into_iter().flatten())
                .filter_map(Result::ok)
                .filter_map(|f| f.metadata().ok())
                .map(|m| on_disk(&m))
                .sum();
            StoredModel {
                id: e.file_name().to_string_lossy().to_string(),
                bytes: shard + files.iter().filter_map(|f| f.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum::<u64>(),
                partial: files.iter().any(|f| f.file_name().to_string_lossy().ends_with(".part")),
            }
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Bytes a file really takes: a sparse file's holes take none.
fn on_disk(m: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        m.len()
    }
}

/// Storage state for `/status`.
pub fn disk_report(dir: &Path) -> DiskReport {
    let space = disk_space(dir);
    DiskReport {
        models_dir: dir.display().to_string(),
        short: disk_short(),
        free_bytes: space.map(|s| s.0),
        total_bytes: space.map(|s| s.1),
        limit_bytes: models_cap(dir),
        margin_bytes: space.map(|s| os_margin(s.1)),
        needs: NEEDS.lock().unwrap().clone(),
        models: stored_models(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use std::sync::Arc;

    fn spec(bytes: &[u8], urls: Vec<String>) -> ModelSpec {
        ModelSpec {
            id: "tiny".into(),
            name: "tiny".into(),
            rank: 1,
            license: "MIT".into(),
            params_total_b: 0.0,
            params_active_b: 0.0,
            context: 512,
            parallel: 1,
            overhead_pct: 0,
            head_bytes: 0,
            head_mapped_bytes: 0,
            min_engine_build: 0,
            discontinued: false,
            files: vec![ModelFile {
                name: "tiny.gguf".into(),
                bytes: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(bytes)),
                urls,
            }],
        }
    }

    /// Serves `body`, honouring `Range: bytes=N-`.
    async fn serve(body: Arc<Vec<u8>>) -> String {
        async fn handler(State(body): State<Arc<Vec<u8>>>, headers: HeaderMap) -> impl IntoResponse {
            let start = headers
                .get("range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.trim_end_matches('-').parse::<usize>().ok());
            match start {
                Some(s) => (StatusCode::PARTIAL_CONTENT, body[s..].to_vec()),
                None => (StatusCode::OK, body.to_vec()),
            }
        }
        let app = axum::Router::new().route("/m", axum::routing::get(handler)).with_state(body);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/m")
    }

    #[tokio::test]
    async fn downloads_verifies_and_reuses() {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let url = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let model = spec(&body, vec![url]);

        let mut last = (0, 0);
        let path = store.ensure(&model, |d, t| last = (d, t)).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(last, (body.len() as u64, body.len() as u64));

        let cat = Catalog::from_models(vec![model.clone()]).unwrap();
        assert_eq!(store.cached_models(&cat), vec!["tiny".to_string()]);
        // Second call finds the verified file without the network.
        let offline = spec(&body, vec![]);
        assert_eq!(store.ensure(&offline, |_, _| {}).await.unwrap(), path);
    }

    /// SEC-3: a verified copy is trusted on size and mtime only for a
    /// while; past it, or from an older node's entry, it is hashed again.
    /// Negative controls: a fresh entry is trusted, a changed size is not.
    #[test]
    fn a_verified_file_is_hashed_again_after_a_while() {
        let now = 10 * 86_400 * 1000;
        let e = |checked_at: u64, size: u64| VerifiedEntry { size, mtime: 5, sha256: "ab".into(), checked_at };
        let wanted = e(now, 100);
        let week = REVERIFY_AFTER.as_secs();
        assert!(still_trusted(Some(&e(now - 60, 100)), &wanted, now, week));
        assert!(!still_trusted(Some(&e(now - week, 100)), &wanted, now, week), "a week old");
        assert!(!still_trusted(Some(&e(0, 100)), &wanted, now, week), "an older node's entry");
        assert!(!still_trusted(Some(&e(now, 99)), &wanted, now, week));
        assert!(!still_trusted(None, &wanted, now, week));
    }

    /// SEC-3 end to end: bytes that rot on disk under the same size and
    /// mtime are caught at the next re-verify instead of loading as weights.
    #[tokio::test]
    async fn a_file_that_rots_on_disk_is_caught_at_reverify() {
        let body: Vec<u8> = (0..100_000u32).map(|i| (i % 7) as u8).collect();
        let url = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let model = spec(&body, vec![url]);
        let path = store.ensure(&model, |_, _| {}).await.unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut bad = body.clone();
        bad[500] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        let offline = spec(&body, vec![]);
        assert!(store.ensure(&offline, |_, _| {}).await.is_ok(), "still trusted on size and mtime");
        for e in store.verified.lock().unwrap().values_mut() {
            e.checked_at = 1;
        }
        assert!(store.ensure(&offline, |_, _| {}).await.is_err(), "re-verify finds the rot and refuses it");
    }

    #[tokio::test]
    async fn resumes_partial_download() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 13) as u8).collect();
        let url = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let model = spec(&body, vec![url]);
        let mdir = dir.path().join("tiny");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("tiny.gguf.part"), &body[..77_777]).unwrap();

        let path = store.ensure(&model, |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    #[tokio::test]
    async fn corrupt_source_is_rejected_and_next_url_used() {
        let body: Vec<u8> = vec![7u8; 50_000];
        let mut bad = body.clone();
        bad[123] ^= 0xff;
        let bad_url = serve(Arc::new(bad)).await;
        let good_url = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let model = spec(&body, vec![bad_url, good_url]);
        let path = store.ensure(&model, |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    /// Serves `body`, honouring ranges, but the first response breaks the
    /// connection after `cut` bytes, as a flaky home line does.
    async fn serve_breaking(body: Arc<Vec<u8>>, cut: usize) -> String {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[derive(Clone)]
        struct S(Arc<Vec<u8>>, usize, Arc<AtomicBool>);
        async fn handler(State(S(body, cut, broke)): State<S>, headers: HeaderMap) -> axum::response::Response {
            let start = headers
                .get("range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.trim_end_matches('-').parse::<usize>().ok());
            let (code, from) = match start {
                Some(s) => (StatusCode::PARTIAL_CONTENT, s),
                None => (StatusCode::OK, 0),
            };
            if !broke.swap(true, Ordering::SeqCst) {
                let head = body[from..cut].to_vec();
                let stream = futures_util::stream::iter(vec![
                    Ok::<_, std::io::Error>(head),
                    Err(std::io::Error::other("connection reset")),
                ]);
                return (code, axum::body::Body::from_stream(stream)).into_response();
            }
            (code, body[from..].to_vec()).into_response()
        }
        let app = axum::Router::new()
            .route("/m", axum::routing::get(handler))
            .with_state(S(body, cut, Arc::new(AtomicBool::new(false))));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/m")
    }

    #[tokio::test]
    async fn broken_stream_resumes_on_the_same_url() {
        let body: Vec<u8> = (0..400_000u32).map(|i| (i % 97) as u8).collect();
        // The only source: before 0.1.6 one break here failed the model.
        let url = serve_breaking(Arc::new(body.clone()), 390_000).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let path = store.ensure(&spec(&body, vec![url]), |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    #[tokio::test]
    async fn complete_part_from_an_earlier_run_is_used() {
        let body = vec![9u8; 10_000];
        let dir = tempfile::tempdir().unwrap();
        let mdir = dir.path().join("tiny");
        std::fs::create_dir_all(&mdir).unwrap();
        std::fs::write(mdir.join("tiny.gguf.part"), &body).unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        // No URL at all: the finished part is verified and renamed.
        let path = store.ensure(&spec(&body, vec!["http://127.0.0.1:9/none".into()]), |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    #[tokio::test]
    async fn refuses_a_download_that_does_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let mut model = spec(b"x", vec!["http://127.0.0.1:9/none".into()]);
        model.files[0].bytes = 1 << 60; // an exabyte
        let err = store.ensure(&model, |_, _| {}).await.unwrap_err();
        assert!(matches!(err, ModelError::NoSpace { .. }), "{err}");
        assert!(err.to_string().contains("GiB free"));
    }

    /// A proxy's "access denied" page, counting every request it gets.
    async fn serve_blocked(hits: Arc<std::sync::atomic::AtomicUsize>) -> String {
        async fn handler(State(hits): State<Arc<std::sync::atomic::AtomicUsize>>) -> axum::response::Response {
            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (StatusCode::FORBIDDEN, [("content-type", "text/html")], "<html>Access Denied</html>").into_response()
        }
        let app = axum::Router::new().route("/m", axum::routing::get(handler)).with_state(hits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}/m")
    }

    /// POOL27: on a managed network every refused request can raise an
    /// alert for the owner, so a block is asked once and never retried.
    #[tokio::test]
    async fn a_network_block_is_asked_once() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let url = serve_blocked(hits.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let err = store.ensure(&spec(b"model", vec![url]), |_, _| {}).await.unwrap_err();
        assert!(matches!(err, ModelError::Blocked { .. }), "{err}");
        assert!(err.to_string().contains("blocked by this network"));
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn what_counts_as_a_network_block() {
        assert!(network_refusal(407, "", "").is_some());
        assert!(network_refusal(403, "application/xml", "cloudflare").is_some());
        assert!(network_refusal(200, "text/html; charset=utf-8", "").is_some(), "a login page is not a model");
        assert!(network_refusal(503, "text/html", "bluecoat").is_some());
        // Negative controls: real answers from real sources stay retryable.
        assert!(network_refusal(503, "text/html", "cloudflare").is_none(), "our mirror's own error page");
        assert!(network_refusal(503, "text/plain", "").is_none());
        assert!(network_refusal(206, "application/octet-stream", "cloudflare").is_none());
        assert!(network_refusal(404, "application/xml", "cloudflare").is_none());
        assert!(is_tls_interception("invalid peer certificate: UnknownIssuer"));
        assert!(!is_tls_interception("connection reset by peer"));
    }

    #[tokio::test]
    async fn own_sources_only_never_leaves_our_domain() {
        let body = vec![7u8; 50_000];
        let other = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let strict = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap().own_sources_only(true);
        let err = strict.ensure(&spec(&body, vec![other.clone()]), |_, _| {}).await.unwrap_err();
        assert!(err.to_string().contains("no urls in catalog"), "{err}");
        // Negative control: the same source is used without the setting.
        let open = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        assert!(open.ensure(&spec(&body, vec![other]), |_, _| {}).await.is_ok());
    }

    #[test]
    fn sources_are_tried_mirror_first_whatever_the_catalog_says() {
        let up = "https://registry.ollama.ai/v2/library/x/blobs/sha256:ab".to_string();
        let r2 = "https://pub-76f0605cccd4432aa5bbe39921fede4b.r2.dev/models/x.gguf".to_string();
        let ours = "https://data.meshkore.com/models/x.gguf".to_string();
        let lookalike = "https://data.meshkore.com.evil.test/models/x.gguf".to_string();
        let order = source_order(&[up.clone(), lookalike.clone(), r2.clone(), ours.clone()]);
        assert_eq!(order, vec![ours.clone(), r2.clone(), up.clone(), lookalike.clone()]);
        assert_eq!((source_label(&ours), source_label(&r2), source_label(&up)), ("mirror", "mirror-r2dev", "upstream"));
        // Negative control: catalog order alone would have tried upstream first.
        assert_ne!(vec![up, lookalike, r2, ours], order);
    }

    #[test]
    fn prune_keeps_the_model_in_use_and_one_smaller_reserve() {
        let dir = tempfile::tempdir().unwrap();
        for (id, n) in [("old-27b", 3000usize), ("new-35b", 5000), ("half", 10)] {
            std::fs::create_dir_all(dir.path().join(id)).unwrap();
            std::fs::write(dir.path().join(id).join("m.gguf"), vec![0u8; n]).unwrap();
        }
        std::fs::write(dir.path().join("half").join("x.gguf.part"), b"p").unwrap();
        std::fs::write(dir.path().join("loose.gguf"), b"not a model folder").unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();

        let report = disk_report(dir.path());
        assert_eq!(report.models.len(), 3);
        assert!(report.models.iter().any(|m| m.id == "half" && m.partial));
        assert!(report.free_bytes.is_some());

        let removed: Vec<String> = store.prune("new-35b").into_iter().map(|m| m.id).collect();
        assert_eq!(removed, vec!["half".to_string()], "the partial goes; the smaller complete one is the reserve");
        assert!(dir.path().join("new-35b/m.gguf").is_file());
        assert!(dir.path().join("old-27b/m.gguf").is_file(), "reserve kept (POOL69)");
        assert!(dir.path().join("loose.gguf").is_file(), "loose files are not ours to remove");
        assert_eq!(disk_report(dir.path()).models.len(), 2);
        // Serving the smaller one keeps the bigger as its reserve.
        let removed: Vec<String> = store.prune("old-27b").into_iter().map(|m| m.id).collect();
        assert!(removed.is_empty());
    }

    #[test]
    fn the_hub_keep_list_replaces_the_own_reserve_and_spares_what_is_in_use() {
        let dir = tempfile::tempdir().unwrap();
        for (id, n) in [("big-125b", 9000usize), ("main-35b", 5000), ("next", 4000), ("busy", 10), ("old", 3000)] {
            std::fs::create_dir_all(dir.path().join(id)).unwrap();
            std::fs::write(dir.path().join(id).join("m.gguf"), vec![0u8; n]).unwrap();
        }
        std::fs::write(dir.path().join("busy").join("x.gguf.part"), b"p").unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let ids = |v: Vec<StoredModel>| { let mut v: Vec<String> = v.into_iter().map(|m| m.id).collect(); v.sort(); v };

        // A third name is past the cap and goes too; the download in use stays.
        let removed = ids(store.set_keep(&["main-35b".into(), "next".into(), "old".into()], &["busy".into()]));
        assert_eq!(removed, vec!["big-125b".to_string(), "old".to_string()]);
        for id in ["main-35b", "next", "busy"] {
            assert!(dir.path().join(id).is_dir(), "{id} kept");
        }
        // Negative control: without the list, the node's own reserve is the biggest other model.
        assert_eq!(pick_reserve(&stored_models(dir.path()), "main-35b", None).map(|m| m.id.as_str()), Some("next"));
        // From now on prune keeps the hub's list, not its own reserve: the
        // finished download is not in it and goes; the role's model stays.
        assert_eq!(ids(store.prune("next")), vec!["busy".to_string()]);
        assert!(dir.path().join("main-35b").is_dir() && dir.path().join("next").is_dir());
        // The role's own model is never removed, even outside the list.
        std::fs::create_dir_all(dir.path().join("role")).unwrap();
        std::fs::write(dir.path().join("role").join("m.gguf"), vec![0u8; 100]).unwrap();
        assert!(store.prune("role").is_empty());
    }

    /// A model in `parts` files named like a llama.cpp split, served at
    /// `/<name>` by `serve_files`.
    fn split_spec(id: &str, prefix: &str, parts: &[&[u8]], base: Option<&str>) -> ModelSpec {
        let n = parts.len();
        let mut m = spec(parts[0], vec![]);
        m.id = id.into();
        m.files = parts
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let name = format!("{prefix}-{:05}-of-{n:05}.gguf", i + 1);
                ModelFile {
                    urls: base.map(|u| vec![format!("{u}/{name}")]).unwrap_or_default(),
                    name,
                    bytes: b.len() as u64,
                    sha256: hex::encode(Sha256::digest(b)),
                }
            })
            .collect();
        m
    }

    async fn serve_files(files: Vec<(String, Vec<u8>)>) -> String {
        type Files = Arc<HashMap<String, Vec<u8>>>;
        async fn handler(State(f): State<Files>, axum::extract::Path(name): axum::extract::Path<String>) -> axum::response::Response {
            match f.get(&name) {
                Some(b) => (StatusCode::OK, b.clone()).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        let files: Files = Arc::new(files.into_iter().collect());
        let app = axum::Router::new().route("/{name}", axum::routing::get(handler)).with_state(files);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    /// A split GGUF lands part by part in one folder, the first part is the
    /// entry. An override for one part is not used: llama.cpp would not
    /// find it beside the others.
    #[tokio::test]
    async fn a_split_model_lands_side_by_side() {
        let parts: [&[u8]; 3] = [b"head part", &[7u8; 5000], &[9u8; 3000]];
        let base = serve_files(
            parts.iter().enumerate().map(|(i, b)| (format!("m-{:05}-of-00003.gguf", i + 1), b.to_vec())).collect(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let stray = dir.path().join("stray.gguf");
        std::fs::write(&stray, parts[1]).unwrap();
        let store = ModelStore::new(
            dir.path().join("models"),
            HashMap::from([("m-00002-of-00003.gguf".to_string(), stray)]),
        )
        .unwrap();
        let model = split_spec("split", "m", &parts, Some(&base));
        Catalog::from_models(vec![model.clone()]).unwrap();
        let paths = store.ensure_all(&model, |_, _| {}).await.unwrap();
        let folder = dir.path().join("models/split");
        assert_eq!(paths, (1..=3).map(|i| folder.join(format!("m-{i:05}-of-00003.gguf"))).collect::<Vec<_>>());
        assert_eq!(store.ensure(&model, |_, _| {}).await.unwrap(), paths[0]);
        assert_eq!(std::fs::read(&paths[2]).unwrap(), parts[2]);
    }

    /// Two quants share their last file byte for byte: the second finds it
    /// under the first's folder and links it, with no source of its own,
    /// and pruning the first keeps it. Negative control: different bytes
    /// under the same role are not taken.
    #[tokio::test]
    async fn a_file_two_models_share_is_downloaded_once() {
        let table = vec![5u8; 4000];
        let a_parts: [&[u8]; 2] = [b"quant a", &table];
        let base = serve_files(vec![
            ("a-00001-of-00002.gguf".into(), a_parts[0].to_vec()),
            ("a-00002-of-00002.gguf".into(), table.clone()),
            ("b-00001-of-00002.gguf".into(), b"quant b".to_vec()),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        store.ensure_all(&split_spec("qa", "a", &a_parts, Some(&base)), |_, _| {}).await.unwrap();

        let mut b = split_spec("qb", "b", &[b"quant b", &table], Some(&base));
        b.files[1].urls.clear(); // no source for the shared part
        let paths = store.ensure_all(&b, |_, _| {}).await.unwrap();
        assert_eq!(paths[1], dir.path().join("qb/b-00002-of-00002.gguf"));
        // qa would stay as qb's reserve; removing it must keep the shared file.
        store.remove_all_but("qb");
        assert!(!dir.path().join("qa").exists());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), table);

        let mut c = split_spec("qc", "c", &[b"quant b", &[6u8; 4000]], Some(&base));
        c.files[1].urls.clear();
        assert!(matches!(store.ensure_all(&c, |_, _| {}).await, Err(ModelError::Unavailable { .. })));
    }

    /// A model that is on disk needs no room; one that is not, and is
    /// larger than any disk, does not fit. Negative control for the
    /// worker that skips its local copy when the disk cannot hold it.
    #[tokio::test]
    async fn room_for_counts_only_what_is_missing() {
        let body = vec![3u8; 2000];
        let url = serve(Arc::new(body.clone())).await;
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let model = spec(&body, vec![url]);
        assert_eq!(store.room_for(&model), (2000, true));
        store.ensure(&model, |_, _| {}).await.unwrap();
        assert_eq!(store.room_for(&model), (0, true));
        let mut huge = spec(b"other", vec![]);
        huge.id = "huge".into();
        huge.files[0].bytes = 1 << 60;
        assert_eq!(store.room_for(&huge), (1 << 60, false));
    }

    /// POOL43: with too little disk for the new model, the old ones go
    /// before the download when that makes it fit, and stay when it would
    /// not (negative control).
    #[test]
    fn make_room_removes_old_models_only_when_that_is_enough() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("old")).unwrap();
        std::fs::write(dir.path().join("old/m.gguf"), vec![0u8; 4096]).unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let mut new = spec(b"x", vec![]);
        new.id = "new".into();
        new.files[0].bytes = 1000;
        let need = 1000 + SPACE_MARGIN + 1000 / 50;

        assert!(!store.make_room_with(&new, need - 4097, true), "the old model would not free enough");
        assert!(dir.path().join("old/m.gguf").is_file(), "so it stays");
        assert!(!store.make_room_with(&new, need - 4000, false), "a worker never removes before the copy serves");
        assert!(dir.path().join("old/m.gguf").is_file(), "the reserve stays (POOL69)");
        assert!(store.make_room_with(&new, need - 4000, true));
        assert!(!dir.path().join("old").exists(), "it frees enough: it goes before the download");
        assert!(store.make_room_with(&new, need, false), "room already: nothing to do");
    }

    /// The head's prefetch and its role fetch the same model at once: one
    /// download, the other waits and finds it verified (POOL41).
    #[tokio::test]
    async fn two_fetches_of_one_model_download_it_once() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let body = Arc::new(vec![4u8; 200_000]);
        async fn handler(State((b, h)): State<(Arc<Vec<u8>>, Arc<std::sync::atomic::AtomicUsize>)>) -> Vec<u8> {
            h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            b.to_vec()
        }
        let app = axum::Router::new().route("/m", axum::routing::get(handler)).with_state((body.clone(), hits.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/m", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap());
        let model = spec(&body, vec![url]);
        let (a, b) = tokio::join!(store.ensure(&model, |_, _| {}), store.ensure(&model, |_, _| {}));
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn override_with_wrong_content_is_not_used() {
        let body = vec![1u8; 1000];
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.gguf");
        std::fs::write(&fake, vec![2u8; 1000]).unwrap();
        let store = ModelStore::new(
            dir.path().join("models"),
            HashMap::from([("tiny.gguf".to_string(), fake)]),
        )
        .unwrap();
        let model = spec(&body, vec![]);
        assert!(matches!(store.ensure(&model, |_, _| {}).await, Err(ModelError::Unavailable { .. })));
    }

    #[test]
    fn windows_verbatim_paths_compare_as_plain() {
        assert_eq!(plain_path(PathBuf::from(r"\\?\C:\Users\x\.hyverk")), PathBuf::from(r"C:\Users\x\.hyverk"));
        assert_eq!(plain_path(PathBuf::from("/Users/x/.hyverk")), PathBuf::from("/Users/x/.hyverk"));
        // Negative control: a network share keeps its form.
        assert_eq!(plain_path(PathBuf::from(r"\\?\UNC\srv\s")), PathBuf::from(r"\\?\UNC\srv\s"));
    }

    /// The reserve is the biggest smaller model that fits the cap next to
    /// the one in use; nothing when none does (POOL69).
    #[test]
    fn the_reserve_respects_the_owner_cap() {
        let m = |id: &str, bytes: u64, partial: bool| StoredModel { id: id.into(), bytes, partial };
        let stored = vec![m("big", 84, false), m("mid", 30, false), m("small", 10, false), m("part", 20, true)];
        assert_eq!(pick_reserve(&stored, "big", None).map(|m| m.id.as_str()), Some("mid"));
        assert_eq!(pick_reserve(&stored, "big", Some(100)).map(|m| m.id.as_str()), Some("small"));
        assert!(pick_reserve(&stored, "big", Some(90)).is_none(), "nothing fits next to it");
        assert_eq!(pick_reserve(&stored, "small", None).map(|m| m.id.as_str()), Some("big"), "serving the fallback keeps the main model");
        assert_eq!(pick_reserve(&stored, "small", Some(50)).map(|m| m.id.as_str()), Some("mid"), "unless the cap says otherwise");
        assert_eq!(pick_reserve(&stored, "absent", None).map(|m| m.id.as_str()), Some("big"));
    }

    /// The cap is the owner's share of the disk, never past the system's
    /// margin: 10 % of the disk, between 20 and 50 GB.
    #[test]
    fn the_cap_keeps_the_system_margin() {
        let tb = 1_000 * GB;
        assert_eq!(os_margin(tb), 50 * GB, "never more than 50 GB");
        assert_eq!(os_margin(300 * GB), 30 * GB);
        assert_eq!(os_margin(128 * GB), 20 * GB, "never less than 20 GB");
        // 1 TB, 5 %: 50 GB when the disk has room.
        assert_eq!(cap_of(5, 0, 0, 800 * GB, tb), 50 * GB);
        // 90 % on a dedicated machine: still bounded by the margin.
        assert_eq!(cap_of(90, 0, 0, 1_000 * GB, tb), 900 * GB);
        assert_eq!(cap_of(90, 0, 84 * GB, 45 * GB, tb), 79 * GB, "used + free - margin");
        // No choice: the margin alone.
        assert_eq!(cap_of(0, 0, 0, 500 * GB, tb), 450 * GB);
        // pool.toml when the app chose nothing; the app wins otherwise.
        assert_eq!(cap_of(0, 200, 0, 800 * GB, tb), 200 * GB);
        assert_eq!(cap_of(10, 200, 0, 800 * GB, tb), 100 * GB);
        // Negative control: a full disk leaves nothing, whatever the share.
        assert_eq!(cap_of(90, 0, 0, 40 * GB, tb), 0);
    }

    /// A model that does not fit even without the old ones is reported to
    /// the owner (and cleared once it fits).
    #[test]
    fn a_model_that_cannot_fit_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let store = ModelStore::new(dir.path().to_path_buf(), HashMap::new()).unwrap();
        let mut huge = spec(b"x", vec![]);
        huge.id = "huge".into();
        huge.files[0].bytes = 1 << 60;
        assert!(!store.make_room(&huge, true));
        let s = disk_short().expect("reported");
        assert!(s.needs_free_bytes >= 1 << 60 && !s.volume.is_empty() && !s.volume.contains(".hyverk"));
        let small = spec(b"x", vec![]);
        assert!(store.make_room(&small, true));
        assert_eq!(disk_short(), None);
    }
}

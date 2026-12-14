//! Worker weights from the worker's own GGUF instead of the relay (POOL13).
//!
//! When `ggml-rpc-server` runs with `-c`, the head tries
//! `SET_TENSOR_HASH` before every weight tensor above 10 MiB. The hash is a
//! 64-bit FNV-1a of the tensor bytes. On a hit the server reads
//! `<cache>/<hash as %016x>` from its own disk; on a miss the head sends the
//! bytes, which over a hub link means through the relay.
//!
//! The worker holds the same GGUF as the head, since both come from the
//! catalog with the same sha256. So the node indexes its file once:
//! FNV-1a of every tensor above the threshold, mapped to its byte range.
//! The node also sits in the link, between the hub and the loopback server.
//! It reads the head's command stream. When a `SET_TENSOR_HASH` names a
//! tensor in the index, it writes that range as the cache file before
//! passing the command on, so the server hits. The file is removed when the
//! next command arrives. The head waits for the hash reply before sending
//! anything else, so by then the server has read the file. No extra copy of
//! the model stays on disk.
//!
//! A split GGUF is indexed part by part: every part is a GGUF of its own,
//! with tensor offsets relative to its own data section, and the worker's
//! share can sit in any of them (Qwen3.8-Flash-Next keeps nearly all of
//! its layers in the second of four).
//!
//! Framing (llama.cpp b12606, `ggml-rpc.cpp`): every request is
//! `cmd: u8 | size: u64 LE | body: size bytes`. The hash request body is
//! `rpc_tensor | offset: u64 | hash: u64`, so the hash is its last 8 bytes.
//! A wrong size or a type this table does not know only costs a miss: an
//! entry is used only when its FNV-1a equals the hash the head computed
//! from the same bytes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, info, warn};

/// `HASH_THRESHOLD` in ggml-rpc.cpp: smaller tensors are always sent.
pub const HASH_THRESHOLD: u64 = 10 * 1024 * 1024;
/// `RPC_CMD_SET_TENSOR_HASH` in ggml-rpc.cpp (b12606 and b12977).
const CMD_SET_TENSOR_HASH: u8 = 7;
/// A hash request is a few hundred bytes; anything bigger is not one.
const MAX_HASH_REQ: u64 = 4096;
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const INDEX_MAGIC: &[u8; 8] = b"HYVRPCI1";

pub fn fnv1a(mut hash: u64, data: &[u8]) -> u64 {
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// (elements per block, bytes per block) of a ggml type, from ggml.c.
fn type_traits(t: u32) -> Option<(u64, u64)> {
    Some(match t {
        0 => (1, 4),      // F32
        1 => (1, 2),      // F16
        2 => (32, 18),    // Q4_0
        3 => (32, 20),    // Q4_1
        6 => (32, 22),    // Q5_0
        7 => (32, 24),    // Q5_1
        8 => (32, 34),    // Q8_0
        9 => (32, 36),    // Q8_1
        10 => (256, 84),  // Q2_K
        11 => (256, 110), // Q3_K
        12 => (256, 144), // Q4_K
        13 => (256, 176), // Q5_K
        14 => (256, 210), // Q6_K
        15 => (256, 292), // Q8_K
        16 => (256, 66),  // IQ2_XXS
        17 => (256, 74),  // IQ2_XS
        18 => (256, 98),  // IQ3_XXS
        19 => (256, 50),  // IQ1_S
        20 => (32, 18),   // IQ4_NL
        21 => (256, 110), // IQ3_S
        22 => (256, 82),  // IQ2_S
        23 => (256, 136), // IQ4_XS
        24 => (1, 1),     // I8
        25 => (1, 2),     // I16
        26 => (1, 4),     // I32
        27 => (1, 8),     // I64
        28 => (1, 8),     // F64
        29 => (256, 56),  // IQ1_M
        30 => (1, 2),     // BF16
        34 => (256, 54),  // TQ1_0
        35 => (256, 66),  // TQ2_0
        39 => (32, 17),   // MXFP4
        _ => return None,
    })
}

/// Hash of a tensor's bytes -> its byte range in the GGUF file.
#[derive(Debug, Default, PartialEq)]
pub struct TensorIndex {
    pub ranges: HashMap<u64, (u64, u64)>,
}

struct Gguf<R> {
    r: R,
}

impl<R: Read> Gguf<R> {
    fn u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.r.read_exact(&mut b)?;
        Ok(b[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.r.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> io::Result<u64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn skip(&mut self, n: u64) -> io::Result<()> {
        let got = io::copy(&mut (&mut self.r).take(n), &mut io::sink())?;
        if got != n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
    fn string(&mut self) -> io::Result<String> {
        let n = self.u64()?;
        if n > 1 << 20 {
            return Err(bad("string too long"));
        }
        let mut b = vec![0u8; n as usize];
        self.r.read_exact(&mut b)?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }
    /// Skip a value of GGUF type `t`; returns it when it is an integer.
    fn value(&mut self, t: u32) -> io::Result<Option<u64>> {
        Ok(match t {
            0 | 1 | 7 => Some(self.u8()? as u64),
            2 | 3 => {
                let mut b = [0u8; 2];
                self.r.read_exact(&mut b)?;
                Some(u16::from_le_bytes(b) as u64)
            }
            4 | 5 => Some(self.u32()? as u64),
            6 => {
                self.skip(4)?;
                None
            }
            10 | 11 => Some(self.u64()?),
            12 => {
                self.skip(8)?;
                None
            }
            8 => {
                let n = self.u64()?;
                self.skip(n)?;
                None
            }
            9 => {
                let et = self.u32()?;
                let n = self.u64()?;
                for _ in 0..n {
                    self.value(et)?;
                }
                None
            }
            _ => return Err(bad("unknown GGUF value type")),
        })
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Byte ranges (absolute file offset, size) of every tensor above `min`.
pub fn tensor_ranges(path: &Path, min: u64) -> io::Result<Vec<(u64, u64)>> {
    Ok(tensor_infos(path, min)?.into_iter().map(|(_, s, l)| (s, l)).collect())
}

/// Name and byte range of every tensor above `min`.
pub fn tensor_infos(path: &Path, min: u64) -> io::Result<Vec<(String, u64, u64)>> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut g = Gguf { r: BufReader::new(file) };
    let mut magic = [0u8; 4];
    g.r.read_exact(&mut magic)?;
    if &magic != b"GGUF" {
        return Err(bad("not a GGUF file"));
    }
    let version = g.u32()?;
    if version < 2 {
        return Err(bad("GGUF v1 is not supported"));
    }
    let n_tensors = g.u64()?;
    let n_kv = g.u64()?;
    let mut alignment = 32u64;
    for _ in 0..n_kv {
        let key = g.string()?;
        let t = g.u32()?;
        let v = g.value(t)?;
        if key == "general.alignment" {
            alignment = v.filter(|a| *a > 0).ok_or_else(|| bad("bad general.alignment"))?;
        }
    }
    let mut infos = Vec::with_capacity(n_tensors.min(1 << 16) as usize);
    for _ in 0..n_tensors {
        let name = g.string()?;
        let n_dims = g.u32()?;
        if n_dims > 8 {
            return Err(bad("tensor with more than 8 dims"));
        }
        let mut elems = 1u64;
        for _ in 0..n_dims {
            elems = elems.checked_mul(g.u64()?).ok_or_else(|| bad("tensor too large"))?;
        }
        let ty = g.u32()?;
        let offset = g.u64()?;
        infos.push((name, elems, ty, offset));
    }
    let pos = g.r.stream_position()?;
    let data_start = pos.div_ceil(alignment) * alignment;
    let mut out = Vec::new();
    for (name, elems, ty, offset) in infos {
        let Some((blck, size)) = type_traits(ty) else { continue };
        if elems % blck != 0 {
            continue;
        }
        let bytes = elems / blck * size;
        let start = data_start + offset;
        if bytes > min && start + bytes <= file_len {
            out.push((name, start, bytes));
        }
    }
    Ok(out)
}

impl TensorIndex {
    /// Hash every tensor above `min` in `path`. Reads the whole file once.
    pub fn build(path: &Path, min: u64) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut buf = vec![0u8; 8 << 20];
        let mut ranges = HashMap::new();
        for (start, len) in tensor_ranges(path, min)? {
            file.seek(SeekFrom::Start(start))?;
            let mut h = FNV_OFFSET;
            let mut left = len;
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                file.read_exact(&mut buf[..n])?;
                h = fnv1a(h, &buf[..n]);
                left -= n as u64;
            }
            ranges.insert(h, (start, len));
        }
        Ok(Self { ranges })
    }

    fn encode(&self, file_len: u64, mtime: u64) -> Vec<u8> {
        let mut v = Vec::with_capacity(32 + self.ranges.len() * 24);
        v.extend_from_slice(INDEX_MAGIC);
        v.extend_from_slice(&file_len.to_le_bytes());
        v.extend_from_slice(&mtime.to_le_bytes());
        v.extend_from_slice(&(self.ranges.len() as u64).to_le_bytes());
        for (h, (s, l)) in &self.ranges {
            v.extend_from_slice(&h.to_le_bytes());
            v.extend_from_slice(&s.to_le_bytes());
            v.extend_from_slice(&l.to_le_bytes());
        }
        v
    }

    fn decode(b: &[u8], file_len: u64, mtime: u64) -> Option<Self> {
        let rd = |i: usize| b.get(i..i + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
        if b.get(..8)? != INDEX_MAGIC || rd(8)? != file_len || rd(16)? != mtime {
            return None;
        }
        let n = rd(24)? as usize;
        if b.len() != 32 + n * 24 {
            return None;
        }
        let ranges = (0..n).map(|i| 32 + i * 24).map(|o| (rd(o).unwrap(), (rd(o + 8).unwrap(), rd(o + 16).unwrap())));
        Some(Self { ranges: ranges.collect() })
    }

    /// The index of `model`, from `<model>.rpcidx` when it matches the
    /// file's size and mtime, else built and saved there.
    pub fn load_or_build(model: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(model)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let idx_path = model.with_extension("rpcidx");
        if let Ok(b) = std::fs::read(&idx_path) {
            if let Some(idx) = Self::decode(&b, meta.len(), mtime) {
                return Ok(idx);
            }
        }
        let started = std::time::Instant::now();
        let idx = Self::build(model, HASH_THRESHOLD)?;
        info!(tensors = idx.ranges.len(), secs = started.elapsed().as_secs(), "RPC tensor index built");
        let tmp = idx_path.with_extension("rpcidx.part");
        std::fs::write(&tmp, idx.encode(meta.len(), mtime))?;
        std::fs::rename(&tmp, &idx_path)?;
        Ok(idx)
    }
}

/// Each machine stores only the layers it loads (POOL71 phase 1).
///
/// A worker that does not hold the model file fetches, when the head asks
/// for a tensor by hash, exactly that tensor's byte range from our mirror
/// (HTTP Range on the model's GGUF), and keeps it under
/// `<models>/<model>/shard/<hash>` for the next start. Which tensors it gets
/// is the head's split; the worker never plans layers itself.
///
/// The map from hash to range comes from `<file>.shards.json`, published
/// next to each GGUF and signed with the release key. Every fetched range
/// must match both the entry's sha256 and the head's FNV-1a, or it is not
/// used and the head sends the bytes itself.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShardIndex {
    /// The GGUF file name, as in the catalog.
    pub file: String,
    /// Its size, as in the catalog.
    pub bytes: u64,
    pub tensors: Vec<ShardEntry>,
    /// The GGUF header (metadata and tensor table), bytes `0..header_len`,
    /// and its SHA-256: a head that holds only its share still reads the
    /// whole header, covered by the same signature (POOL71 phase 2).
    #[serde(default)]
    pub header_len: u64,
    #[serde(default)]
    pub header_sha: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShardEntry {
    /// FNV-1a of the tensor bytes, `%016x`: what the head asks for.
    pub h: String,
    /// Absolute offset in the file.
    pub o: u64,
    /// Length in bytes.
    pub n: u64,
    /// SHA-256 of the tensor bytes, lower-case hex.
    pub s: String,
    /// Tensor name (`blk.12.ffn_up_exps.weight`): which layer it is, so a
    /// worker can fetch its layers before the head asks.
    #[serde(default)]
    pub t: String,
}

/// The shard index of a local GGUF: every tensor with its range, FNV-1a
/// and SHA-256 (the head fetches even the small ones it sends itself,
/// POOL71 phase 2). Reads the file once.
pub fn build_shard_index(path: &Path, file: &str) -> io::Result<ShardIndex> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::metadata(path)?.len();
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 8 << 20];
    let mut tensors = Vec::new();
    for (name, start, len) in tensor_infos(path, 0)? {
        f.seek(SeekFrom::Start(start))?;
        let (mut h, mut sha) = (FNV_OFFSET, Sha256::new());
        let mut left = len;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..n])?;
            h = fnv1a(h, &buf[..n]);
            sha.update(&buf[..n]);
            left -= n as u64;
        }
        tensors.push(ShardEntry { h: format!("{h:016x}"), o: start, n: len, s: hex::encode(sha.finalize()), t: name });
    }
    let header_len = tensors.iter().map(|t| t.o).min().unwrap_or(bytes);
    f.seek(SeekFrom::Start(0))?;
    let mut head = vec![0u8; header_len as usize];
    f.read_exact(&mut head)?;
    let header_sha = hex::encode(Sha256::digest(&head));
    Ok(ShardIndex { file: file.to_string(), bytes, tensors, header_len, header_sha })
}

/// What a head keeps of the model (POOL71 phase 2): its own layers, every
/// tensor outside the layers but the output (unless the output layer is
/// its own), and every tensor below the RPC hash threshold, which it sends
/// to its workers itself.
pub fn head_holds(t: &ShardEntry, mine: &[u32], n_layer: u32) -> bool {
    if t.n <= HASH_THRESHOLD {
        return true;
    }
    match t.t.strip_prefix("blk.").and_then(|r| r.split('.').next()).and_then(|n| n.parse::<u32>().ok()) {
        Some(il) => mine.contains(&il),
        None => !t.t.starts_with("output") || mine.contains(&n_layer),
    }
}

/// Lay out the model under `dir` for a head that holds only `held` of it:
/// each file at its full size but sparse (holes take no disk), its header
/// and the held tensors fetched by range and checked against the signed
/// index. Returns the bytes now present and writes `remote.idx`: one line
/// per tensor the head does not hold, `<name> <size> <fnv1a hex>`, read by
/// the patched engine (LLAMA_RPC_HASH_INDEX).
pub async fn lay_out_head(
    http: &reqwest::Client,
    dir: &Path,
    files: &[(String, ShardIndex)],
    held: impl Fn(&ShardEntry) -> bool,
    progress: impl Fn(u64, u64),
) -> io::Result<(PathBuf, u64)> {
    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};
    tokio::fs::create_dir_all(dir).await?;
    let mut jobs: Vec<(PathBuf, String, u64, u64, String)> = Vec::new();
    let mut remote = String::new();
    for (url, idx) in files {
        let path = dir.join(&idx.file);
        let f = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path)?;
        if f.metadata()?.len() != idx.bytes {
            f.set_len(idx.bytes)?;
        }
        if idx.header_len == 0 || idx.header_sha.len() != 64 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the shard index of {} has no signed header", idx.file)));
        }
        jobs.push((path.clone(), url.clone(), 0, idx.header_len, idx.header_sha.clone()));
        for t in &idx.tensors {
            if held(t) {
                jobs.push((path.clone(), url.clone(), t.o, t.n, t.s.clone()));
            } else {
                remote.push_str(&format!("{} {} {}\n", t.t, t.n, t.h));
            }
        }
    }
    // What is already in place (checked when it was written).
    let have_path = dir.join("have.txt");
    let have: std::collections::HashSet<String> =
        std::fs::read_to_string(&have_path).unwrap_or_default().lines().map(str::to_string).collect();
    let key = |p: &Path, o: u64| format!("{} {o}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let total: u64 = jobs.iter().map(|j| j.3).sum();
    let mut done: u64 = jobs.iter().filter(|j| have.contains(&key(&j.0, j.2))).map(|j| j.3).sum();
    progress(done, total);
    let todo: Vec<_> = jobs.into_iter().filter(|j| !have.contains(&key(&j.0, j.2))).collect();
    let have_file = std::sync::Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&have_path)?);
    let mut fetches = futures_util::stream::iter(todo.into_iter().map(|(path, url, off, len, sha)| {
        let http = http.clone();
        async move {
            let mut last = None;
            for attempt in 0..3u32 {
                if attempt > 0 {
                    tokio::time::sleep(std::time::Duration::from_secs(2 << attempt)).await;
                }
                let r = http.get(&url).header(reqwest::header::RANGE, format!("bytes={}-{}", off, off + len - 1)).send().await;
                let bytes = match r {
                    Ok(r) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => r.bytes().await,
                    Ok(r) => {
                        last = Some(io::Error::other(format!("HTTP {}", r.status())));
                        continue;
                    }
                    Err(e) => {
                        last = Some(io::Error::other(e.to_string()));
                        continue;
                    }
                };
                let bytes = match bytes {
                    Ok(b) => b,
                    Err(e) => {
                        last = Some(io::Error::other(e.to_string()));
                        continue;
                    }
                };
                if bytes.len() as u64 != len || hex::encode(Sha256::digest(&bytes)) != sha {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "a fetched piece does not match its signed index"));
                }
                let p = path.clone();
                tokio::task::spawn_blocking(move || -> io::Result<()> {
                    let mut f = std::fs::OpenOptions::new().write(true).open(&p)?;
                    f.seek(SeekFrom::Start(off))?;
                    f.write_all(&bytes)?;
                    f.sync_data()
                })
                .await
                .map_err(io::Error::other)??;
                return Ok((path, off, len));
            }
            Err(last.unwrap_or_else(|| io::Error::other("fetch failed")))
        }
    }))
    .buffer_unordered(4);
    while let Some(r) = fetches.next().await {
        let (path, off, len) = r?;
        done += len;
        let _ = writeln!(have_file.lock().unwrap(), "{}", key(&path, off));
        progress(done, total);
    }
    let remote_path = dir.join("remote.idx");
    std::fs::write(&remote_path, remote)?;
    let entry = files.first().map(|(_, i)| dir.join(&i.file)).ok_or_else(|| io::Error::other("no files"))?;
    Ok((entry, done))
}

/// The layers devices `first..first + devices` get from llama.cpp's split
/// (b12606 and b12977 alike, `llama_model::load_tensors`, every layer offloaded): with the
/// `-ts` values made cumulative and normalized, layer `il` of
/// `0..=n_layer` (`n_layer` is the output layer) goes to the first device
/// whose cumulative share exceeds `il / (n_layer + 1)`. `split_bytes` are
/// the head's, turned into `-ts` values the way the head does (MiB, at
/// least 1).
///
/// `first..first + devices` are plan positions (head 0, then each remote
/// device); the head passes `-dev` with its own device LAST (it then holds
/// the output layer, see `engine::head_devices`), so the split is walked in
/// that device order and each device mapped back to its plan position.
pub fn layers_for(split_bytes: &[u64], n_layer: u32, first: usize, devices: usize) -> Vec<u32> {
    const MIB: u64 = 1 << 20;
    let n = split_bytes.len();
    let mut in_device_order = split_bytes.to_vec();
    if n > 0 {
        in_device_order.rotate_left(1);
    }
    let ts: Vec<f64> = in_device_order.iter().map(|b| (b / MIB).max(1) as f64).collect();
    let total: f64 = ts.iter().sum();
    let mut acc = 0.0;
    let cum: Vec<f64> = ts
        .iter()
        .map(|t| {
            acc += t;
            acc / total
        })
        .collect();
    let act = f64::from(n_layer) + 1.0;
    (0..=n_layer)
        .filter(|&il| {
            let x = (f64::from(il) / act) as f32 as f64;
            let dev = cum.iter().position(|&c| (c as f32 as f64) > x).unwrap_or(cum.len() - 1);
            (first..first + devices).contains(&((dev + 1) % n))
        })
        .collect()
}

/// The tensors of `layers` in `files`' indexes: `blk.<il>.*`, and the
/// output tensors when the output layer (`n_layer`) is among them.
pub fn tensors_of_layers(files: &[(String, ShardIndex)], layers: &[u32], n_layer: u32) -> Vec<u64> {
    files
        .iter()
        .flat_map(|(_, idx)| idx.tensors.iter())
        .filter(|t| {
            match t.t.strip_prefix("blk.").and_then(|r| r.split('.').next()).and_then(|n| n.parse::<u32>().ok()) {
                Some(il) => layers.contains(&il),
                None => t.t.starts_with("output") && layers.contains(&n_layer),
            }
        })
        .filter_map(|t| u64::from_str_radix(&t.h, 16).ok())
        .collect()
}

/// Layers in the indexes: one more than the highest `blk.<n>`.
pub fn layer_count(files: &[(String, ShardIndex)]) -> Option<u32> {
    files
        .iter()
        .flat_map(|(_, idx)| idx.tensors.iter())
        .filter_map(|t| t.t.strip_prefix("blk.")?.split('.').next()?.parse::<u32>().ok())
        .max()
        .map(|m| m + 1)
}

/// Where a worker fetches the tensors it does not hold (POOL71).
pub struct Remote {
    http: reqwest::Client,
    /// `<models>/<model>/shard`: what this machine keeps.
    dir: PathBuf,
    /// hash -> (url of the file, offset, length, sha256).
    tensors: HashMap<u64, (String, u64, u64, String)>,
}

impl Remote {
    /// `files`: each model file's mirror URL with its verified index.
    pub fn new(http: reqwest::Client, dir: PathBuf, files: &[(String, ShardIndex)]) -> Self {
        let mut tensors = HashMap::new();
        for (url, idx) in files {
            for t in &idx.tensors {
                if let Ok(h) = u64::from_str_radix(&t.h, 16) {
                    tensors.insert(h, (url.clone(), t.o, t.n, t.s.clone()));
                }
            }
        }
        Self { http, dir, tensors }
    }

    pub fn len_of(&self, hash: u64) -> Option<u64> {
        self.tensors.get(&hash).map(|t| t.2)
    }

    /// The stored tensor for `hash`, fetched first when missing. `None`
    /// when the index does not name it.
    async fn stored(&self, hash: u64) -> io::Result<Option<PathBuf>> {
        use sha2::{Digest, Sha256};
        use futures_util::StreamExt;
        let Some((url, start, len, sha)) = self.tensors.get(&hash) else { return Ok(None) };
        let path = self.dir.join(format!("{hash:016x}"));
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == *len) {
            return Ok(Some(path));
        }
        tokio::fs::create_dir_all(&self.dir).await?;
        let tmp = path.with_extension("part");
        let mut last = None;
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2 << attempt)).await;
            }
            let r = self
                .http
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={}-{}", start, start + len - 1))
                .send()
                .await;
            let r = match r {
                Ok(r) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => r,
                Ok(r) => {
                    last = Some(io::Error::other(format!("{url}: HTTP {}", r.status())));
                    continue;
                }
                Err(e) => {
                    last = Some(io::Error::other(e.to_string()));
                    continue;
                }
            };
            let mut out = tokio::fs::File::create(&tmp).await?;
            let (mut h, mut s, mut got) = (FNV_OFFSET, Sha256::new(), 0u64);
            let mut stream = r.bytes_stream();
            let mut broken = None;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(c) => {
                        got += c.len() as u64;
                        if got > *len {
                            broken = Some(io::Error::other("more bytes than the range"));
                            break;
                        }
                        h = fnv1a(h, &c);
                        s.update(&c);
                        out.write_all(&c).await?;
                    }
                    Err(e) => {
                        broken = Some(io::Error::other(e.to_string()));
                        break;
                    }
                }
            }
            out.flush().await?;
            drop(out);
            if let Some(e) = broken {
                last = Some(e);
                continue;
            }
            if got != *len || h != hash || hex::encode(s.finalize()) != *sha {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(io::Error::new(io::ErrorKind::InvalidData, "a fetched tensor does not match its signed index"));
            }
            tokio::fs::rename(&tmp, &path).await?;
            return Ok(Some(path));
        }
        let _ = tokio::fs::remove_file(&tmp).await;
        Err(last.unwrap_or_else(|| io::Error::other("fetch failed")))
    }
}

/// Writes cache files for hits, for one worker generation.
pub struct Seeder {
    /// Every file of the model with its index, in catalog order.
    pub parts: Vec<(PathBuf, TensorIndex)>,
    /// The folder `ggml-rpc-server -c` reads: `$LLAMA_CACHE/rpc`.
    pub cache_dir: PathBuf,
    /// A worker without the model file fetches its tensors (POOL71).
    pub remote: Option<Remote>,
}

impl Seeder {
    /// Index every file of the model (each from its `.rpcidx` when it is
    /// current). A part that cannot be indexed only costs misses.
    pub fn load(files: &[PathBuf], cache_dir: PathBuf) -> io::Result<Self> {
        let mut parts = Vec::with_capacity(files.len());
        let mut last = None;
        for f in files {
            match TensorIndex::load_or_build(f) {
                Ok(idx) => parts.push((f.clone(), idx)),
                Err(e) => {
                    warn!(file = %f.display(), error = %e, "No tensor index for this part; its tensors come over the link");
                    last = Some(e);
                }
            }
        }
        match last {
            Some(e) if parts.is_empty() => Err(e),
            _ => Ok(Self { parts, cache_dir, remote: None }),
        }
    }

    /// A worker without the model file: every tensor comes from `remote`.
    pub fn remote(remote: Remote, cache_dir: PathBuf) -> Self {
        Self { parts: Vec::new(), cache_dir, remote: Some(remote) }
    }

    /// Bytes of the tensor with this hash, wherever it comes from.
    fn len_of(&self, hash: u64) -> u64 {
        self.find(hash).map(|(_, _, l)| l).or_else(|| self.remote.as_ref().and_then(|r| r.len_of(hash))).unwrap_or(0)
    }

    /// The cache file for `hash`: from the local model file, or from this
    /// machine's shard (fetched first if needed), linked into the cache.
    async fn seed_any(self: &Arc<Self>, hash: u64) -> io::Result<Option<PathBuf>> {
        if self.find(hash).is_some() || self.remote.is_none() {
            let s = self.clone();
            return tokio::task::spawn_blocking(move || s.seed(hash)).await.map_err(io::Error::other)?;
        }
        let dst = self.cache_file(hash);
        if dst.exists() {
            return Ok(None);
        }
        let Some(stored) = self.remote.as_ref().expect("checked").stored(hash).await? else { return Ok(None) };
        std::fs::create_dir_all(&self.cache_dir)?;
        // A link: the shard stays when the server is done with the cache
        // file and the caller removes it.
        if std::fs::hard_link(&stored, &dst).is_err() {
            std::fs::copy(&stored, &dst)?;
        }
        Ok(Some(dst))
    }

    /// Fetch `hashes` before the head asks (POOL71), a few at a time;
    /// `progress(done, total)` in bytes. A tensor that fails is left for
    /// the head's request, which fetches it again or sends it.
    pub async fn prefetch(self: &Arc<Self>, hashes: Vec<u64>, progress: impl Fn(u64, u64)) -> u64 {
        use futures_util::StreamExt;
        let Some(remote) = self.remote.as_ref() else { return 0 };
        let total: u64 = hashes.iter().filter_map(|h| remote.len_of(*h)).sum();
        let mut done = 0u64;
        progress(0, total);
        let mut fetches = futures_util::stream::iter(hashes.into_iter().map(|h| async move {
            (h, remote.stored(h).await)
        }))
        .buffer_unordered(4);
        while let Some((h, r)) = fetches.next().await {
            match r {
                Ok(_) => done += remote.len_of(h).unwrap_or(0),
                Err(e) => warn!(hash = %format!("{h:016x}"), error = %e, "Prefetching a tensor failed; the head's request fetches it"),
            }
            progress(done, total);
        }
        done
    }

    /// The file and byte range holding the tensor with this hash.
    fn find(&self, hash: u64) -> Option<(&Path, u64, u64)> {
        self.parts.iter().find_map(|(p, idx)| idx.ranges.get(&hash).map(|&(s, l)| (p.as_path(), s, l)))
    }

    fn cache_file(&self, hash: u64) -> PathBuf {
        self.cache_dir.join(format!("{hash:016x}"))
    }

    /// Writes the cache file for `hash` when the model holds those bytes
    /// and the server does not already have the file. The returned path is
    /// the caller's to remove.
    fn seed(&self, hash: u64) -> io::Result<Option<PathBuf>> {
        let Some((model, start, len)) = self.find(hash) else { return Ok(None) };
        let dst = self.cache_file(hash);
        if dst.exists() {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.cache_dir)?;
        let tmp = dst.with_extension("part");
        let mut src = File::open(model)?;
        src.seek(SeekFrom::Start(start))?;
        let mut out = File::create(&tmp)?;
        let copied = io::copy(&mut src.take(len), &mut out)?;
        out.flush()?;
        if copied != len {
            let _ = std::fs::remove_file(&tmp);
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        std::fs::rename(&tmp, &dst)?;
        Ok(Some(dst))
    }
}

/// Bytes the seeding path wrote locally instead of receiving them.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct SeedStats {
    pub hits: u64,
    pub seeded_bytes: u64,
}

/// Copies the head's command stream from `from` to `to`, seeding the cache
/// before each `SET_TENSOR_HASH` it can serve. Ends when `from` ends.
pub async fn forward_commands<R, W>(mut from: R, mut to: W, seeder: Arc<Seeder>) -> io::Result<SeedStats>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut stats = SeedStats::default();
    let mut pending: Option<PathBuf> = None;
    let result = async {
        loop {
            let mut head = [0u8; 9];
            match from.read_exact(&mut head[..1]).await {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(e) => return Err(e),
            }
            from.read_exact(&mut head[1..]).await?;
            // The head only sends this command after the reply to the
            // previous one, so the server is done with the seeded file.
            if let Some(p) = pending.take() {
                let _ = std::fs::remove_file(p);
            }
            let cmd = head[0];
            let size = u64::from_le_bytes(head[1..].try_into().unwrap());
            if cmd == CMD_SET_TENSOR_HASH && (16..=MAX_HASH_REQ).contains(&size) {
                let mut body = vec![0u8; size as usize];
                from.read_exact(&mut body).await?;
                let hash = u64::from_le_bytes(body[body.len() - 8..].try_into().unwrap());
                match seeder.seed_any(hash).await {
                    Ok(Some(path)) => {
                        stats.hits += 1;
                        stats.seeded_bytes += seeder.len_of(hash);
                        pending = Some(path);
                    }
                    Ok(None) => {}
                    Err(e) => warn!(error = %e, "Seeding a tensor failed; it comes over the link"),
                }
                to.write_all(&head).await?;
                to.write_all(&body).await?;
            } else {
                to.write_all(&head).await?;
                let copied = tokio::io::copy(&mut (&mut from).take(size), &mut to).await?;
                if copied != size {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            to.flush().await?;
        }
    }
    .await;
    if let Some(p) = pending.take() {
        let _ = std::fs::remove_file(p);
    }
    let _ = to.shutdown().await;
    debug!(hits = stats.hits, seeded = stats.seeded_bytes, "RPC command stream ended");
    result.map(|_| stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    /// A GGUF v3 with one KV (alignment 32) and the given F32 tensors.
    fn write_gguf(path: &Path, tensors: &[Vec<f32>]) -> Vec<(u64, u64)> {
        let mut h = Vec::new();
        h.extend_from_slice(b"GGUF");
        h.extend_from_slice(&3u32.to_le_bytes());
        h.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
        h.extend_from_slice(&1u64.to_le_bytes());
        let key = b"general.alignment";
        h.extend_from_slice(&(key.len() as u64).to_le_bytes());
        h.extend_from_slice(key);
        h.extend_from_slice(&4u32.to_le_bytes());
        h.extend_from_slice(&32u32.to_le_bytes());
        let mut off = 0u64;
        let mut offs = Vec::new();
        for (i, t) in tensors.iter().enumerate() {
            let name = format!("t{i}");
            h.extend_from_slice(&(name.len() as u64).to_le_bytes());
            h.extend_from_slice(name.as_bytes());
            h.extend_from_slice(&1u32.to_le_bytes());
            h.extend_from_slice(&(t.len() as u64).to_le_bytes());
            h.extend_from_slice(&0u32.to_le_bytes());
            h.extend_from_slice(&off.to_le_bytes());
            offs.push(off);
            off += (t.len() as u64 * 4).div_ceil(32) * 32;
        }
        let data_start = (h.len() as u64).div_ceil(32) * 32;
        h.resize(data_start as usize, 0);
        let mut ranges = Vec::new();
        for (t, o) in tensors.iter().zip(offs) {
            h.resize((data_start + o) as usize, 0);
            for x in t {
                h.extend_from_slice(&x.to_le_bytes());
            }
            ranges.push((data_start + o, t.len() as u64 * 4));
        }
        std::fs::write(path, h).unwrap();
        ranges
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hyverk-seed-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn frame(cmd: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![cmd];
        v.extend_from_slice(&(body.len() as u64).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn fnv_matches_reference() {
        assert_eq!(fnv1a(FNV_OFFSET, b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a(FNV_OFFSET, b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a(FNV_OFFSET, b"foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn index_finds_tensor_ranges_and_round_trips() {
        let d = tmpdir("index");
        let model = d.join("m.gguf");
        let a: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        let b: Vec<f32> = (0..37).map(|i| -(i as f32)).collect();
        let ranges = write_gguf(&model, &[a.clone(), b]);
        assert_eq!(tensor_ranges(&model, 0).unwrap(), ranges);
        // Only tensors above the threshold are indexed.
        assert_eq!(tensor_ranges(&model, 200).unwrap(), vec![ranges[0]]);

        let idx = TensorIndex::build(&model, 0).unwrap();
        let bytes: Vec<u8> = a.iter().flat_map(|x| x.to_le_bytes()).collect();
        assert_eq!(idx.ranges.get(&fnv1a(FNV_OFFSET, &bytes)), Some(&ranges[0]));

        let enc = idx.encode(10, 20);
        assert_eq!(TensorIndex::decode(&enc, 10, 20), Some(TensorIndex { ranges: idx.ranges.clone() }));
        assert_eq!(TensorIndex::decode(&enc, 11, 20), None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[tokio::test]
    async fn hash_request_is_seeded_then_removed_and_stream_is_unchanged() {
        let d = tmpdir("stream");
        let model = d.join("m.gguf");
        let a: Vec<f32> = (0..512).map(|i| (i * 3) as f32).collect();
        write_gguf(&model, &[a.clone()]);
        let bytes: Vec<u8> = a.iter().flat_map(|x| x.to_le_bytes()).collect();
        let hash = fnv1a(FNV_OFFSET, &bytes);
        let cache = d.join("rpc");
        let seeder = Arc::new(Seeder { parts: vec![(model.clone(), TensorIndex::build(&model, 0).unwrap())], cache_dir: cache.clone(), remote: None });

        let mut req = vec![0u8; 100]; // rpc_tensor and offset; contents do not matter here
        req.extend_from_slice(&hash.to_le_bytes());
        let miss = {
            let mut r = vec![0u8; 100];
            r.extend_from_slice(&0x1234u64.to_le_bytes());
            r
        };
        let mut input = frame(14, &[1, 2, 3]); // HELLO
        input.extend(frame(CMD_SET_TENSOR_HASH, &req));
        input.extend(frame(6, &vec![9u8; 50_000])); // SET_TENSOR with data
        input.extend(frame(CMD_SET_TENSOR_HASH, &miss));

        let (mut head, link) = duplex(1 << 20);
        let (srv_in, mut server) = duplex(1 << 20);
        let task = tokio::spawn(forward_commands(link, srv_in, seeder));

        head.write_all(&input[..9 + 3 + 9 + req.len()]).await.unwrap();
        // The server sees HELLO and the hash request, and the file is there.
        let mut got = vec![0u8; 9 + 3 + 9 + req.len()];
        server.read_exact(&mut got).await.unwrap();
        assert_eq!(got, input[..got.len()]);
        let file = cache.join(format!("{hash:016x}"));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        head.write_all(&input[got.len()..]).await.unwrap();
        drop(head);
        let mut rest = Vec::new();
        server.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, input[got.len()..]);
        let stats = task.await.unwrap().unwrap();
        assert_eq!(stats, SeedStats { hits: 1, seeded_bytes: bytes.len() as u64 });
        assert!(!file.exists(), "seeded file removed once the next command came");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A split model: the tensor the head asks for sits in the second
    /// part, and is seeded from there. Negative control: an index of the
    /// first part alone (what the worker built before split support, from
    /// the entry file) misses it, and the tensor would cross the relay.
    #[test]
    fn a_split_model_is_indexed_across_its_parts() {
        let d = tmpdir("split");
        let first = d.join("m-00001-of-00002.gguf");
        let second = d.join("m-00002-of-00002.gguf");
        write_gguf(&first, &[]);
        // Above HASH_THRESHOLD, as the head only asks for those.
        let w: Vec<f32> = (0..(HASH_THRESHOLD / 4 + 1000) as u32).map(|i| (i % 9973) as f32).collect();
        let ranges = write_gguf(&second, std::slice::from_ref(&w));
        let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let hash = fnv1a(FNV_OFFSET, &bytes);

        let seeder = Seeder::load(&[first.clone(), second.clone()], d.join("rpc")).unwrap();
        assert_eq!(seeder.find(hash), Some((second.as_path(), ranges[0].0, ranges[0].1)));
        let file = seeder.seed(hash).unwrap().expect("a hit");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(second.with_extension("rpcidx").is_file(), "each part keeps its own index");

        let first_only = Seeder::load(&[first], d.join("rpc2")).unwrap();
        assert_eq!(first_only.find(hash), None);
        let _ = std::fs::remove_dir_all(d);
    }

    /// POOL71: a worker fetches exactly the tensor the head asks for, by
    /// range, keeps it, and links it into the cache; a range whose bytes
    /// differ from the signed index is refused (negative control).
    #[tokio::test]
    async fn a_worker_fetches_only_the_tensor_asked_and_refuses_a_tampered_one() {
        use axum::extract::State;
        use axum::http::{HeaderMap, StatusCode};
        let dir = tmpdir("remote");
        let model = dir.join("m.gguf");
        let big = |v: f32| vec![v; 2_800_000];
        write_gguf(&model, &[big(1.0), big(2.0)]);
        let idx = build_shard_index(&model, "m.gguf").unwrap();
        assert_eq!(idx.tensors.len(), 2);
        assert!(idx.tensors.iter().all(|t| t.n > HASH_THRESHOLD));
        let bytes = Arc::new(std::fs::read(&model).unwrap());
        async fn serve(State((b, tamper)): State<(Arc<Vec<u8>>, bool)>, h: HeaderMap) -> (StatusCode, Vec<u8>) {
            let r = h.get("range").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("bytes=").to_string();
            let (a, z) = r.split_once('-').unwrap();
            let (a, z): (usize, usize) = (a.parse().unwrap(), z.parse().unwrap());
            let mut out = b[a..=z].to_vec();
            if tamper {
                out[0] ^= 1;
            }
            (StatusCode::PARTIAL_CONTENT, out)
        }
        for tamper in [false, true] {
            let app = axum::Router::new().route("/m.gguf", axum::routing::get(serve)).with_state((bytes.clone(), tamper));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/m.gguf", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let shard = dir.join(format!("shard-{tamper}"));
            let cache = dir.join(format!("cache-{tamper}"));
            let remote = Remote::new(reqwest::Client::new(), shard.clone(), &[(url, idx.clone())]);
            let seeder = Arc::new(Seeder::remote(remote, cache.clone()));
            let first = u64::from_str_radix(&idx.tensors[0].h, 16).unwrap();
            let got = seeder.seed_any(first).await;
            if tamper {
                assert!(got.is_err(), "tampered bytes are refused");
                assert!(std::fs::read_dir(&shard).map_or(0, |d| d.count()) == 0, "nothing kept");
                continue;
            }
            let path = got.unwrap().expect("seeded");
            let want = &bytes[idx.tensors[0].o as usize..(idx.tensors[0].o + idx.tensors[0].n) as usize];
            assert_eq!(std::fs::read(&path).unwrap(), want, "the cache file holds the tensor");
            assert_eq!(std::fs::read_dir(&shard).unwrap().count(), 1, "only the tensor asked for is stored");
            std::fs::remove_file(&path).unwrap();
            assert!(shard.join(format!("{first:016x}")).is_file(), "kept for the next start");
            assert_eq!(seeder.seed_any(0xdead).await.unwrap(), None, "an unknown hash is a miss");
        }
    }


    /// POOL71: a worker computes its layers the way llama.cpp splits them.
    /// Three devices at 50/25/25 of a 48-layer model (49 with the output),
    /// passed to llama.cpp with the head LAST: the first worker gets layers
    /// 0..11, the second 12..24, the head the rest and the output.
    /// Negative control: other devices get none of a worker's layers.
    #[test]
    fn a_worker_knows_its_layers_from_the_split() {
        let g = 1u64 << 30;
        let split = [20 * g, 10 * g, 10 * g];
        let head = layers_for(&split, 48, 0, 1);
        let w1 = layers_for(&split, 48, 1, 1);
        let w2 = layers_for(&split, 48, 2, 1);
        assert_eq!(w1.first(), Some(&0));
        assert_eq!(*w1.last().unwrap() + 1, *w2.first().unwrap(), "contiguous");
        assert_eq!(*w2.last().unwrap() + 1, *head.first().unwrap(), "contiguous");
        assert_eq!(head.last(), Some(&48), "the head holds the output");
        assert_eq!(head.len() + w1.len() + w2.len(), 49, "every layer once");
        assert!((24..=25).contains(&head.len()) && (12..=13).contains(&w1.len()));
        assert!(w1.iter().all(|l| !head.contains(l) && !w2.contains(l)));
        let idx = ShardIndex {
            file: "f".into(),
            bytes: 1,
            header_len: 0,
            header_sha: String::new(),
            tensors: vec![
                ShardEntry { h: "01".into(), o: 0, n: 1, s: String::new(), t: format!("blk.{}.ffn.weight", w1[0]) },
                ShardEntry { h: "02".into(), o: 0, n: 1, s: String::new(), t: "blk.0.ffn.weight".into() },
                ShardEntry { h: "03".into(), o: 0, n: 1, s: String::new(), t: "output.weight".into() },
            ],
        };
        let files = vec![("u".to_string(), idx)];
        assert_eq!(tensors_of_layers(&files, &w1, 48), vec![1, 2], "w1 holds layer 0 now");
        assert_eq!(tensors_of_layers(&files, &head, 48), vec![3], "the output goes with the head");
        assert_eq!(layer_count(&files), Some(w1[0] + 1), "one more than the highest blk");
    }


    /// POOL71 phase 2: a head lays out the model sparse, with the header
    /// and the tensors it holds checked against the signed index, lists
    /// the others for the engine, and fetches nothing twice. Negative
    /// control: a tampered range is refused.
    #[tokio::test]
    async fn a_head_lays_out_only_its_share() {
        use axum::extract::State;
        use axum::http::{HeaderMap, StatusCode};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tmpdir("head");
        let model = dir.join("m.gguf");
        let big = |v: f32| vec![v; 2_800_000];
        write_gguf(&model, &[big(1.0), big(2.0)]);
        let mut idx = build_shard_index(&model, "m.gguf").unwrap();
        idx.tensors[0].t = "blk.0.ffn.weight".into();
        idx.tensors[1].t = "blk.1.ffn.weight".into();
        let bytes = Arc::new(std::fs::read(&model).unwrap());
        async fn serve(State((b, tamper, hits)): State<(Arc<Vec<u8>>, bool, Arc<AtomicUsize>)>, h: HeaderMap) -> (StatusCode, Vec<u8>) {
            hits.fetch_add(1, Ordering::SeqCst);
            let r = h.get("range").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("bytes=").to_string();
            let (a, z) = r.split_once('-').unwrap();
            let (a, z): (usize, usize) = (a.parse().unwrap(), z.parse().unwrap());
            let mut out = b[a..=z].to_vec();
            if tamper {
                let last = out.len() - 1;
                out[last] ^= 1;
            }
            (StatusCode::PARTIAL_CONTENT, out)
        }
        for tamper in [false, true] {
            let hits = Arc::new(AtomicUsize::new(0));
            let app = axum::Router::new().route("/m.gguf", axum::routing::get(serve)).with_state((bytes.clone(), tamper, hits.clone()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/m.gguf", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let out = dir.join(format!("head-{tamper}"));
            let files = vec![(url, idx.clone())];
            let held = |t: &ShardEntry| head_holds(t, &[0], 2);
            let r = lay_out_head(&reqwest::Client::new(), &out, &files, held, |_, _| {}).await;
            if tamper {
                assert!(r.is_err(), "tampered pieces are refused");
                continue;
            }
            let (entry, _) = r.unwrap();
            let laid = std::fs::read(&entry).unwrap();
            assert_eq!(laid.len(), bytes.len(), "full logical size");
            let h = idx.header_len as usize;
            assert_eq!(&laid[..h], &bytes[..h], "the header");
            let (t0, t1) = (&idx.tensors[0], &idx.tensors[1]);
            assert_eq!(&laid[t0.o as usize..(t0.o + t0.n) as usize], &bytes[t0.o as usize..(t0.o + t0.n) as usize], "its own layer");
            assert!(laid[t1.o as usize..(t1.o + t1.n) as usize].iter().all(|b| *b == 0), "the other layer is a hole");
            let remote = std::fs::read_to_string(out.join("remote.idx")).unwrap();
            assert_eq!(remote, format!("{} {} {}\n", t1.t, t1.n, t1.h));
            let before = hits.load(Ordering::SeqCst);
            lay_out_head(&reqwest::Client::new(), &out, &files, held, |_, _| {}).await.unwrap();
            assert_eq!(hits.load(Ordering::SeqCst), before, "nothing fetched twice");
        }
    }

}

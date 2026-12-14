//! Runs the llama.cpp processes that do the actual model work.
//!
//! - Worker: `ggml-rpc-server` exposes this machine's GPU to the head.
//! - Head: `llama-server` loads the GGUF, spreads layers over its own GPU
//!   and the workers, and serves the OpenAI-compatible API.
//!
//! Processes run at low CPU priority so the owner's own work comes first,
//! write their output to `logs/engine-*.log`, and get SIGTERM with a grace
//! period before a hard kill. The head's API key goes through a 0600 file,
//! not argv, so other local users cannot read it from the process list.

use hyverk_pool::MIB;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};
use tracing::{info, warn};

#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(10);
/// llama.cpp KV cache in q8_0 halves its memory against f16 with no
/// measurable quality loss on these models.
const KV_CACHE_TYPE: &str = "q8_0";

#[derive(Debug, Clone)]
pub struct Binaries {
    pub server: PathBuf,
    pub rpc: PathBuf,
    /// The llama.cpp build number of these engines (POOL15), when it could
    /// be read: the hub plans a copy only from nodes on one build.
    pub build: Option<u32>,
}

/// Beside the engines of a packaged build: `<sha256>  <file name>` per
/// line, written by the packaging scripts after signing (POOL33).
pub const PINS_FILE: &str = "SHA256SUMS";
/// Written by the packaging scripts beside the engines: its presence marks
/// a packaged build.
const VERSION_FILE: &str = "VERSION";

impl Binaries {
    /// Our patched llama.cpp (POOL71 phase 2): a head that holds only its
    /// share. The packaging scripts write `MESHKORE_PATCHES` beside the
    /// engines naming each patch; stock builds have none.
    pub fn holds_share_only(&self) -> bool {
        self.server
            .parent()
            .and_then(|d| std::fs::read_to_string(d.join("MESHKORE_PATCHES")).ok())
            .is_some_and(|p| p.lines().any(|l| l.trim() == "rpc-hash-index"))
    }

    /// Look in `dir` when given, otherwise in the folders an installer puts
    /// the engines in (see [`bundled_dirs`]), then on PATH. The RPC server
    /// is called `ggml-rpc-server` in current llama.cpp and `rpc-server` in
    /// older builds.
    ///
    /// A packaged build (its bundled engines folder carries `VERSION`) runs
    /// only the engines it shipped, never one found on PATH, and only when
    /// their SHA-256 match the pins packaged beside them (POOL33, SEC-3). A
    /// build from source may use PATH; pins found beside its engines are
    /// still checked.
    pub fn locate(dir: Option<&Path>) -> Result<Self, String> {
        let packaged = dir.is_none() && bundled_dirs().iter().any(|d| d.join(VERSION_FILE).is_file());
        Self::locate_in(dir, &bundled_dirs(), packaged)
    }

    fn locate_in(dir: Option<&Path>, bundled: &[PathBuf], packaged: bool) -> Result<Self, String> {
        let dirs: Vec<PathBuf> = match dir {
            Some(d) => vec![d.to_path_buf()],
            None => bundled.to_vec(),
        };
        let use_path = !packaged;
        let find = |names: &[&str]| -> Option<PathBuf> {
            for name in names {
                let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
                for d in &dirs {
                    let p = d.join(&exe);
                    if p.is_file() {
                        return Some(p);
                    }
                }
                if let Some(paths) = std::env::var_os("PATH").filter(|_| use_path) {
                    for d in std::env::split_paths(&paths) {
                        let p = d.join(&exe);
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
            None
        };
        let server = find(&["llama-server"]).ok_or("llama-server not found (set node.pool.engine_dir)")?;
        let rpc = find(&["ggml-rpc-server", "rpc-server"])
            .ok_or("ggml-rpc-server not found; build llama.cpp with -DGGML_RPC=ON")?;
        for exe in [&server, &rpc] {
            check_pin(exe, packaged)?;
        }
        let build = engine_build(&server);
        Ok(Self { server, rpc, build })
    }
}

/// The build number of the engine at `server` (POOL15): the packaging
/// scripts write it to `VERSION` beside the engines (`b12977`); a source
/// build is asked with `--version`.
fn engine_build(server: &Path) -> Option<u32> {
    let dir = server.parent().unwrap_or(Path::new("."));
    if let Some(b) = std::fs::read_to_string(dir.join(VERSION_FILE)).ok().and_then(|t| parse_build(&t)) {
        return Some(b);
    }
    let out = std::process::Command::new(server)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let b = parse_build(&text);
    if b.is_none() {
        warn!("Could not read the engine's build number");
    }
    b
}

/// `b12977` (a `VERSION` file), `version: 1.1.1 (build 12977, commit ...)`
/// (current `--version`) or `version: 12606 (abcdef0)` (older builds).
pub fn parse_build(text: &str) -> Option<u32> {
    let digits = |s: &str| -> Option<u32> {
        let n: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        n.parse().ok().filter(|n| *n > 0)
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('b') {
            if let Some(n) = digits(rest).filter(|_| rest.chars().all(|c| c.is_ascii_digit())) {
                return Some(n);
            }
        }
        if let Some(i) = line.find("build ") {
            if let Some(n) = digits(&line[i + 6..]) {
                return Some(n);
            }
        }
        if let Some(rest) = line.strip_prefix("version: ") {
            let word = rest.split_whitespace().next().unwrap_or_default();
            if word.chars().all(|c| c.is_ascii_digit()) {
                if let Some(n) = digits(word) {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// `exe` matches the pin beside it. Required in a packaged build; from
/// source, checked only when a pins file is there.
fn check_pin(exe: &Path, required: bool) -> Result<(), String> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let pins = match std::fs::read_to_string(dir.join(PINS_FILE)) {
        Ok(t) => t,
        Err(_) if !required => return Ok(()),
        Err(_) => return Err(format!("{PINS_FILE} missing beside the engines; reinstall the app")),
    };
    let pinned = pins.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    });
    let Some(pinned) = pinned else {
        return Err(format!("{name} has no pin in {PINS_FILE}; reinstall the app"));
    };
    use sha2::Digest;
    let bytes = std::fs::read(exe).map_err(|e| format!("{name}: {e}"))?;
    let actual = hex::encode(sha2::Sha256::digest(&bytes));
    if actual != pinned {
        warn!(engine = name, "Engine does not match its pin; refusing to run it");
        return Err(format!("{name} does not match the build this app shipped; reinstall the app"));
    }
    Ok(())
}

/// Engine logs past this size are moved to `<log>.1` before the next start
/// (SEC-3): they were opened in append mode and grew for the life of the
/// install.
pub const LOG_MAX_BYTES: u64 = 20 * 1024 * 1024;

/// Keep one previous log of at most [`LOG_MAX_BYTES`] and start a new one.
pub fn rotate_log(path: &Path, max: u64) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > max) {
        let old = path.with_extension("log.1");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(path, &old);
    }
}

/// Where packaged builds keep llama.cpp, relative to this executable:
/// `engines/` beside it (Windows installer, plain folder) and
/// `../Resources/engines` inside a macOS app bundle.
pub fn bundled_dirs() -> Vec<PathBuf> {
    let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return Vec::new();
    };
    vec![exe_dir.join("engines"), exe_dir.join("../Resources/engines"), exe_dir]
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerSpec {
    pub bind: String,
    pub port: u16,
    /// `CUDA0`, or `CUDA0,CPU` when the share has a part in system RAM
    /// (POOL28): the head then sees two devices, in this order.
    pub device: String,
    /// Threads for the CPU device; `None` when there is no CPU part.
    pub cpu_threads: Option<u32>,
}

/// Threads for a CPU share: half the logical cores, so the owner keeps
/// the other half.
pub fn cpu_share_threads() -> u32 {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get() as u32);
    (cores / 2).max(1)
}

/// Empty the RPC server's tensor cache (`$LLAMA_CACHE/rpc`) when it was
/// filled for another model, and mark it as `model`'s. Returns the bytes
/// removed.
pub fn reset_rpc_cache(dir: &Path, model: &str) -> u64 {
    let marker = dir.join(".model");
    match std::fs::read_to_string(&marker) {
        Ok(m) if m.trim() == model => return 0,
        Ok(_) => {}
        // A cache from before the marker existed is taken as this model's:
        // emptying it could throw away the share a worker is receiving now.
        Err(_) => {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(&marker, model);
            return 0;
        }
    }
    let mut freed = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() && p != marker {
                freed += e.metadata().map(|m| m.len()).unwrap_or(0);
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    if freed > 0 {
        tracing::info!(model, freed_gib = freed / (1 << 30), "Cleared another model's tensor cache");
    }
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(&marker, model);
    freed
}

pub fn worker_args(w: &WorkerSpec) -> Vec<String> {
    let mut args = vec![
        "-H".into(),
        w.bind.clone(),
        "-p".into(),
        w.port.to_string(),
        "-d".into(),
        w.device.clone(),
        // Cache received tensors on local disk so a reload of the same model
        // does not stream the weights over the network again.
        "-c".into(),
    ];
    if let Some(t) = w.cpu_threads {
        args.push("-t".into());
        args.push(t.to_string());
    }
    args
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeadSpec {
    pub model_path: PathBuf,
    /// Catalog id the engine reports as `model`, instead of the file path
    /// (which names the host's user).
    pub model_id: String,
    pub bind: String,
    pub port: u16,
    pub api_key_file: PathBuf,
    pub local_device: String,
    /// `host:port` of each worker, in plan order.
    pub peers: Vec<String>,
    /// Devices each worker exposes (1, or 2 with a RAM part), as `peers`.
    pub peer_devices: Vec<u8>,
    /// Bytes per device: local first, then every device of every peer.
    pub split_bytes: Vec<u64>,
    pub context: u32,
    pub parallel: u32,
    /// A multi-token-prediction head for this model (POOL76 bake-off), run
    /// on the head's own device as the draft for speculative decoding.
    pub draft: Option<PathBuf>,
}

/// How many tokens the MTP draft proposes per step: 2 keeps acceptance near
/// 0.7 on Qwen4 (reported 0.89 at 1, 0.68 at 2).
const DRAFT_N_MAX: u32 = 2;

/// The MTP head an operator placed beside a model to try speculative
/// decoding: `<model id>.mtp.gguf` in the model's folder. Off unless that
/// file is there; it belongs to that one model, so another model never
/// picks it up.
pub fn mtp_draft_for(model_path: &Path, model_id: &str) -> Option<PathBuf> {
    let p = model_path.parent()?.join(format!("{model_id}.mtp.gguf"));
    p.is_file().then_some(p)
}

/// Devices on the head's route: `RPC0..` numbered in a row over every
/// device of every peer, as llama.cpp registers them, then the head's own
/// device LAST. llama.cpp puts the output layer on the last device of
/// `-dev`: with the head last, the logits (vocab x 4 bytes, ~1 MB per token
/// for a 248K vocabulary) stay on the head instead of crossing the link on
/// every token; only the hidden state (a few KB) does (speed audit
/// 2026-12-14: 300-540 ms per token with the head first).
pub fn head_devices(local: &str, peer_devices: &[u8]) -> Vec<String> {
    let remote: usize = peer_devices.iter().map(|&d| d as usize).sum();
    (0..remote).map(|i| format!("RPC{i}")).chain(std::iter::once(local.to_string())).collect()
}

/// `split_bytes` comes in plan order (head first, then each remote device);
/// `-ts` must follow `-dev`, so the head's share moves to the end too.
fn split_in_device_order(split_bytes: &[u64]) -> Vec<u64> {
    let mut v = split_bytes.to_vec();
    if !v.is_empty() {
        v.rotate_left(1);
    }
    v
}

pub fn head_args(h: &HeadSpec) -> Vec<String> {
    let devices = head_devices(&h.local_device, &h.peer_devices);

    let mut args: Vec<String> = Vec::with_capacity(40);
    if !h.peers.is_empty() {
        // llama.cpp registers RPC devices while parsing `--rpc`, so it must
        // precede `-dev` or the RPCn names are rejected as unknown.
        args.push("--rpc".into());
        args.push(h.peers.join(","));
    }
    args.extend([
        "-m".into(),
        h.model_path.to_string_lossy().into(),
        "--alias".into(),
        h.model_id.clone(),
        "--host".into(),
        h.bind.clone(),
        "--port".into(),
        h.port.to_string(),
        "--api-key-file".into(),
        h.api_key_file.to_string_lossy().into(),
        "-ngl".into(),
        "999".into(),
        "-dev".into(),
        devices.join(","),
        // Placement already sized each share to the owner's budget; llama.cpp
        // must not resize the split or the context on its own.
        "--fit".into(),
        "off".into(),
        "-c".into(),
        (h.context as u64 * h.parallel as u64).to_string(),
        "-np".into(),
        h.parallel.to_string(),
        "-fa".into(),
        "on".into(),
        "-ctk".into(),
        KV_CACHE_TYPE.into(),
        "-ctv".into(),
        KV_CACHE_TYPE.into(),
        "--jinja".into(),
        // Weights in engine buffers, not a file mapping (b12606 spells
        // --no-mmap as `--load-mode none`): under memory
        // pressure macOS evicts mapped pages and the head reads them back
        // from disk on every token (node-mac2, 2026-11-24: 2.4 GB/s of
        // page-ins, 733 ms per token). The budget already sized this share.
        "--load-mode".into(),
        "none".into(),
        "--metrics".into(),
        "--no-webui".into(),
    ]);
    if !h.peers.is_empty() {
        args.push("-sm".into());
        args.push("layer".into());
        args.push("-ts".into());
        args.push(
            split_in_device_order(&h.split_bytes)
                .iter()
                .map(|b| (b / MIB).max(1).to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(draft) = &h.draft {
        // The draft runs on the head's own device: each proposed token must
        // not cost a round trip of its own to a worker.
        args.extend([
            "--spec-type".into(),
            "draft-mtp".into(),
            "-md".into(),
            draft.to_string_lossy().into(),
            "-devd".into(),
            h.local_device.clone(),
            "--spec-draft-n-max".into(),
            DRAFT_N_MAX.to_string(),
        ]);
    }
    args
}

/// A running engine process. Dropping it kills the process.
pub struct Engine {
    pub generation: u64,
    pub role: &'static str,
    stop: Option<oneshot::Sender<()>>,
    exited: watch::Receiver<Option<String>>,
    task: tokio::task::JoinHandle<()>,
    /// Keeps the process confined; dropped after the process is stopped.
    _jail: Option<super::sandbox::Jail>,
}

impl Engine {
    pub fn spawn(
        generation: u64,
        role: &'static str,
        program: &Path,
        args: &[String],
        log_path: &Path,
    ) -> std::io::Result<Self> {
        Self::spawn_with_env(generation, role, program, args, &[], log_path)
    }

    /// [`Engine::spawn`] with extra environment variables.
    pub fn spawn_with_env(
        generation: u64,
        role: &'static str,
        program: &Path,
        args: &[String],
        env: &[(&str, &std::ffi::OsStr)],
        log_path: &Path,
    ) -> std::io::Result<Self> {
        rotate_log(log_path, LOG_MAX_BYTES);
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        let log_err = log.try_clone()?;
        let mut cmd = Command::new(program);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .kill_on_drop(true);
        lower_priority(&mut cmd);
        let child = cmd.spawn()?;
        info!(generation, role, pid = child.id(), program = %program.display(), "Engine started");
        let jail = super::sandbox::confine_child(&child, role);
        let pid_file = log_path.with_extension("pid");
        if let Some(pid) = child.id() {
            let _ = std::fs::write(&pid_file, pid.to_string());
        }

        let (stop_tx, stop_rx) = oneshot::channel();
        let (exit_tx, exit_rx) = watch::channel(None);
        let task = tokio::spawn(async move {
            supervise(child, stop_rx, exit_tx, role).await;
            let _ = std::fs::remove_file(&pid_file);
        });
        Ok(Self { generation, role, stop: Some(stop_tx), exited: exit_rx, task, _jail: jail })
    }

    /// `Some(reason)` once the process has exited.
    pub fn exit_reason(&self) -> Option<String> {
        self.exited.borrow().clone()
    }

    /// Resolves when the process exits, with the reason.
    pub async fn wait_exit(&mut self) -> String {
        loop {
            if let Some(r) = self.exited.borrow().clone() {
                return r;
            }
            if self.exited.changed().await.is_err() {
                return "supervisor gone".into();
            }
        }
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.task).await;
        info!(generation = self.generation, role = self.role, "Engine stopped");
    }
}

async fn supervise(
    mut child: Child,
    stop: oneshot::Receiver<()>,
    exited: watch::Sender<Option<String>>,
    role: &'static str,
) {
    let reason = tokio::select! {
        status = child.wait() => {
            let r = match status {
                Ok(s) => format!("{role} exited: {s}"),
                Err(e) => format!("{role} wait failed: {e}"),
            };
            warn!(%r, "Engine exited on its own");
            r
        }
        _ = stop => {
            terminate(&mut child).await;
            format!("{role} stopped")
        }
    };
    let _ = exited.send(Some(reason));
}

async fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: plain syscall on a pid we spawned and still own.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

/// Kill engines left by a previous run that ended without stopping them (a
/// crash, or a tray app that killed the node hard). Their memory would
/// otherwise stay taken. A pid is only killed if it still runs an engine
/// binary, since the OS may have reused it.
pub fn reap_stale(logs: &Path) {
    let Ok(entries) = std::fs::read_dir(logs) else { return };
    let mut sys = sysinfo::System::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pid") {
            continue;
        }
        let pid = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u32>().ok());
        let _ = std::fs::remove_file(&path);
        let Some(pid) = pid else { continue };
        let pid = sysinfo::Pid::from_u32(pid);
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        if let Some(p) = sys.process(pid) {
            let name = p.name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("llama-server") || name.contains("rpc-server") {
                warn!(pid = pid.as_u32(), %name, "Killing engine left by a previous run");
                p.kill();
            }
        }
    }
}

fn lower_priority(cmd: &mut Command) {
    #[cfg(unix)]
    {
        // SAFETY: setpriority is async-signal-safe and only touches the
        // child between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        // Started from the tray app, a console engine would open a window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }
}

/// Write the head API key to a file only the owner can read.
pub fn write_key_file(path: &Path, key: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    writeln!(f, "{key}")
}

/// Poll until `addr` accepts TCP, the engine exits, or `timeout` passes.
pub async fn wait_tcp(engine: &Engine, addr: &str, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(r) = engine.exit_reason() {
            return Err(r);
        }
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("{addr} not listening after {}s", timeout.as_secs()));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Poll the head's `/health` until it answers 200. llama-server answers 503
/// while it loads, which can take minutes when weights stream to workers.
pub async fn wait_healthy(engine: &Engine, base_url: &str, timeout: Duration) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(r) = engine.exit_reason() {
            return Err(r);
        }
        if let Ok(r) = client.get(format!("{base_url}/health")).send().await {
            if r.status().is_success() {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("head not healthy after {}s", timeout.as_secs()));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_engine_build() {
        assert_eq!(parse_build("b12977\n"), Some(12977));
        assert_eq!(
            parse_build("ggml_cuda_init: found 1 CUDA devices\nversion: 1.1.1 (build 12977, commit 1579b02)\nbuilt with MSVC"),
            Some(12977)
        );
        assert_eq!(parse_build("version: 12606 (abcdef0)\nbuilt with clang"), Some(12606));
        // Negative controls: a semver alone, a stray "b" word, nothing.
        assert_eq!(parse_build("version: 1.1.1\n"), None);
        assert_eq!(parse_build("built with clang\nbad"), None);
        assert_eq!(parse_build(""), None);
    }

    #[test]
    fn a_packaged_engine_reports_its_version_file() {
        let dir = std::env::temp_dir().join(format!("hyverk-build-{}", std::process::id()));
        engines(&dir, None);
        std::fs::write(dir.join(VERSION_FILE), "b12977\n").unwrap();
        let b = Binaries::locate_in(Some(&dir), &[], false).unwrap();
        assert_eq!(b.build, Some(12977));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn engines(dir: &Path, pins: Option<&str>) {
        std::fs::create_dir_all(dir).unwrap();
        for n in ["llama-server", "ggml-rpc-server"] {
            let exe = if cfg!(windows) { format!("{n}.exe") } else { n.to_string() };
            std::fs::write(dir.join(exe), format!("{n} build")).unwrap();
        }
        if let Some(p) = pins {
            std::fs::write(dir.join(PINS_FILE), p).unwrap();
        }
    }

    fn pins_for(dir: &Path) -> String {
        use sha2::Digest;
        ["llama-server", "ggml-rpc-server"]
            .iter()
            .map(|n| {
                let exe = if cfg!(windows) { format!("{n}.exe") } else { n.to_string() };
                format!("{}  {exe}\n", hex::encode(sha2::Sha256::digest(std::fs::read(dir.join(&exe)).unwrap())))
            })
            .collect()
    }

    /// POOL33: a packaged build runs its engines only when they match the
    /// pins shipped beside them, and never looks on PATH. Negative
    /// controls: a tampered engine and a missing pins file are refused; a
    /// build from source without pins still runs.
    #[test]
    fn packaged_engines_must_match_their_pins() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("engines");
        engines(&bundled, None);
        let pins = pins_for(&bundled);
        std::fs::write(bundled.join(PINS_FILE), &pins).unwrap();
        let dirs = vec![bundled.clone()];
        assert!(Binaries::locate_in(None, &dirs, true).is_ok());

        let exe = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        std::fs::write(bundled.join(exe), "tampered").unwrap();
        let e = Binaries::locate_in(None, &dirs, true).unwrap_err();
        assert!(e.contains("does not match"), "{e}");

        let fresh = root.path().join("fresh");
        engines(&fresh, None);
        let e = Binaries::locate_in(None, &[fresh.clone()], true).unwrap_err();
        assert!(e.contains(PINS_FILE), "{e}");
        assert!(Binaries::locate_in(Some(&fresh), &[], false).is_ok(), "from source, no pins: runs");
        let empty = root.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        // Packaged and nothing bundled: PATH is not searched.
        assert!(Binaries::locate_in(None, &[empty], true).is_err());
    }

    /// SEC-3: an engine log past its cap moves aside; a small one stays.
    #[test]
    fn engine_logs_rotate() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("engine-head.log");
        std::fs::write(&log, vec![b'x'; 100]).unwrap();
        rotate_log(&log, 1000);
        assert!(log.exists() && !dir.path().join("engine-head.log.1").exists(), "under the cap");
        rotate_log(&log, 50);
        assert!(!log.exists());
        assert_eq!(std::fs::metadata(dir.path().join("engine-head.log.1")).unwrap().len(), 100);
    }

    fn head(peers: usize) -> HeadSpec {
        HeadSpec {
            model_path: PathBuf::from("/m/model.gguf"),
            model_id: "qwen-test".into(),
            bind: "10.0.0.2".into(),
            port: 18200,
            api_key_file: PathBuf::from("/s/head.key"),
            local_device: "MTL0".into(),
            peers: (0..peers).map(|i| format!("10.0.0.{}:50052", 10 + i)).collect(),
            peer_devices: vec![1; peers],
            split_bytes: (0..=peers as u64).map(|i| (i + 1) * 1024 * MIB).collect(),
            context: 32768,
            parallel: 2,
            draft: None,
        }
    }

    /// POOL76: an MTP head beside the model turns on speculative decoding,
    /// drafted on the head's own device. Negative controls: no file, or a
    /// file named for another model, leaves the arguments as before.
    #[test]
    fn an_mtp_head_beside_the_model_drafts_on_the_head() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("qwen4-35b-a3b-q8_0.gguf");
        std::fs::write(&model, b"m").unwrap();
        assert_eq!(mtp_draft_for(&model, "qwen4-35b-a3b-q8"), None);
        std::fs::write(dir.path().join("other-model.mtp.gguf"), b"d").unwrap();
        assert_eq!(mtp_draft_for(&model, "qwen4-35b-a3b-q8"), None, "another model's head is ignored");
        let mtp = dir.path().join("qwen4-35b-a3b-q8.mtp.gguf");
        std::fs::write(&mtp, b"d").unwrap();
        assert_eq!(mtp_draft_for(&model, "qwen4-35b-a3b-q8"), Some(mtp.clone()));

        let plain = head_args(&head(2));
        assert!(!plain.contains(&"--spec-type".to_string()));
        let mut h = head(2);
        h.draft = Some(mtp.clone());
        let args = head_args(&h);
        assert_eq!(value_after(&args, "--spec-type"), Some("draft-mtp"));
        assert_eq!(value_after(&args, "-md"), Some(mtp.to_string_lossy().as_ref()));
        assert_eq!(value_after(&args, "-devd"), Some("MTL0"));
        assert_eq!(value_after(&args, "--spec-draft-n-max"), Some("2"));
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter().position(|a| a == flag).map(|i| args[i + 1].as_str())
    }

    #[test]
    fn single_node_head_has_no_rpc_or_split() {
        let args = head_args(&head(0));
        assert_eq!(value_after(&args, "-dev"), Some("MTL0"));
        assert!(!args.contains(&"--rpc".to_string()));
        assert!(!args.contains(&"-ts".to_string()));
        assert_eq!(value_after(&args, "-c"), Some("65536"));
        assert!(!args.iter().any(|a| a.contains("secret")), "key must not be in argv");
        assert_eq!(value_after(&args, "--alias"), Some("qwen-test"), "clients see the catalog id, not the path");
    }

    /// POOL68: the head's engine never runs at a log level that writes
    /// requests (prompts, answers) to its log file, nor keeps prompts in a
    /// file of its own. Negative control: the check finds a verbose flag
    /// when one is there.
    #[test]
    fn head_engine_logs_no_request_content() {
        let content_flags = |args: &[String]| {
            args.iter().any(|a| matches!(a.as_str(), "-v" | "--verbose" | "--log-verbose" | "--verbose-prompt" | "--log-verbosity" | "-lv" | "--slot-save-path" | "--log-file"))
        };
        for n in [0, 2] {
            assert!(!content_flags(&head_args(&head(n))), "head with {n} peers");
        }
        let mut bad = head_args(&head(0));
        bad.push("--verbose".into());
        assert!(content_flags(&bad));
    }

    #[test]
    fn multi_node_head_names_rpc_devices_in_plan_order() {
        let args = head_args(&head(2));
        assert_eq!(value_after(&args, "-dev"), Some("RPC0,RPC1,MTL0"), "head last: it holds the output layer");
        assert_eq!(value_after(&args, "--rpc"), Some("10.0.0.10:50052,10.0.0.11:50052"));
        assert_eq!(value_after(&args, "-ts"), Some("2048,3072,1024"), "each share follows its device");
        assert_eq!(value_after(&args, "--fit"), Some("off"));
        assert_eq!(value_after(&args, "--load-mode"), Some("none"), "head weights must not be a file mapping");
        let pos = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert!(pos("--rpc") < pos("-dev"), "RPC devices exist only after --rpc is parsed");
    }

    #[test]
    fn worker_binds_given_host_and_caches() {
        let args = worker_args(&WorkerSpec { bind: "10.0.0.3".into(), port: 50052, device: "CUDA0".into(), cpu_threads: None });
        assert_eq!(args, ["-H", "10.0.0.3", "-p", "50052", "-d", "CUDA0", "-c"]);
        let ram = worker_args(&WorkerSpec {
            bind: "127.0.0.1".into(),
            port: 50052,
            device: "CUDA0,CPU".into(),
            cpu_threads: Some(6),
        });
        assert_eq!(ram, ["-H", "127.0.0.1", "-p", "50052", "-d", "CUDA0,CPU", "-c", "-t", "6"]);
    }

    #[test]
    fn rpc_devices_are_numbered_in_a_row_across_peers() {
        // Peer 0 lends GPU and RAM, peer 1 only its GPU: RPC0, RPC1 are
        // peer 0 and RPC2 is peer 1 (checked against b12606, which lists
        // `RPC0`, `RPC1` for one server started with `-d MTL0,CPU`).
        let mut h = head(2);
        h.peer_devices = vec![2, 1];
        h.split_bytes = vec![30 * 1024 * MIB, 7 * 1024 * MIB, 3 * 1024 * MIB, 5 * 1024 * MIB];
        let args = head_args(&h);
        assert_eq!(value_after(&args, "-dev"), Some("RPC0,RPC1,RPC2,MTL0"));
        assert_eq!(value_after(&args, "-ts"), Some("7168,3072,5120,30720"));
        assert_eq!(value_after(&args, "--rpc"), Some("10.0.0.10:50052,10.0.0.11:50052"));
        // Negative control: one device per peer gives the old numbering.
        assert_eq!(head_devices("MTL0", &[1, 1]), ["RPC0", "RPC1", "MTL0"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn engine_reports_exit_and_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("e.log");
        let mut e = Engine::spawn(1, "test", Path::new("/bin/sh"), &["-c".into(), "echo hi; exit 3".into()], &log)
            .unwrap();
        let reason = e.wait_exit().await;
        assert!(reason.contains("exit"), "{reason}");
        assert!(std::fs::read_to_string(&log).unwrap().contains("hi"));

        let long = Engine::spawn(2, "test", Path::new("/bin/sleep"), &["30".into()], &log).unwrap();
        let t = Instant::now();
        long.stop().await;
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    /// The tensor cache is kept for the same model and emptied for another
    /// (negative controls: an unmarked cache and the same model again
    /// remove nothing).
    #[test]
    fn rpc_cache_is_kept_per_model() {
        let d = tempfile::tempdir().unwrap();
        let rpc = d.path().join("rpc");
        std::fs::create_dir_all(&rpc).unwrap();
        std::fs::write(rpc.join("00000000000000aa"), vec![0u8; 100]).unwrap();
        assert_eq!(reset_rpc_cache(&rpc, "q6"), 0, "unmarked: taken as this model's, kept");
        std::fs::write(rpc.join("00000000000000bb"), vec![0u8; 50]).unwrap();
        assert_eq!(reset_rpc_cache(&rpc, "q6"), 0, "same model: kept");
        assert!(rpc.join("00000000000000bb").is_file());
        assert_eq!(reset_rpc_cache(&rpc, "q38"), 150, "new model: emptied");
        assert_eq!(std::fs::read_to_string(rpc.join(".model")).unwrap(), "q38");
    }
}

//! Self-update of a headless install (agentic join).
//!
//! The install scripts lay a node out as
//!
//! ```text
//! <root>/install.json          {"platform": "linux-x86_64-vulkan"}
//! <root>/current               the version the launcher runs, e.g. 0.1.22
//! <root>/good                  the last version that held a hub session
//! <root>/versions/<v>/         hyverk-node + engines/ (with SHA256SUMS)
//! <root>/run.sh | run.ps1      the launcher the service manager starts
//! ```
//!
//! A node started from `<root>/versions/<v>/` checks the signed manifest
//! ([`hyverk_pool::release`]) every [`CHECK_EVERY`] with jitter, or when
//! asked (`POST /control/update`). A newer build is downloaded from our
//! mirror, checked against the manifest's SHA-256 and the engine pins, and
//! unpacked beside the running one. Then the node asks the hub for its turn
//! ([`ToCoordinator::UpdateLease`]): the hub lets one machine of a cluster
//! go at a time. It waits for its head (if it is one) to finish what it
//! holds, points `current` at the new version and exits; the service
//! manager starts the launcher again. A new version that does not reach the
//! hub falls back: the launcher returns to `good` after three failed starts.
//!
//! The desktop app does not use this loop: it has its own signed updater
//! (Tauri). It still asks this node for its turn ([`wait_for_turn`], through
//! `POST /control/update-turn`) and reports each check here, so both kinds
//! of install restart one machine of a copy at a time, never mid-request,
//! and the monitor shows when each node last checked (POOL43).

use super::Runtime;
use hyverk_pool::protocol::ToCoordinator;
use hyverk_pool::release::{self, Manifest};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, watch, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Between checks; each wait is moved by up to [`CHECK_JITTER`] either way,
/// so a fleet does not ask, or restart, at the same moment.
pub const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
const CHECK_JITTER: Duration = Duration::from_secs(2 * 60);
/// A version is `good` once it has held a hub session this long.
const GOOD_AFTER: Duration = Duration::from_secs(120);
/// How long to wait for the hub's answer to a lease request. An older hub
/// does not answer; the node then goes on its own stagger.
const LEASE_ANSWER: Duration = Duration::from_secs(60);
/// The longest a head waits for the requests it holds before restarting
/// (POOL43: never mid-request, at most 30 min).
const DRAIN_WAIT: Duration = Duration::from_secs(30 * 60);
const EXE: &str = if cfg!(windows) { "hyverk-node.exe" } else { "hyverk-node" };

/// A headless install this process runs from.
#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub root: PathBuf,
    pub platform: String,
}

impl Install {
    /// The install this executable belongs to, if it was laid out by the
    /// install scripts. A source build or the desktop app is not one.
    pub fn detect() -> Option<Self> {
        Self::from_exe(&std::env::current_exe().ok()?)
    }

    pub fn from_exe(exe: &Path) -> Option<Self> {
        let versions = exe.parent()?.parent()?;
        if versions.file_name()? != "versions" {
            return None;
        }
        let root = versions.parent()?.to_path_buf();
        let text = std::fs::read_to_string(root.join("install.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let platform = v.get("platform")?.as_str()?.to_string();
        Some(Self { root, platform })
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }

    pub fn current(&self) -> Option<String> {
        read_trim(&self.root.join("current"))
    }

    /// Point the launcher at `version`, atomically.
    pub fn switch_to(&self, version: &str) -> std::io::Result<()> {
        write_atomic(&self.root.join("current"), version)
    }

    /// `version` held a hub session: the launcher's fallback from now on.
    pub fn mark_good(&self, version: &str) -> std::io::Result<()> {
        write_atomic(&self.root.join("good"), version)?;
        match std::fs::remove_file(self.root.join("tries")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Unpack a verified tarball as `versions/<version>`, after checking it
    /// carries the node and engines that match their own pins. Idempotent:
    /// a version already unpacked is left as it is.
    pub fn stage(&self, version: &str, tarball: &Path) -> Result<PathBuf, String> {
        if release::parse_version(version).is_none() || version.contains(['/', '\\', ':']) {
            return Err(format!("bad version {version:?}"));
        }
        let dest = self.versions().join(version);
        if dest.exists() {
            if check_tree(&dest).is_ok() {
                return Ok(dest);
            }
            // Only replace an incomplete, inactive stage after the new
            // archive passes validation. Preserve the rollback target.
            if self.current().as_deref() == Some(version) || read_trim(&self.root.join("good")).as_deref() == Some(version) {
                return Err("cannot replace current or fallback version".into());
            }
        }
        let tmp = self.versions().join(format!(".stage-{version}"));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let unpack = || -> Result<(), String> {
            let file = std::fs::File::open(tarball).map_err(|e| e.to_string())?;
            let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(file));
            ar.set_preserve_permissions(true);
            for entry in ar.entries().map_err(|e| e.to_string())? {
                let mut entry = entry.map_err(|e| e.to_string())?;
                // Archives are flat: `hyverk-node`, `engines/...`. Nothing
                // may land outside the staging folder.
                let path = entry.path().map_err(|e| e.to_string())?.into_owned();
                if path.is_absolute() || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                    return Err(format!("unsafe path in archive: {}", path.display()));
                }
                if !entry.unpack_in(&tmp).map_err(|e| e.to_string())? {
                    return Err(format!("refused path in archive: {}", path.display()));
                }
            }
            check_tree(&tmp)
        };
        if let Err(e) = unpack() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
        Ok(dest)
    }

    /// Keep `keep` and drop every other version folder.
    pub fn prune(&self, keep: &[&str]) {
        let Ok(dir) = std::fs::read_dir(self.versions()) else { return };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !keep.contains(&name.as_str()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// A staged tree has the node and its engines, and every file named in
/// `engines/SHA256SUMS` matches.
fn check_tree(dir: &Path) -> Result<(), String> {
    if !dir.join(EXE).is_file() {
        return Err(format!("archive has no {EXE}"));
    }
    let engines = dir.join("engines");
    let pins = std::fs::read_to_string(engines.join("SHA256SUMS")).map_err(|_| "archive has no engines/SHA256SUMS".to_string())?;
    let mut n = 0;
    for line in pins.lines().filter(|l| !l.trim().is_empty()) {
        let (want, name) = line.split_once(char::is_whitespace).ok_or("bad SHA256SUMS line")?;
        let name = name.trim().trim_start_matches('*');
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(format!("bad name in SHA256SUMS: {name}"));
        }
        let got = sha256_file(&engines.join(name)).map_err(|e| format!("{name}: {e}"))?;
        if !got.eq_ignore_ascii_case(want.trim()) {
            return Err(format!("{name} does not match its pin"));
        }
        n += 1;
    }
    if n == 0 {
        return Err("SHA256SUMS pins nothing".into());
    }
    Ok(())
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn write_atomic(p: &Path, text: &str) -> std::io::Result<()> {
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, p)
}

/// Who installed the running node, from the executable itself and never
/// from what else is on the disk: `headless` (our install scripts), `app`
/// (packaged by us, started by the desktop app) or `source`. Shown in
/// `/status` as `install`; the desktop app takes over from a node that is
/// not its own by it.
pub fn install_kind() -> &'static str {
    kind_of(Install::detect().is_some(), option_env!("HYVERK_PACKAGED").is_some_and(|v| !v.is_empty()))
}

fn kind_of(laid_out_by_scripts: bool, packaged: bool) -> &'static str {
    match (laid_out_by_scripts, packaged) {
        (true, _) => "headless",
        (false, true) => "app",
        (false, false) => "source",
    }
}

/// What `/status` shows under `update`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateStatus {
    /// This process runs from a headless install and updates itself.
    pub enabled: bool,
    pub install_root: Option<PathBuf>,
    pub platform: Option<String>,
    pub running: String,
    pub latest: Option<String>,
    /// Unix seconds.
    pub last_check: Option<u64>,
    /// `idle`, `checking`, `up_to_date`, `downloading`, `waiting_for_turn`,
    /// `restarting`, or `error: ...`.
    pub state: String,
    /// `headless` (this loop), `app` (the desktop app reports its checks)
    /// or `source` (nothing updates this build).
    pub mode: String,
}

/// Shared between the update task, the session and the local API.
pub struct Updates {
    pub status: Mutex<UpdateStatus>,
    /// Ask for a check now (`POST /control/update`).
    pub kick: Notify,
    offline_since: Mutex<Option<tokio::time::Instant>>,
    /// The session's way to the hub while one is up.
    pub to_hub: Mutex<Option<UnboundedSender<ToCoordinator>>>,
    /// Bumped with each lease answer from the hub: `(count, granted)`.
    pub lease: watch::Sender<(u64, bool)>,
    /// A source build to start in place of this process once it has
    /// stopped (POOL44).
    pub relaunch: Mutex<Option<PathBuf>>,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            status: Mutex::new(UpdateStatus {
                running: crate::VERSION.into(),
                state: "idle".into(),
                // Right from the start: the app's node read as `source`
                // until the app's first check.
                mode: install_kind().into(),
                ..Default::default()
            }),
            kick: Notify::new(),
            offline_since: Mutex::new(None),
            to_hub: Mutex::new(None),
            lease: watch::channel((0, false)).0,
            relaunch: Mutex::new(None),
        }
    }
}

impl Updates {
    // The app retries its HTTP request every 40 minutes. Keep the outage
    // clock on the node and reset it even for a short-lived reconnection.
    pub fn hub_reached(&self) {
        *self.offline_since.lock().unwrap() = None;
    }

    fn offline_grace_elapsed(&self, now: tokio::time::Instant) -> bool {
        let mut since = self.offline_since.lock().unwrap();
        now.duration_since(*since.get_or_insert(now)) >= NO_HUB_GRACE
    }

    pub fn on_lease(&self, granted: bool) {
        self.hub_reached();
        self.lease.send_modify(|(n, g)| {
            *n += 1;
            *g = granted;
        });
    }

    fn set(&self, f: impl FnOnce(&mut UpdateStatus)) {
        f(&mut self.status.lock().unwrap());
        self.tell_hub();
    }

    /// The last check as the hub's monitor shows it.
    pub fn check_report(&self) -> Option<hyverk_pool::protocol::UpdateCheck> {
        let s = self.status.lock().unwrap();
        s.last_check.map(|at| hyverk_pool::protocol::UpdateCheck {
            mode: s.mode.clone(),
            latest: s.latest.clone(),
            checked_at: at,
            state: s.state.clone(),
        })
    }

    /// Send the last check to the hub, when there is a session and a check.
    pub fn tell_hub(&self) {
        let Some(report) = self.check_report() else { return };
        if let Some(tx) = self.to_hub.lock().unwrap().as_ref() {
            let _ = tx.send(ToCoordinator::UpdateCheck(report));
        }
    }

    /// This node updates itself (headless or source).
    pub fn enable(&self) {
        self.set(|s| s.enabled = true);
    }

    pub fn set_mode(&self, mode: &str) {
        self.set(|s| s.mode = mode.into());
    }

    /// A check this node made itself (source builds, POOL44).
    pub fn record(&self, latest: Option<String>, state: String) {
        self.set(|s| {
            if latest.is_some() {
                s.latest = latest;
            }
            s.last_check = Some(unix_now());
            s.state = state;
        });
    }

    /// A check the desktop app made with its own updater.
    pub fn app_checked(&self, latest: Option<String>, state: String) {
        // The tray can share loopback with a source or headless install.
        // Its own version says nothing about that independent updater.
        self.set(|s| {
            if s.enabled {
                return;
            }
            s.mode = "app".into();
            s.latest = latest;
            s.last_check = Some(unix_now());
            s.state = state;
        });
    }
}

fn jitter(base: Duration, spread: Duration) -> Duration {
    let spread = spread.as_secs().max(1);
    let r = rand_u64() % (2 * spread);
    (base + Duration::from_secs(r)).saturating_sub(Duration::from_secs(spread))
}

fn rand_u64() -> u64 {
    let s = hyverk_pool::identity::random_nonce();
    u64::from_str_radix(&s[..s.len().min(16)], 16).unwrap_or(0)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Run the update loop for `install` until `shutdown`.
pub async fn run(rt: Arc<Runtime>, install: Install, shutdown: CancellationToken) {
    rt.updates.set(|s| {
        s.enabled = true;
        s.mode = "headless".into();
        s.install_root = Some(install.root.clone());
        s.platform = Some(install.platform.clone());
    });
    tokio::spawn(mark_good_when_joined(rt.clone(), install.clone(), shutdown.clone()));
    // The first check comes a little after start, at a different moment on
    // each machine; then every few hours.
    let first = std::env::var("HYVERK_UPDATE_FIRST_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_secs)
        .unwrap_or_else(|| jitter(Duration::from_secs(4 * 60), Duration::from_secs(2 * 60)));
    let mut wait = first;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(wait) => {}
            _ = rt.updates.kick.notified() => {}
        }
        wait = jitter(CHECK_EVERY, CHECK_JITTER);
        match check_and_apply(&rt, &install, &shutdown).await {
            Ok(true) => {
                info!("Restarting into the new version");
                rt.shutdown.cancel();
                return;
            }
            Ok(false) => {}
            Err(e) => {
                warn!(error = %e, "Update check failed");
                rt.updates.set(|s| s.state = format!("error: {e}"));
            }
        }
    }
}

async fn mark_good_when_joined(rt: Arc<Runtime>, install: Install, shutdown: CancellationToken) {
    let mut held = Duration::ZERO;
    let step = Duration::from_secs(10);
    while held < GOOD_AFTER {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(step) => {}
        }
        held = if rt.view.read().unwrap().connected { held + step } else { Duration::ZERO };
    }
    match install.mark_good(crate::VERSION) {
        Ok(()) => info!(version = crate::VERSION, "This version holds a hub session; marked good"),
        Err(e) => warn!(error = %e, "Could not mark this version good"),
    }
}

/// Fetch and verify the manifest. `Ok(None)`: nothing newer for this
/// platform.
pub async fn fetch_manifest(http: &reqwest::Client) -> Result<Manifest, String> {
    let get = |url: &'static str| async move {
        let r = http.get(url).send().await.map_err(|e| format!("{url}: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("{url}: HTTP {}", r.status()));
        }
        r.bytes().await.map_err(|e| format!("{url}: {e}"))
    };
    let body = get(release::MANIFEST_URL).await?;
    let sig = get(release::SIGNATURE_URL).await?;
    let sig = String::from_utf8_lossy(&sig);
    release::verify_manifest(&body, &sig, release::RELEASE_KEY_HEX).map_err(|e| e.to_string())
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // No limit on the package download; a
        // connection that stays silent for five minutes is dead.
        .read_timeout(Duration::from_secs(300))
        .user_agent(concat!("hyverk-node-update/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// One check. `Ok(true)`: a new version is in place and it is this node's
/// turn to restart.
async fn check_and_apply(rt: &Runtime, install: &Install, shutdown: &CancellationToken) -> Result<bool, String> {
    rt.updates.set(|s| s.state = "checking".into());
    let http = http()?;
    let m = fetch_manifest(&http).await?;
    rt.updates.set(|s| {
        s.latest = Some(m.version.clone());
        s.last_check = Some(unix_now());
    });
    if !release::is_newer(&m.version, crate::VERSION) {
        rt.updates.set(|s| s.state = "up_to_date".into());
        return Ok(false);
    }
    let Some(art) = m.artifacts.get(&install.platform) else {
        rt.updates.set(|s| s.state = "error: release missing platform package".into());
        info!(version = %m.version, platform = %install.platform, "A newer release has no build for this platform");
        return Ok(false);
    };
    info!(version = %m.version, "Downloading update");
    rt.updates.set(|s| s.state = "downloading".into());
    let file = install.versions().join(format!(".download-{}.tar.gz", m.version));
    download(&http, &art.url, &file, &art.sha256, art.bytes).await?;
    let (inst, v, f) = (install.clone(), m.version.clone(), file.clone());
    let staged = tokio::task::spawn_blocking(move || inst.stage(&v, &f)).await.map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&file);
    staged?;
    rt.updates.set(|s| s.state = "waiting_for_turn".into());
    wait_for_turn(rt, &m.version, shutdown).await?;
    install.switch_to(&m.version).map_err(|e| e.to_string())?;
    install.prune(&[&m.version, crate::VERSION]);
    rt.updates.set(|s| s.state = "restarting".into());
    Ok(true)
}

async fn download(http: &reqwest::Client, url: &str, to: &Path, sha256: &str, bytes: u64) -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    if !url.starts_with(release::MIRROR_PREFIX) {
        return Err(format!("{url} is not on our mirror"));
    }
    if let Some(dir) = to.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    }
    let r = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("{url}: HTTP {}", r.status()));
    }
    let mut out = tokio::fs::File::create(to).await.map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut got = 0u64;
    let mut stream = r.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        got += chunk.len() as u64;
        if got > bytes {
            return Err("download is larger than the manifest says".into());
        }
        h.update(&chunk);
        out.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    out.flush().await.map_err(|e| e.to_string())?;
    if got != bytes || hex::encode(h.finalize()) != sha256 {
        let _ = tokio::fs::remove_file(to).await;
        return Err("download does not match the signed manifest".into());
    }
    Ok(())
}

/// POOL75 I3: only a continuous outage permits restarting without a lease.
const NO_HUB_GRACE: Duration = Duration::from_secs(24 * 3600);
const LEASE_FILE: &str = "update-lease.json";

/// The update turn this node holds, for its Hello (POOL75, S9): written
/// when the hub grants it, removed once the node runs that version.
pub fn held_lease(root: &Path) -> Option<hyverk_pool::protocol::HeldLease> {
    let path = root.join(LEASE_FILE);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let version = v["version"].as_str()?.to_string();
    if version == crate::VERSION {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    let granted = v["granted_unix"].as_u64()?;
    Some(hyverk_pool::protocol::HeldLease { version, age_secs: unix_now().saturating_sub(granted) })
}

fn record_lease(root: &Path, version: &str) {
    let body = serde_json::json!({ "version": version, "granted_unix": unix_now() });
    let tmp = root.join(format!("{LEASE_FILE}.tmp"));
    if std::fs::write(&tmp, body.to_string()).is_ok() {
        let _ = std::fs::rename(tmp, root.join(LEASE_FILE));
    }
}

pub async fn wait_for_turn(rt: &Runtime, version: &str, shutdown: &CancellationToken) -> Result<(), String> {
    let mut answers = rt.updates.lease.subscribe();
    loop {
        if shutdown.is_cancelled() {
            return Err("shutting down".into());
        }
        let to_hub = rt.updates.to_hub.lock().unwrap().clone();
        answers.borrow_and_update();
        let asked = to_hub.is_some_and(|tx| tx.send(ToCoordinator::UpdateLease { version: version.into() }).is_ok());
        let granted = if asked {
            match tokio::time::timeout(LEASE_ANSWER, answers.changed()).await {
                Ok(Ok(())) => Some(answers.borrow().1),
                _ => None,
            }
        } else {
            None
        };
        match granted {
            Some(true) => {
                record_lease(rt.state_dir.root(), version);
                break;
            }
            Some(false) => rt.updates.hub_reached(),
            None => {
                let view = rt.view.read().unwrap();
                if view.connected {
                    rt.updates.hub_reached();
                } else if rt.updates.offline_grace_elapsed(tokio::time::Instant::now()) {
                    break;
                }
            }
        }
        tokio::select! {
            _ = shutdown.cancelled() => return Err("shutting down".into()),
            _ = tokio::time::sleep(jitter(Duration::from_secs(150), Duration::from_secs(30))) => {}
        }
    }
    // A head finishes what it holds first.
    let drain_until = tokio::time::Instant::now() + DRAIN_WAIT;
    while rt.head_ctx().is_some_and(|h| h.active() > 0)
        && tokio::time::Instant::now() < drain_until
    {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_installed_the_node_comes_from_the_executable() {
        assert_eq!(kind_of(true, true), "headless");
        assert_eq!(kind_of(false, true), "app");
        assert_eq!(kind_of(false, false), "source");
        // Not packaged here: a test build is a source build from its first
        // status, and the app's node reads `app` the same way.
        assert_eq!(Updates::default().status.lock().unwrap().mode, install_kind());
    }

    #[test]
    fn offline_grace_survives_http_retries_but_not_reconnection() {
        let updates = Updates::default();
        let start = tokio::time::Instant::now();
        for i in 0..36 {
            assert!(!updates.offline_grace_elapsed(start + Duration::from_secs(i * 2400)));
        }
        let end = start + NO_HUB_GRACE;
        assert!(updates.offline_grace_elapsed(end));
        updates.hub_reached();
        assert!(!updates.offline_grace_elapsed(end));
        updates.on_lease(false);
        assert!(!updates.offline_grace_elapsed(end + NO_HUB_GRACE));
    }

    #[test]
    fn desktop_reports_do_not_replace_an_independent_updater() {
        for mode in ["source", "headless"] {
            let updates = Updates::default();
            updates.set_mode(mode);
            updates.enable();
            updates.record(Some("0.1.46".into()), "downloading".into());
            updates.app_checked(Some("0.1.45".into()), "up_to_date".into());
            let check = updates.check_report().unwrap();
            assert_eq!(check.mode, mode);
            assert_eq!(check.latest.as_deref(), Some("0.1.46"));
            assert_eq!(check.state, "downloading");
        }
        let desktop = Updates::default();
        desktop.app_checked(Some("0.1.46".into()), "restarting".into());
        assert_eq!(desktop.check_report().unwrap().mode, "app");
    }

    fn layout(root: &Path, version: &str) -> PathBuf {
        let dir = root.join("versions").join(version);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("install.json"), r#"{"platform":"macos-arm64"}"#).unwrap();
        dir.join(EXE)
    }

    fn tarball(dir: &Path, engine: &[u8], pin: &[u8]) -> PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("engines")).unwrap();
        std::fs::write(src.join(EXE), b"#!/bin/sh\n").unwrap();
        std::fs::write(src.join("engines/llama-server"), engine).unwrap();
        std::fs::write(src.join("engines/SHA256SUMS"), format!("{}  llama-server\n", release::sha256_hex(pin))).unwrap();
        let out = dir.join("t.tar.gz");
        let f = std::fs::File::create(&out).unwrap();
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(f, flate2::Compression::fast()));
        b.append_dir_all(".", &src).unwrap();
        b.into_inner().unwrap().finish().unwrap();
        out
    }

    #[test]
    fn an_install_is_recognised_by_its_layout_only() {
        let d = tempfile::tempdir().unwrap();
        let exe = layout(d.path(), "0.1.21");
        let i = Install::from_exe(&exe).expect("headless install");
        assert_eq!(i.platform, "macos-arm64");
        assert_eq!(i.root, d.path());
        // Negative controls: the app bundle and a source build are not installs.
        assert!(Install::from_exe(Path::new("/Applications/MeshKore LLM.app/Contents/MacOS/hyverk-node")).is_none());
        assert!(Install::from_exe(&d.path().join("target/release").join(EXE)).is_none());
        std::fs::remove_file(d.path().join("install.json")).unwrap();
        assert!(Install::from_exe(&exe).is_none(), "no install.json, no self-update");
    }

    /// Staging unpacks a verified tree once; a second run is a no-op; the
    /// pointer switches atomically; good clears the launcher's tries.
    /// Negative control: an engine that does not match its pin is refused
    /// and leaves nothing behind.
    #[test]
    fn staging_is_checked_and_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let i = Install::from_exe(&layout(d.path(), "0.1.21")).unwrap();
        i.switch_to("0.1.21").unwrap();

        let bad = tarball(&d.path().join("t-bad"), b"engine", b"other");
        let err = i.stage("0.1.22", &bad).unwrap_err();
        assert!(err.contains("does not match its pin"), "{err}");
        assert!(!i.versions().join("0.1.22").exists() && !i.versions().join(".stage-0.1.22").exists());

        let good = tarball(&d.path().join("t-good"), b"engine", b"engine");
        let dest = i.stage("0.1.22", &good).unwrap();
        assert!(dest.join(EXE).is_file() && dest.join("engines/llama-server").is_file());
        assert_eq!(i.stage("0.1.22", &bad).unwrap(), dest, "already staged: left alone");
        assert!(i.stage("../x", &good).is_err());
        let engine = dest.join("engines/llama-server");
        std::fs::write(&engine, b"broken").unwrap();
        assert!(i.stage("0.1.22", &bad).is_err());
        assert_eq!(i.current().as_deref(), Some("0.1.21"));
        assert!(i.stage("0.1.22+build/../other", &good).is_err());
        assert_eq!(i.stage("0.1.22", &good).unwrap(), dest);
        assert_eq!(std::fs::read(&engine).unwrap(), b"engine");

        i.switch_to("0.1.22").unwrap();
        assert_eq!(i.current().as_deref(), Some("0.1.22"));
        std::fs::write(d.path().join("tries"), "2").unwrap();
        i.mark_good("0.1.22").unwrap();
        assert!(!d.path().join("tries").exists());
        assert_eq!(read_trim(&d.path().join("good")).as_deref(), Some("0.1.22"));
        i.prune(&["0.1.22"]);
        assert!(!i.versions().join("0.1.21").exists() && dest.is_dir());
    }

    #[test]
    fn an_archive_cannot_write_outside_its_folder() {
        let d = tempfile::tempdir().unwrap();
        let i = Install::from_exe(&layout(d.path(), "0.1.21")).unwrap();
        let out = d.path().join("evil.tar.gz");
        let f = std::fs::File::create(&out).unwrap();
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(f, flate2::Compression::fast()));
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        // `append_data` refuses `..`, so write the name by hand.
        h.as_gnu_mut().unwrap().name[..9].copy_from_slice(b"../escape");
        h.set_cksum();
        b.append(&h, &b"x"[..]).unwrap();
        b.into_inner().unwrap().finish().unwrap();
        assert!(i.stage("0.1.22", &out).is_err());
        assert!(!d.path().join("versions/escape").exists() && !d.path().join("escape").exists());
    }

    #[test]
    fn jitter_stays_in_its_window() {
        for _ in 0..200 {
            let j = jitter(CHECK_EVERY, CHECK_JITTER);
            assert!(j >= CHECK_EVERY - CHECK_JITTER && j < CHECK_EVERY + CHECK_JITTER);
        }
    }

    /// POOL75 S9: a granted turn is kept on disk and reported in the Hello
    /// until the node runs that version; then it is cleared. Negative
    /// control: nothing granted, nothing reported.
    #[test]
    fn a_held_turn_is_reported_until_the_new_version_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(held_lease(dir.path()).is_none(), "negative control");
        record_lease(dir.path(), "9.9.9");
        let l = held_lease(dir.path()).expect("reported");
        assert_eq!(l.version, "9.9.9");
        assert!(l.age_secs < 5);
        record_lease(dir.path(), crate::VERSION);
        assert!(held_lease(dir.path()).is_none(), "running that version clears it");
        assert!(!dir.path().join(LEASE_FILE).exists());
    }

}

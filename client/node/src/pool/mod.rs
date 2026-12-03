//! Pool mode of `hyverk-node`.
//!
//! One process does four jobs:
//!
//! - [`session`]: control session with the hub. Receives assignments and
//!   link offers, runs the matching engine (see [`engine`]).
//! - [`link`]: carries engine traffic between nodes over signed WebSockets
//!   through the hub, so engines never listen beyond loopback.
//! - [`head`]: when this node is the head, the only gate to its engine.
//! - [`local_api`]: OpenAI-compatible endpoint on 127.0.0.1 for the owner's
//!   programs, plus the settings the tray app drives.
//! - [`models`]: keeps model files present and verified.
//!
//! - [`power`]: pauses lending on battery or in a power-saving mode.
//!
//! Lending and spending are separate: a node with lending off still serves
//! its local endpoint, so its owner can use the pool while lending nothing.

pub mod cli;
pub mod ctl;
pub mod engine;
pub mod head;
pub mod host;
pub mod link;
pub mod local_api;
pub mod memory;
pub mod models;
pub mod p2p;
pub mod power;
pub mod sandbox;
pub mod seed;
pub mod session;
pub mod source_update;
pub mod state;
pub mod update;

use hyverk_core::config::{NodeConfig, PoolTransport};
use hyverk_pool::budget::{self, Accelerator, HostMemory};
use hyverk_pool::catalog::Catalog;
use hyverk_pool::identity::{self, NodeKey};
use hyverk_pool::protocol::{EngineState, LinkPurpose, PoolStatus, Route, ROUTE_PATH};
use serde::Serialize;
use state::{Settings, StateDir};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::info;

const ROUTE_TTL: Duration = Duration::from_secs(30);
/// Requests this node sends to a remote head at once. Matches the hub's
/// per-node cap on API links, so extra requests wait here instead of
/// being refused there.
pub const REMOTE_SLOTS: usize = 4;

/// The wallet the owner set through the local API, if it parses.
fn saved_wallet(state: &StateDir) -> Option<String> {
    let text = std::fs::read_to_string(state.root().join("wallet")).ok()?;
    cli::wallet_id(text.trim()).ok()
}

/// State shared by the session and the local API.
pub struct Runtime {
    pub key: NodeKey,
    pub node_id: String,
    pub name: String,
    pub coordinator: String,
    /// The wallet this node earns into, as a public id (POOL47): the flag,
    /// `HYVERK_WALLET` or pool.toml when set, else what the owner set
    /// through the local API (`<state>/wallet`).
    pub wallet: RwLock<Option<String>>,
    /// Ends the hub session so the next hello carries a new setting (the
    /// wallet); the engine is kept and handed back.
    pub rejoin: tokio::sync::Notify,
    pub host: HostMemory,
    /// System RAM free when the node started; RAM lending is a share of it.
    pub free_ram_bytes: u64,
    pub state_dir: StateDir,
    pub settings: watch::Sender<Settings>,
    /// Debounced power source; see [`power`].
    pub power: watch::Sender<power::PowerState>,
    /// The host has been under memory pressure; see [`memory`] (POOL31).
    pub pressure: watch::Sender<bool>,
    pub view: RwLock<EngineView>,
    /// Set while this node's engine serves as head.
    pub head: RwLock<Option<Arc<head::HeadCtx>>>,
    pub remote_slots: Arc<Semaphore>,
    control_http: reqwest::Client,
    route: Mutex<Option<(Route, Instant)>>,
    /// The same for requests marked `"privacy": "trusted"` (B2).
    route_trusted: Mutex<Option<(Route, Instant)>>,
    api_forward: tokio::sync::Mutex<Option<(u64, String, link::Forwarder)>>,
    /// Cancelled by a signal or by the tray app's `POST /control/shutdown`.
    pub shutdown: CancellationToken,
    /// Self-update of a headless install; see [`update`].
    pub updates: update::Updates,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EngineView {
    pub connected: bool,
    pub generation: Option<u64>,
    pub role: Option<&'static str>,
    pub model_id: Option<String>,
    pub state: Option<EngineState>,
}

#[derive(Debug)]
pub enum RouteFailure {
    /// The pool has no serving generation; body is the hub's status.
    NotServing(Option<PoolStatus>),
    Coordinator(String),
}

impl Runtime {
    pub fn budget_bytes(&self) -> u64 {
        if self.lending_now() {
            budget::lend_budget(&self.host, self.settings.borrow().memory_fraction)
        } else {
            0
        }
    }

    /// System RAM lent next to the GPU, 0 when not lending (POOL28).
    pub fn ram_budget_bytes(&self) -> u64 {
        if self.lending_now() {
            self.ram_budget_if_lending()
        } else {
            0
        }
    }

    /// RAM budget at the current setting, whether or not lending is on.
    pub fn ram_budget_if_lending(&self) -> u64 {
        budget::ram_lend_budget(&self.host, self.free_ram_bytes, self.settings.borrow().ram_fraction)
    }

    /// Why lending is paused although the owner switched it on.
    pub fn paused(&self) -> Option<&'static str> {
        if self.settings.borrow().lending && *self.pressure.borrow() {
            return Some(hyverk_pool::protocol::PAUSE_MEMORY);
        }
        paused(&self.settings.borrow(), &self.power.borrow())
    }

    /// The owner's choice, minus a power pause.
    pub fn lending_now(&self) -> bool {
        self.settings.borrow().lending && self.paused().is_none()
    }

    /// Budget at the current fraction, whether or not lending is on.
    pub fn budget_if_lending(&self) -> u64 {
        budget::lend_budget(&self.host, self.settings.borrow().memory_fraction)
    }

    /// Earn into `wallet` from now on (`mkw_…`, a public id): saved, and
    /// the hub session starts again so the hub hears it. The engine stays.
    pub fn set_wallet(&self, wallet: &str) -> Result<String, String> {
        let id = cli::wallet_id(wallet)?;
        std::fs::write(self.state_dir.root().join("wallet"), format!("{id}\n")).map_err(|e| e.to_string())?;
        *self.wallet.write().unwrap() = Some(id.clone());
        self.rejoin.notify_one();
        Ok(id)
    }

    pub fn update_settings(
        &self,
        lending: Option<bool>,
        fraction: Option<f32>,
        pause_on_battery: Option<bool>,
        pause_on_low_power: Option<bool>,
        ram_fraction: Option<f32>,
        disk_pct: Option<u8>,
    ) -> std::io::Result<Settings> {
        let mut next = *self.settings.borrow();
        if let Some(p) = disk_pct {
            next.disk_pct = p.min(90);
            models::set_app_disk_pct(next.disk_pct);
        }
        if let Some(l) = lending {
            next.lending = l;
        }
        if let Some(p) = pause_on_battery {
            next.pause_on_battery = p;
        }
        if let Some(p) = pause_on_low_power {
            next.pause_on_low_power = p;
        }
        if let Some(f) = fraction {
            next.memory_fraction = budget::clamp_fraction(f);
        }
        if let Some(f) = ram_fraction {
            next.ram_fraction = budget::clamp_ram_fraction(f);
        }
        self.state_dir.save_settings(&next)?;
        self.settings.send_replace(next);
        Ok(next)
    }

    pub fn head_ctx(&self) -> Option<Arc<head::HeadCtx>> {
        self.head.read().unwrap().clone()
    }

    /// Where to send a request. Cached for a short time; `refresh` forces a
    /// new lookup after the cached head refused or vanished.
    pub async fn route(&self, refresh: bool) -> Result<Route, RouteFailure> {
        self.route_for(refresh, false).await
    }

    /// [`Self::route`]; `trusted` asks the hub for a copy made only of
    /// machines it trusts (pool-trust-and-balance B2) and never falls back
    /// to another.
    pub async fn route_for(&self, refresh: bool, trusted: bool) -> Result<Route, RouteFailure> {
        let cache = if trusted { &self.route_trusted } else { &self.route };
        if !refresh {
            if let Some((r, at)) = cache.lock().unwrap().as_ref() {
                if at.elapsed() < ROUTE_TTL {
                    return Ok(r.clone());
                }
            }
        }
        let body = route_body(trusted);
        let signed = self.key.sign_request("POST", ROUTE_PATH, &body, unix_now());
        let resp = self
            .control_http
            .post(format!("{}{ROUTE_PATH}", self.coordinator))
            .header("content-type", "application/json")
            .header(identity::HEADER_NODE, &signed.node)
            .header(identity::HEADER_TS, signed.ts.to_string())
            .header(identity::HEADER_NONCE, &signed.nonce)
            .header(identity::HEADER_SIG, &signed.sig)
            .body(body)
            .send()
            .await
            .map_err(|e| RouteFailure::Coordinator(e.to_string()))?;
        match resp.status() {
            s if s.is_success() => {
                let r: Route = resp.json().await.map_err(|e| RouteFailure::Coordinator(e.to_string()))?;
                *cache.lock().unwrap() = Some((r.clone(), Instant::now()));
                Ok(r)
            }
            reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                self.forget_route();
                Err(RouteFailure::NotServing(resp.json().await.ok()))
            }
            s => {
                let text = resp.text().await.unwrap_or_default();
                Err(RouteFailure::Coordinator(format!("hub answered {s}: {text}")))
            }
        }
    }

    pub fn forget_route(&self) {
        *self.route.lock().unwrap() = None;
        *self.route_trusted.lock().unwrap() = None;
    }

    /// Local address that reaches `route`'s head over API links. One
    /// forwarder per head and generation; HTTP keep-alive on top of it
    /// reuses links between requests.
    pub async fn api_forwarder(self: &Arc<Self>, route: &Route) -> std::io::Result<SocketAddr> {
        let mut slot = self.api_forward.lock().await;
        if let Some((gen, head, f)) = slot.as_ref() {
            if *gen == route.generation && *head == route.head {
                return Ok(f.addr);
            }
        }
        let f = link::Forwarder::bind(self.clone(), route.head.clone(), LinkPurpose::Api, route.generation, None, route.e2e).await?;
        let addr = f.addr;
        *slot = Some((route.generation, route.head.clone(), f));
        Ok(addr)
    }

    pub async fn forget_forwarder(&self) {
        *self.api_forward.lock().await = None;
    }

    pub async fn pool_status(&self) -> Option<PoolStatus> {
        self.control_http
            .get(format!("{}/pool/v1/status", self.coordinator))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()
    }
}

/// Lending pauses only when the owner wants it on and asked for the pause
/// that the power source now calls for: battery, or Low Power Mode.
pub fn paused(s: &Settings, p: &power::PowerState) -> Option<&'static str> {
    if !s.lending {
        None
    } else if s.pause_on_battery && p.on_battery {
        Some(hyverk_pool::protocol::PAUSE_ON_BATTERY)
    } else if s.pause_on_low_power && p.low_power {
        Some(hyverk_pool::protocol::PAUSE_LOW_POWER)
    } else {
        None
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Flags given at start over the saved settings. True when anything
/// changed, so the caller saves it. A command-line `--lend` / `--no-lend`
/// is the owner's latest word: it wins over `pool_settings.json` (a node
/// started with `--lend` whose file said off did not lend, seen on the PC).
fn apply_flags(settings: &mut Settings, pool: &hyverk_core::config::NodePoolConfig) -> bool {
    let mut changed = false;
    if let Some(l) = pool.lend_flag.filter(|l| *l != settings.lending) {
        tracing::info!(lending = l, "Lending set on the command line; saved");
        settings.lending = l;
        changed = true;
    }
    if let Some(p) = pool.pause_on_battery.filter(|p| *p != settings.pause_on_battery) {
        settings.pause_on_battery = p;
        changed = true;
    }
    if let Some(p) = pool.pause_on_low_power.filter(|p| *p != settings.pause_on_low_power) {
        settings.pause_on_low_power = p;
        changed = true;
    }
    changed
}

/// Run the node in pool mode until `shutdown`.
pub async fn run_pool_node(
    config: &NodeConfig,
    shutdown: CancellationToken,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let pool = &config.pool;
    let state_dir = StateDir::new(pool.state_dir.clone().unwrap_or_else(StateDir::default_root))?;
    // One node per state dir: a supervisor that starts the node while a
    // node that replaced itself already runs must not make a second one
    // with the same identity (POOL44). Held until this function returns.
    let _instance = source_update::single_instance(state_dir.root()).await?;
    let key = state_dir.load_or_create_key()?;
    let node_id = key.node_id();
    let mut settings = state_dir.load_settings(Settings {
        lending: pool.lend,
        memory_fraction: budget::clamp_fraction(pool.memory_fraction),
        pause_on_battery: true,
        pause_on_low_power: false,
        ram_fraction: budget::DEFAULT_RAM_FRACTION,
        disk_pct: 0,
    });
    if apply_flags(&mut settings, pool) {
        state_dir.save_settings(&settings)?;
    }
    engine::reap_stale(&state_dir.logs());
    let binaries = engine::Binaries::locate(pool.engine_dir.as_deref());
    let mut host = host::detect();
    let device = match &binaries {
        Ok(b) => {
            let d = host::pick_gpu(host::probe_devices(&b.server).await);
            if d.is_none() {
                // 0.1.37's first build: the engine could not start, and the
                // node only found out when a copy failed (2026-12-02).
                tracing::error!(engine = %b.server.display(), "The engine lists no device: it does not start here or sees no GPU; this node will not head a copy");
            }
            d
        }
        Err(e) => {
            tracing::warn!(error = %e, "Engine binaries missing; this node can spend but not lend");
            None
        }
    };
    // A GPU that only the engine sees (AMD or Intel through Vulkan) lends
    // its memory like a discrete NVIDIA card.
    if let (Accelerator::None, Some(d)) = (host.accelerator, &device) {
        host.accelerator = Accelerator::Cuda { vram_bytes: d.total_bytes };
    }
    let coordinator = config.coordinator_url.trim_end_matches('/').to_string();

    let (settings_tx, _) = watch::channel(settings);
    let (power_tx, _) = watch::channel(tokio::task::spawn_blocking(power::read).await.unwrap_or_default());
    let rt = Arc::new(Runtime {
        node_id: node_id.clone(),
        key,
        name: config.name.clone(),
        coordinator,
        wallet: RwLock::new(config.pool.wallet.clone().or_else(|| saved_wallet(&state_dir))),
        rejoin: tokio::sync::Notify::new(),
        host,
        free_ram_bytes: host::free_ram_bytes(),
        state_dir,
        settings: settings_tx,
        power: power_tx,
        pressure: watch::channel(false).0,
        view: RwLock::new(EngineView::default()),
        head: RwLock::new(None),
        remote_slots: Arc::new(Semaphore::new(REMOTE_SLOTS)),
        control_http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()?,
        route: Mutex::new(None),
        route_trusted: Mutex::new(None),
        api_forward: tokio::sync::Mutex::new(None),
        shutdown: shutdown.clone(),
        updates: Default::default(),
    });

    info!(
        version = crate::VERSION,
        node = %&node_id[..12],
        accelerator = ?rt.host.accelerator,
        device = device.as_ref().map_or("none", |d| d.name.as_str()),
        ram_gib = rt.host.total_ram_bytes / hyverk_pool::GIB,
        lending = settings.lending,
        pause_on_battery = settings.pause_on_battery,
        pause_on_low_power = settings.pause_on_low_power,
        paused = rt.paused().unwrap_or("no"),
        budget_gib = rt.budget_if_lending() as f64 / hyverk_pool::GIB as f64,
        transport = ?pool.transport,
        "Pool node starting"
    );

    // `HYVERK_CATALOG` replaces the built-in catalog, as on the hub: for a
    // private pool or a test with a small model. The hub and every member
    // must use the same file.
    let catalog = Arc::new(match std::env::var("HYVERK_CATALOG") {
        Ok(path) if !path.is_empty() => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("HYVERK_CATALOG {path}: {e}"))?;
            Catalog::parse(&text).map_err(|e| format!("HYVERK_CATALOG {path}: {e}"))?
        }
        _ => Catalog::builtin(),
    });
    let _ = session::STARTED.set(std::time::Instant::now());
    models::set_file_disk_limit_gb(pool.max_disk_gb);
    models::set_needs(&catalog);
    models::set_app_disk_pct(rt.settings.borrow().disk_pct);
    let store = Arc::new(models::ModelStore::new(rt.state_dir.models(), pool.model_files.clone())?.own_sources_only(pool.own_sources_only));

    let api = tokio::spawn(local_api::serve(rt.clone(), pool.local_api_port, shutdown.clone()));
    // Laid out by the install scripts: keep itself up to date (agentic join).
    if let Some(install) = update::Install::detect() {
        info!(root = %install.root.display(), platform = %install.platform, "Headless install; self-update on");
        tokio::spawn(update::run(rt.clone(), install, shutdown.clone()));
    } else if let Some(src) = source_update::SourceInstall::detect(rt.state_dir.root()) {
        info!(repo = %src.repo.display(), target = %src.target, "Source build; it rebuilds itself from our signed releases");
        tokio::spawn(source_update::run(rt.clone(), src, shutdown.clone()));
    }
    {
        let (rt, shutdown) = (rt.clone(), shutdown.clone());
        tokio::spawn(async move { power::watch_power(&rt.power, shutdown).await });
    }
    {
        let (rt, shutdown) = (rt.clone(), shutdown.clone());
        tokio::spawn(async move { memory::watch_memory(&rt.pressure, shutdown).await });
    }
    // Direct links are off on a trusted LAN (direct RPC) and when the
    // endpoint cannot bind; hub links always work.
    let p2p = if pool.transport == PoolTransport::Direct { None } else { p2p::P2p::start(rt.state_dir.root(), &config.coordinator_url).await };
    let sess = session::Session {
        rt: rt.clone(),
        catalog,
        store,
        binaries: binaries.ok(),
        device: device.map(|d| d.name),
        direct: pool.transport == PoolTransport::Direct,
        advertise_host: pool.advertise_host.clone(),
        rpc_port: pool.rpc_port,
        head_port: pool.head_port,
        advertised: Mutex::new("127.0.0.1".into()),
        seeder: Mutex::new(None),
        p2p: p2p.clone(),
        keep: Mutex::new(Default::default()),
        head_peer: Mutex::new(None),
        prefetch: Mutex::new(None),
    };
    sess.run(shutdown.clone()).await;
    let _ = api.await;
    // Tell peers and the relay goodbye instead of dropping the endpoint.
    if let Some(p2p) = p2p {
        p2p.endpoint.close().await;
    }
    if let Some(exe) = rt.updates.relaunch.lock().unwrap().take() {
        let log = rt.state_dir.logs().join("node-source.log");
        match source_update::relaunch(&exe, Some(&log)) {
            Ok(()) => info!(exe = %exe.display(), "New build in place; this one exits"),
            Err(e) => tracing::warn!(exe = %exe.display(), error = %e, "Could not start the new build"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The wallet set through the local API comes back after a restart;
    /// a file that does not hold a wallet id is ignored (negative control).
    #[test]
    fn a_saved_wallet_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let state = StateDir::new(d.path().to_path_buf()).unwrap();
        let id = format!("mkw_{}", "ab".repeat(32));
        std::fs::write(state.root().join("wallet"), format!("{id}\n")).unwrap();
        assert_eq!(saved_wallet(&state), Some(id));
        std::fs::write(state.root().join("wallet"), "mkwsec_not-a-public-id").unwrap();
        assert_eq!(saved_wallet(&state), None);
    }
    use super::power::PowerState;
    use super::*;

    /// The PC: `pool_settings.json` saved `lending=false`, the node started
    /// with `--lend`. The flag wins and is saved. Negative controls: with no
    /// flag the saved choice stands, also against a `pool.toml` `lend`.
    #[test]
    fn a_command_line_lend_beats_the_saved_choice() {
        let saved_off = Settings { lending: false, memory_fraction: 0.5, pause_on_battery: true, pause_on_low_power: false, ram_fraction: 0.5, disk_pct: 0 };
        let mut s = saved_off;
        let pool = hyverk_core::config::NodePoolConfig { lend: true, lend_flag: Some(true), ..Default::default() };
        assert!(apply_flags(&mut s, &pool), "changed, so it is saved");
        assert!(s.lending);

        let mut s = saved_off;
        let file_only = hyverk_core::config::NodePoolConfig { lend: true, lend_flag: None, ..Default::default() };
        assert!(!apply_flags(&mut s, &file_only));
        assert!(!s.lending, "no flag: the owner's saved switch stands");

        let mut on = Settings { lending: true, ..saved_off };
        let no_lend = hyverk_core::config::NodePoolConfig { lend_flag: Some(false), ..Default::default() };
        assert!(apply_flags(&mut on, &no_lend) && !on.lending, "--no-lend switches it off");
    }

    #[test]
    fn power_pauses_only_lending_the_owner_wants_paused() {
        let batt = PowerState { on_battery: true, low_power: false };
        let ac = PowerState::default();
        let low = PowerState { on_battery: false, low_power: true };
        let both = PowerState { on_battery: true, low_power: true };
        let s = |lending, pause_on_battery, pause_on_low_power| Settings {
            lending,
            memory_fraction: 0.5,
            pause_on_battery,
            pause_on_low_power,
            ram_fraction: 0.5,
            disk_pct: 0,
        };
        assert_eq!(paused(&s(true, true, false), &batt), Some("on_battery"));
        assert_eq!(paused(&s(true, true, false), &ac), None);
        assert_eq!(paused(&s(true, false, false), &batt), None, "the owner turned the pause off");
        assert_eq!(paused(&s(false, true, true), &batt), None, "not lending, nothing to pause");
        assert_eq!(paused(&s(true, true, false), &low), None, "Low Power Mode on mains keeps lending by default");
        assert_eq!(paused(&s(true, true, true), &low), Some("low_power"), "unless the owner asked");
        assert_eq!(paused(&s(true, false, true), &both), Some("low_power"), "battery allowed, low power not");
    }
}

/// The body of a route lookup: `{}`, or `{"privacy":"trusted"}` (B2).
fn route_body(trusted: bool) -> Vec<u8> {
    if trusted {
        format!("{{\"privacy\":\"{}\"}}", hyverk_pool::protocol::PRIVACY_TRUSTED).into_bytes()
    } else {
        b"{}".to_vec()
    }
}

/// Whether a request body asks for `"privacy": "trusted"` (B2).
pub fn wants_trusted(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|v| v["privacy"].as_str() == Some(hyverk_pool::protocol::PRIVACY_TRUSTED))
}

#[cfg(test)]
mod privacy_tests {
    use super::*;

    #[test]
    fn privacy_trusted_is_read_and_sent() {
        assert!(wants_trusted(br#"{"messages":[],"privacy":"trusted"}"#));
        // Negative controls: absent, another value, not JSON.
        assert!(!wants_trusted(br#"{"messages":[]}"#));
        assert!(!wants_trusted(br#"{"privacy":"open"}"#));
        assert!(!wants_trusted(b"privacy trusted"));
        assert_eq!(route_body(true), br#"{"privacy":"trusted"}"#.to_vec());
        assert_eq!(route_body(false), b"{}".to_vec());
    }
}

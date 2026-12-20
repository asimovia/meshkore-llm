//! Control session with the hub.
//!
//! The loop owns the WebSocket and reacts to four sources: hub messages,
//! engine events, the owner's settings, and a keepalive tick. Each
//! assignment runs in its own task so a 30 GB download never blocks a
//! `Release` or a lending switch. A new assignment first waits for the
//! previous engine to exit, so ports and memory are free before reuse.
//!
//! Engines listen on loopback. Traffic from other members arrives as link
//! offers: the node accepts the link and splices it to its own engine, so
//! nothing on this machine is reachable from outside except through a
//! signed, hub-authorized link. `direct` transport is the LAN exception for
//! RPC only.
//!
//! When the session drops, the engine keeps running for a while (POOL27):
//! the hub waits for the node on a reconnect grace, or, after a restart,
//! adopts the cluster from the node's hello (INT-2). If no session takes
//! it back in time, it stops.

use super::engine::{self, Binaries, Engine, HeadSpec, WorkerSpec};
use super::head::{self, HeadCtx};
use super::host;
use super::link::{self, Forwarder};
use super::models::ModelStore;
use super::seed::Seeder;
use super::Runtime;
use futures_util::{SinkExt, StreamExt};
use hyverk_pool::catalog::Catalog;
use hyverk_pool::identity;
use hyverk_pool::GIB;
use hyverk_pool::protocol::{
    Assignment, DirectRpc, EngineState, HeadStats, Hello, LinkOffer, LinkPurpose, Role, ToCoordinator, ToNode,
    PROTOCOL_VERSION, WS_PATH,
};
use hyverk_pool::protocol::Running as RunningReport;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Three missed pings (30 s) and the hub drops the node and replans its
/// cluster (POOL19). The prior art waited 60 s and saw requests hang.
const PING_EVERY: Duration = Duration::from_secs(10);
/// A telemetry report every sixth ping: once a minute (POOL73).
const TELEMETRY_EVERY_PINGS: u64 = 6;

/// When this process started, for the telemetry's uptime.
pub(super) static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// `line` without colour codes and with the home folder written `~`, so a
/// report carries no user name (POOL73).
fn scrub(line: &str, home: Option<&str>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            while let Some(&n) = chars.peek() {
                chars.next();
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    let out = match home.filter(|h| h.len() > 1) {
        Some(h) => out.replace(h, "~"),
        None => out,
    };
    out.chars().take(200).collect()
}

/// The last `n` lines of `path`, read from its end.
fn tail(path: &std::path::Path, n: usize) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(16 * 1024)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].iter().map(|l| l.to_string()).collect()
}
/// Nothing from the hub for this long, not even a pong, and the node drops
/// the session and reconnects (INT-6). A silent cut (wifi, sleep, a NAT
/// that forgot the flow) otherwise looks connected until TCP gives up,
/// minutes after the hub gave the node up and its grace ran out.
/// 60 s: long enough for a busy uplink or a proxy holding small frames; a
/// reconnect costs nothing since the engine stays up through it.
const PONG_TIMEOUT: Duration = Duration::from_secs(60);

/// `HYVERK_POOL_PONG_SECS` overrides [`PONG_TIMEOUT`], for a proxy that
/// holds small frames longer (the hub has the same knob for its side,
/// `HYVERK_POOL_IDLE_SECS`).
fn pong_timeout() -> Duration {
    std::env::var("HYVERK_POOL_PONG_SECS").ok().and_then(|v| v.parse().ok()).map(Duration::from_secs).unwrap_or(PONG_TIMEOUT)
}
const STATS_EVERY: Duration = Duration::from_secs(5);
/// No limit on an engine's start: only its process
/// exiting ends the wait.
const WORKER_START_TIMEOUT: Duration = hyverk_pool::NO_LIMIT;
/// A worker that took its share over the link because its disk holds the
/// reserve fetches the model to disk only once its copy has served this
/// long (POOL69): the reserve never goes before the new copy serves.
const CACHE_AFTER_SERVING: Duration = Duration::from_secs(600);
/// Loading streams the workers' share of the weights to them: 30 GB over
/// 1 GbE is about five minutes, a home uplink through the relay takes far
/// longer.
/// How often a loading head tells the hub its links still move.
const LOAD_PROGRESS_EVERY: Duration = Duration::from_secs(60);
const HEAD_START_TIMEOUT: Duration = hyverk_pool::NO_LIMIT;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A session that lasted this long resets the reconnect backoff.
const SESSION_HELD: Duration = Duration::from_secs(60);
const LOOPBACK: &str = "127.0.0.1";

pub struct Session {
    pub rt: Arc<Runtime>,
    pub catalog: Arc<Catalog>,
    pub store: Arc<ModelStore>,
    pub binaries: Option<Binaries>,
    /// Engine device name as the engine build reports it (`MTL0`, `Vulkan0`).
    pub device: Option<String>,
    /// RPC server on `advertise_host` in plain text, for a trusted LAN.
    pub direct: bool,
    pub advertise_host: Option<String>,
    pub rpc_port: u16,
    pub head_port: u16,
    pub advertised: std::sync::Mutex<String>,
    /// Serves worker weights from this node's GGUF, for the generation it
    /// was built for (POOL13).
    pub seeder: std::sync::Mutex<Option<(u64, Arc<Seeder>)>>,
    /// Direct links to cluster mates (POOL20); `None` means hub links only.
    pub p2p: Option<Arc<super::p2p::P2p>>,
    /// What outlives one hub session (POOL27).
    pub keep: std::sync::Mutex<Keep>,
    /// The latest head address for a worker generation, when the hub moved
    /// it after the assignment started (the head restarted).
    pub head_peer: std::sync::Mutex<Option<(u64, Option<String>)>>,
    /// The head's model download running ahead of its role (POOL41).
    pub prefetch: std::sync::Mutex<Option<(String, JoinHandle<()>)>>,
}

/// An engine kept through a dropped hub session, and the event channel its
/// task reports on. Company proxies reset long sockets every few minutes;
/// the hub keeps the cluster for [`KEEP_ENGINE_FOR`] and hands the same
/// assignment back on reconnect, so the engine is not restarted.
#[derive(Default)]
pub struct Keep {
    running: Option<Running>,
    events: Option<(Events, tokio::sync::mpsc::UnboundedReceiver<Outbound>)>,
    /// Bumped each time an engine is stored, so a stop timer from an
    /// earlier drop never stops the engine kept on a later one (INT-6).
    epoch: u64,
}

impl Keep {
    /// Hold `r` through a dropped session; the epoch names this drop.
    fn store(&mut self, r: Running) -> u64 {
        self.epoch += 1;
        self.running = Some(r);
        self.epoch
    }

    /// The engine stored at `epoch`, if no session took it back since and
    /// no later drop stored it again.
    fn take_stale(&mut self, epoch: u64) -> Option<Running> {
        if self.epoch == epoch {
            self.running.take()
        } else {
            None
        }
    }
}

/// How long an engine keeps running without a hub session: until a hub
/// says otherwise (a dropped session never takes the
/// engine down). The next session hands the same role back, or releases it.
const KEEP_ENGINE_FOR: Duration = hyverk_pool::NO_LIMIT;

struct Running {
    generation: u64,
    assignment: Assignment,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// What assignment tasks send back to the session loop.
enum Outbound {
    Engine(u64, EngineState),
    Stats(HeadStats),
}

type Events = UnboundedSender<Outbound>;

/// A running engine plus what must live exactly as long as it.
struct Up {
    engine: Engine,
    head: Option<Arc<HeadCtx>>,
    _forwarders: Vec<Forwarder>,
}

impl Session {
    /// Tell the hub whether the disk holds the assigned model (POOL41).
    /// The minute report (POOL73): memory, models on disk, state, the
    /// engine log's last lines. Counts and states only.
    fn telemetry(&self) -> hyverk_pool::protocol::Telemetry {
        let started = *STARTED.get_or_init(std::time::Instant::now);
        let view = self.rt.view.read().unwrap().clone();
        let state = match (&view.role, &view.state) {
            (Some(role), Some(st)) => Some(format!("{role}: {}", engine_state_word(st))),
            (None, _) if self.rt.paused().is_some() => Some(format!("paused ({})", self.rt.paused().unwrap_or(""))),
            _ => Some("waiting for a place in a copy".into()),
        };
        let logs = self.rt.state_dir.logs();
        let newest = ["engine-head.log", "engine-worker.log"]
            .iter()
            .map(|f| logs.join(f))
            .filter_map(|p| std::fs::metadata(&p).and_then(|m| m.modified()).ok().map(|t| (t, p)))
            .max_by_key(|(t, _)| *t)
            .map(|(_, p)| p);
        let home = dirs::home_dir().map(|h| h.to_string_lossy().to_string());
        let engine_log = newest.map(|p| tail(&p, 20).iter().map(|l| scrub(l, home.as_deref())).collect()).unwrap_or_default();
        hyverk_pool::protocol::Telemetry {
            free_ram_bytes: super::host::free_ram_bytes(),
            models: self.store.models_on_disk(&self.catalog),
            state,
            engine_log,
            uptime_secs: started.elapsed().as_secs(),
        }
    }

    fn tell_disk(&self) {
        if let Some(tx) = self.rt.updates.to_hub.lock().unwrap().as_ref() {
            let _ = tx.send(ToCoordinator::DiskShort { short: super::models::disk_short(), disk: Some(self.store.disk_use()) });
        }
    }

    /// POOL69: a worker serving over the link keeps the models on its disk
    /// until its copy has served [`CACHE_AFTER_SERVING`]; then, if removing
    /// them makes room, it fetches the model so the next start reads it from
    /// disk. The role ending (the copy failed or changed) cancels it.
    fn cache_after_serving(&self, model: hyverk_pool::catalog::ModelSpec, cancel: CancellationToken) {
        let store = self.store.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(CACHE_AFTER_SERVING) => {}
            }
            let (s, m) = (store.clone(), model.clone());
            if !tokio::task::spawn_blocking(move || s.make_room(&m, true)).await.unwrap_or(false) {
                return;
            }
            info!(model = %model.id, "The copy serves: fetching the model to disk for the next start");
            tokio::select! {
                _ = cancel.cancelled() => {}
                r = store.ensure_all(&model, |_, _| {}) => match r {
                    Ok(_) => { store.prune(&model.id); }
                    Err(e) => warn!(model = %model.id, error = %e, "Fetching the model after serving failed"),
                }
            }
        });
    }

    /// Fetch `model` ahead of the head's role, alongside the workers. One
    /// at a time per model; a different model replaces it. Progress goes to
    /// the hub as this generation's download. A failure is only logged: the
    /// role, when it comes, fetches again and reports it.
    fn prefetch(
        self: &Arc<Self>,
        generation: u64,
        model: hyverk_pool::catalog::ModelSpec,
        layers: Option<hyverk_pool::protocol::WorkerLayers>,
        events: Events,
    ) {
        let Some(own) = self.catalog.get(&model.id).filter(|m| m.same_files(&model)) else {
            warn!(model = %model.id, "Prefetch of a model this node does not know; ignored");
            return;
        };
        // This node's own sources, never the hub's (POOL73).
        let mut model = model;
        model.files = own.files.clone();
        let mut slot = self.prefetch.lock().unwrap();
        if let Some((id, h)) = slot.as_ref() {
            if *id == model.id && !h.is_finished() {
                return;
            }
        }
        if let Some((_, h)) = slot.take() {
            h.abort();
        }
        info!(generation, model = %model.id, "Head of a forming copy: fetching the model now");
        let me = self.clone();
        let id = model.id.clone();
        let task = tokio::spawn(async move {
            // A head that holds only its share (POOL71 phase 2): its pieces
            // now, alongside the workers.
            if let Some(l) = layers {
                let report = |done, total| {
                    let _ = events.send(Outbound::Engine(generation, EngineState::Downloading { done_bytes: done, total_bytes: total }));
                };
                if l.first_device == 0 {
                    if let Some(files) = me.share_only_files(&model).await {
                        match me.lay_out_head_share(&model, &files, &l, report).await {
                            Ok(_) => info!(model = %model.id, generation, "Head share fetched ahead"),
                            Err(e) => warn!(model = %model.id, error = %e, "Head share prefetch failed; the role will fetch again"),
                        }
                        return;
                    }
                } else if !me.direct && me.store.room_for(&model).0 > 0 {
                    // A worker's share of a copy staged ahead (the small model
                    // always ready): only its tensors.
                    if let Some(files) = shard_indexes(&model).await {
                        if let (Some(n_layer), Ok(http)) = (super::seed::layer_count(&files), reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).build()) {
                            let mine = super::seed::layers_for(&l.split_bytes, n_layer, l.first_device as usize, l.devices as usize);
                            let hashes = super::seed::tensors_of_layers(&files, &mine, n_layer);
                            let remote = super::seed::Remote::new(http, me.store.shard_dir(&model), &files);
                            let seeder = Arc::new(Seeder::remote(remote, std::path::PathBuf::new()));
                            let got = seeder.prefetch(hashes, report).await;
                            info!(model = %model.id, generation, gib = got as f64 / GIB as f64, "Worker share fetched ahead");
                            return;
                        }
                    }
                }
            }
            let store = me.store.clone();
            let m = model.clone();
            // A failover model staged ahead (generation 0, POOL59) never
            // removes what is on disk; only a head about to serve may.
            let may_remove = generation != 0;
            let _ = tokio::task::spawn_blocking(move || store.make_room(&m, may_remove)).await;
            let r = me
                .store
                .ensure_all(&model, |done, total| {
                    let _ = events.send(Outbound::Engine(generation, EngineState::Downloading { done_bytes: done, total_bytes: total }));
                })
                .await;
            match r {
                Ok(_) => info!(model = %model.id, "Model fetched ahead of the head's role"),
                Err(e) => warn!(model = %model.id, error = %e, "Prefetch failed; the role will fetch again"),
            }
        });
        *slot = Some((id, task));
    }

    /// The signed shard indexes when this node can serve `model` as a head
    /// holding only its share: our patched engine, a file system with
    /// sparse files (not Windows), the model not complete on disk already.
    async fn share_only_files(&self, model: &hyverk_pool::catalog::ModelSpec) -> Option<Vec<(String, super::seed::ShardIndex)>> {
        if self.direct || cfg!(windows) || !self.binaries.as_ref().is_some_and(|b| b.holds_share_only()) {
            return None;
        }
        if self.store.room_for(model).0 == 0 {
            return None;
        }
        shard_indexes(model).await
    }

    /// Lay out the head's share of `model` (POOL71 phase 2): its layers
    /// under the split, the tensors outside the layers, every small tensor,
    /// and the header, in sparse files. Returns the entry file and the
    /// list of tensors it does not hold, for LLAMA_RPC_HASH_INDEX.
    async fn lay_out_head_share(
        &self,
        model: &hyverk_pool::catalog::ModelSpec,
        files: &[(String, super::seed::ShardIndex)],
        l: &hyverk_pool::protocol::WorkerLayers,
        progress: impl Fn(u64, u64),
    ) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
        let n_layer = super::seed::layer_count(files).ok_or("no layers in the shard index")?;
        let mine = super::seed::layers_for(&l.split_bytes, n_layer, 0, 1);
        let dir = self.store.head_dir(model);
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
        let started = std::time::Instant::now();
        let (entry, got) = super::seed::lay_out_head(&http, &dir, files, |t| super::seed::head_holds(t, &mine, n_layer), progress)
            .await
            .map_err(|e| e.to_string())?;
        info!(layers = mine.len(), gib = got as f64 / GIB as f64, secs = started.elapsed().as_secs(), "Head share on disk, the rest stays with the workers");
        Ok((entry, dir.join("remote.idx")))
    }

    /// A worker's head came back at a new address: admit it from now on.
    fn update_worker_gate(&self, a: &Assignment) {
        let Role::Worker { head_peer, .. } = &a.role else { return };
        *self.head_peer.lock().unwrap() = Some((a.generation, head_peer.clone()));
        if let Some(p2p) = &self.p2p {
            if p2p.gate_generation() == Some(a.generation) {
                self.set_worker_gate(p2p, a.generation, head_peer.as_deref());
            }
        }
    }

    fn set_worker_gate(&self, p2p: &super::p2p::P2p, generation: u64, head_peer: Option<&str>) {
        let head = head_peer.and_then(super::p2p::parse_addr).map(|a| a.id);
        let seeder = self.seeder.lock().unwrap().as_ref().filter(|(g, _)| *g == generation).map(|(_, s)| s.clone());
        p2p.set_gate(head.map(|head| super::p2p::WorkerGate { generation, head, rpc_port: self.rpc_port, seeder }));
    }

    pub async fn run(self, shutdown: CancellationToken) {
        let me = Arc::new(self);
        let mut backoff = Duration::from_secs(1);
        while !shutdown.is_cancelled() {
            let started = std::time::Instant::now();
            let result = me.clone().connect_once(&shutdown).await;
            // A session that held for a while proves the hub reachable: a
            // reset after it (a restart of the hub, a proxy cutting the
            // connection) retries at once instead of waiting out the backoff
            // that earlier failures built up.
            if result.is_ok() || started.elapsed() >= SESSION_HELD {
                backoff = Duration::from_secs(1);
            }
            if let Err(e) = result {
                warn!(error = %e, retry_secs = backoff.as_secs(), held_secs = started.elapsed().as_secs(), "Pool session ended");
            }
            me.rt.view.write().unwrap().connected = false;
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(jitter(backoff)) => {}
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    async fn connect_once(self: Arc<Self>, shutdown: &CancellationToken) -> Result<(), String> {
        let ws_url = format!("{}{WS_PATH}", self.rt.coordinator.replacen("http", "ws", 1));
        let (ws, _) = connect_async(&ws_url).await.map_err(|e| format!("connect {ws_url}: {e}"))?;
        let (mut sink, mut stream) = ws.split();

        let nonce = match next_msg(&mut stream).await? {
            ToNode::Challenge { protocol, nonce } if protocol == PROTOCOL_VERSION => nonce,
            ToNode::Challenge { protocol, .. } => {
                return Err(format!("hub speaks protocol {protocol}, this node {PROTOCOL_VERSION}"))
            }
            other => return Err(format!("expected challenge, got {other:?}")),
        };
        let hub_key_set = hyverk_pool::order::HUB_KEY_HEX.len() == 64;
        let mut last_order = 0u64;

        let direct = if self.direct {
            let host = match &self.advertise_host {
                Some(h) => h.clone(),
                None => host::detect_advertise_host(&self.rt.coordinator)
                    .await
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| LOOPBACK.into()),
            };
            *self.advertised.lock().unwrap() = host.clone();
            // Plain RPC has no authentication: never on a public address
            // (SEC-4). The node still joins, over links.
            if hyverk_pool::protocol::is_private_host(&host) {
                Some(DirectRpc { host, port: self.rpc_port })
            } else {
                warn!(%host, "Direct RPC needs a private network address; using links");
                *self.advertised.lock().unwrap() = LOOPBACK.into();
                None
            }
        } else {
            *self.advertised.lock().unwrap() = LOOPBACK.into();
            None
        };
        let lending = self.rt.lending_now() && self.binaries.is_some();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            node_id: self.rt.node_id.clone(),
            sig: self.rt.key.sign_hello(&nonce),
            name: self.rt.name.clone(),
            version: crate::VERSION.into(),
            os: std::env::consts::OS.into(),
            host: self.rt.host,
            budget_bytes: self.rt.budget_bytes(),
            lending,
            direct,
            cached_models: self.store.cached_models(&self.catalog),
            peer: self.p2p.as_ref().and_then(|p| p.addr_json()),
            paused: self.rt.paused().map(Into::into),
            ram_budget_bytes: Some(self.rt.ram_budget_bytes()),
            running: self.running_report(),
            caps: Some(hyverk_pool::protocol::HostCaps {
                // A head holding only its share needs our patched engine and
                // sparse files (POOL71 phase 2).
                // and an engine that starts here (it lists a device).
                share_only_head: Some(
                    !self.direct && !cfg!(windows) && self.device.is_some() && self.binaries.as_ref().is_some_and(|b| b.holds_share_only()),
                ),
                // The hub forms a copy only from one engine build (POOL15).
                engine_build: self.binaries.as_ref().and_then(|b| b.build),
                ..super::host::caps(self.store.disk_free_bytes(), Some(self.rt.free_ram_bytes))
            }),
            wallet: self.rt.wallet.read().unwrap().clone(),
            lease: super::update::held_lease(self.rt.state_dir.root()),
            e2e: true,
        };
        send(&mut sink, &ToCoordinator::Hello(hello)).await?;
        match next_msg(&mut stream).await? {
            ToNode::Welcome { .. } => {}
            ToNode::Reject { reason } => return Err(format!("rejected: {reason}")),
            other => return Err(format!("expected welcome, got {other:?}")),
        }
        info!(hub = %self.rt.coordinator, direct = self.direct, lending, paused = self.rt.paused().unwrap_or("no"), "Joined pool");
        self.rt.view.write().unwrap().connected = true;
        self.rt.updates.hub_reached();

        // One event channel for the node's life, so an engine kept through a
        // dropped session still reports on the next one.
        let (ev_tx, mut ev_rx) = self.keep.lock().unwrap().events.take().unwrap_or_else(unbounded_channel::<Outbound>);
        let mut running: Option<Running> = self.keep.lock().unwrap().running.take();
        let mut settings_rx = self.rt.settings.subscribe();
        let mut power_rx = self.rt.power.subscribe();
        let mut pressure_rx = self.rt.pressure.subscribe();
        let mut retiring: Vec<JoinHandle<()>> = Vec::new();
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut heard = tokio::time::Instant::now();
        let mut pings = 0u64;
        // Messages other parts of the node send the hub (update leases).
        let (hub_tx, mut hub_rx) = unbounded_channel::<ToCoordinator>();
        *self.rt.updates.to_hub.lock().unwrap() = Some(hub_tx);
        // The monitor shows when this node last checked for an update, and
        // whether its disk is short for its model.
        self.rt.updates.tell_hub();
        self.tell_disk();

        let result = loop {
            tokio::select! {
                _ = shutdown.cancelled() => break Ok(()),
                // A new wallet: start the session again so the hello says it.
                _ = self.rt.rejoin.notified() => {
                    info!("Rejoining the hub with a new wallet");
                    break Ok(());
                }
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break Err("ping failed".into());
                    }
                    // A report every minute for remote diagnosis (POOL73).
                    pings += 1;
                    if pings % TELEMETRY_EVERY_PINGS == 1 {
                        let t = self.telemetry();
                        if send(&mut sink, &ToCoordinator::Telemetry(t)).await.is_err() {
                            break Err("telemetry send failed".into());
                        }
                    }
                }
                _ = tokio::time::sleep_until(heard + pong_timeout()) => {
                    break Err(format!("no word from the hub in {} s", pong_timeout().as_secs()));
                }
                changed = async {
                    tokio::select! {
                        c = settings_rx.changed() => c,
                        c = power_rx.changed() => c,
                        c = pressure_rx.changed() => c,
                    }
                } => {
                    if changed.is_err() {
                        break Ok(());
                    }
                    settings_rx.borrow_and_update();
                    power_rx.borrow_and_update();
                    pressure_rx.borrow_and_update();
                    // Lending off, by the owner or by the power source: stop
                    // the engine and free its memory. The hub replans the
                    // cluster without this node as soon as it reads the message.
                    let lending = self.rt.lending_now() && self.binaries.is_some();
                    let paused = self.rt.paused();
                    if !lending {
                        if let Some(r) = running.take() {
                            r.cancel.cancel();
                            retiring.push(r.handle);
                            *self.rt.view.write().unwrap() = super::EngineView { connected: true, ..Default::default() };
                        }
                    }
                    if let Some(reason) = paused {
                        info!(reason, "Lending paused by the power source");
                    }
                    let msg = ToCoordinator::Lending {
                        lending,
                        budget_bytes: self.rt.budget_bytes(),
                        paused: paused.map(Into::into),
                        ram_budget_bytes: Some(self.rt.ram_budget_bytes()),
                    };
                    if let Err(e) = send(&mut sink, &msg).await {
                        break Err(e);
                    }
                }
                Some(m) = hub_rx.recv() => {
                    if let Err(e) = send(&mut sink, &m).await {
                        break Err(e);
                    }
                }
                Some(out) = ev_rx.recv() => {
                    let msg = match out {
                        Outbound::Engine(generation, state) => {
                            let mut v = self.rt.view.write().unwrap();
                            if v.generation == Some(generation) {
                                v.state = Some(state.clone());
                            }
                            ToCoordinator::Engine { generation, state }
                        }
                        Outbound::Stats(s) => ToCoordinator::Stats(s),
                    };
                    if let Err(e) = send(&mut sink, &msg).await {
                        break Err(e);
                    }
                }
                msg = stream.next() => {
                    // Any frame, pongs included, proves the hub is there.
                    if matches!(msg, Some(Ok(_))) {
                        heard = tokio::time::Instant::now();
                    }
                    let text = match msg {
                        Some(Ok(Message::Text(t))) => t,
                        Some(Ok(Message::Close(_))) | None => break Ok(()),
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => break Err(e.to_string()),
                    };
                    let Ok(msg) = serde_json::from_str::<ToNode>(&text) else { continue };
                    // POOL73: with the hub's key built in, orders count only
                    // when signed by it, for this node and this session.
                    let msg = match msg {
                        ToNode::Signed { body, sig } if hub_key_set => {
                            match hyverk_pool::order::open(&body, &sig, hyverk_pool::order::HUB_KEY_HEX, &self.rt.node_id, &nonce, last_order, super::unix_now()) {
                                Ok(o) => {
                                    last_order = o.counter;
                                    o.order
                                }
                                Err(e) => {
                                    warn!(error = %e, "Refused an order from the hub connection");
                                    continue;
                                }
                            }
                        }
                        ToNode::Signed { .. } => continue,
                        m if hub_key_set && hyverk_pool::order::must_be_signed(&m) => {
                            warn!("Refused an unsigned order");
                            continue;
                        }
                        m => m,
                    };
                    match msg {
                        ToNode::Assign(a) => {
                            // The hub handing back what this node already runs,
                            // after a reconnect: keep the engine, report its state.
                            if running.as_ref().is_some_and(|r| r.assignment == a) {
                                let state = self.rt.view.read().unwrap().state.clone();
                                info!(generation = a.generation, "Assignment kept through the reconnect");
                                if let Some(state) = state {
                                    let _ = ev_tx.send(Outbound::Engine(a.generation, state));
                                }
                                continue;
                            }
                            // The same worker share whose head came back with
                            // a new direct-link address (it restarted for an
                            // update): keep the engine, and a download in
                            // progress, and only let the new address in. It
                            // used to restart, cancel 78 GiB of download and
                            // report Stopped (2026-11-25, Qwen3.8).
                            if let Some(r) = running.as_mut().filter(|r| same_but_head_peer(&r.assignment, &a)) {
                                info!(generation = a.generation, "Head moved; worker share kept");
                                r.assignment = a.clone();
                                self.update_worker_gate(&a);
                                let state = self.rt.view.read().unwrap().state.clone();
                                if let Some(state) = state {
                                    let _ = ev_tx.send(Outbound::Engine(a.generation, state));
                                }
                                continue;
                            }
                            if let Some(r) = running.take() {
                                r.cancel.cancel();
                                retiring.push(r.handle);
                            }
                            running = Some(self.clone().start(a, std::mem::take(&mut retiring), ev_tx.clone()));
                        }
                        ToNode::Release { generation } => {
                            if running.as_ref().is_some_and(|r| r.generation == generation) {
                                let r = running.take().unwrap();
                                r.cancel.cancel();
                                retiring.push(r.handle);
                                *self.rt.view.write().unwrap() = super::EngineView { connected: true, ..Default::default() };
                            }
                        }
                        ToNode::Link(offer) => {
                            tokio::spawn(self.clone().on_link(offer));
                        }
                        ToNode::UpdateLease { granted, .. } => self.rt.updates.on_lease(granted),
                        ToNode::Prefetch { generation, model, layers } => self.prefetch(generation, model, layers, ev_tx.clone()),
                        ToNode::Keep { models } => {
                            // What this node uses right now stays whatever the
                            // list says: the role's model and a download running.
                            let mut in_use: Vec<String> = running.iter().map(|r| r.assignment.model.id.clone()).collect();
                            if let Some((id, h)) = self.prefetch.lock().unwrap().as_ref() {
                                if !h.is_finished() {
                                    in_use.push(id.clone());
                                }
                            }
                            let me = self.clone();
                            tokio::spawn(async move {
                                let store = me.store.clone();
                                let removed = tokio::task::spawn_blocking(move || store.set_keep(&models, &in_use)).await.unwrap_or_default();
                                if !removed.is_empty() {
                                    let gib: u64 = removed.iter().map(|m| m.bytes).sum::<u64>() / GIB;
                                    info!(removed = removed.len(), gib, "Kept the hub's models; removed the rest (POOL89)");
                                    me.tell_disk();
                                }
                            });
                        }
                        ToNode::Reject { reason } => break Err(format!("rejected: {reason}")),
                        ToNode::Challenge { .. } | ToNode::Welcome { .. } | ToNode::Signed { .. } => {}
                    }
                }
            }
        };

        *self.rt.updates.to_hub.lock().unwrap() = None;
        let kept = match running.take() {
            // The session dropped but the node keeps running: hold the engine
            // for the hub to hand it back, and stop it if it does not. Also
            // when the hub closed cleanly: a hub that restarts closes every
            // session, and the new one adopts what still runs (INT-2).
            Some(r) if !shutdown.is_cancelled() => {
                let generation = r.generation;
                let epoch = self.keep.lock().unwrap().store(r);
                let me = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(KEEP_ENGINE_FOR).await;
                    let stale = me.keep.lock().unwrap().take_stale(epoch);
                    if let Some(r) = stale {
                        info!(generation, "No hub session came back for this engine; stopping it");
                        r.cancel.cancel();
                        let _ = r.handle.await;
                        *me.rt.view.write().unwrap() = super::EngineView::default();
                    }
                });
                true
            }
            Some(r) => {
                r.cancel.cancel();
                retiring.push(r.handle);
                false
            }
            None => false,
        };
        self.keep.lock().unwrap().events = Some((ev_tx, ev_rx));
        for h in retiring {
            let _ = h.await;
        }
        if kept {
            self.rt.view.write().unwrap().connected = false;
        } else {
            *self.rt.view.write().unwrap() = super::EngineView::default();
        }
        result
    }

    /// The engine kept from the last session, as the next hello reports it
    /// (INT-2 phase 3): a hub that restarted adopts the cluster instead of
    /// reloading the model on every member.
    fn running_report(&self) -> Option<RunningReport> {
        let keep = self.keep.lock().unwrap();
        let r = keep.running.as_ref()?;
        let v = self.rt.view.read().unwrap();
        let state = (v.generation == Some(r.generation)).then_some(v.state.as_ref()).flatten();
        running_report(&r.assignment, state)
    }

    /// Another member opened a link here. The hub already checked that the
    /// opener may; the node still checks that the link fits its own role
    /// and generation before touching the engine.
    async fn on_link(self: Arc<Self>, offer: LinkOffer) {
        let (generation, role) = {
            let v = self.rt.view.read().unwrap();
            (v.generation, v.role)
        };
        if generation != Some(offer.generation) {
            debug!(offered = offer.generation, ?generation, "Link for another generation ignored");
            return;
        }
        match (offer.purpose, role) {
            (LinkPurpose::Rpc, Some("worker")) => {
                // Accept (and finish any handshake) before taking the
                // engine's socket: a bogus link must not hold it.
                let io = match link::accept(&self.rt, &offer).await {
                    Ok(io) => io,
                    Err(e) => return warn!(error = %e, "RPC link accept failed"),
                };
                let tcp = match TcpStream::connect((LOOPBACK, self.rpc_port)).await {
                    Ok(t) => t,
                    Err(e) => return warn!(error = %e, "RPC link: engine not reachable"),
                };
                let seeder = self
                    .seeder
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|(g, _)| *g == offer.generation)
                    .map(|(_, s)| s.clone());
                match seeder {
                    Some(s) => link::splice_seeding(tcp, io, s).await,
                    None => link::splice(tcp, io).await,
                }
            }
            (LinkPurpose::Api, Some("head")) => {
                let Some(ctx) = self.rt.head_ctx().filter(|c| c.generation == offer.generation) else {
                    return debug!("API link before the head is ready");
                };
                match link::accept(&self.rt, &offer).await {
                    Ok(io) => head::serve_link(ctx, io, offer.from.clone()).await,
                    Err(e) => warn!(error = %e, "API link accept failed"),
                }
            }
            (purpose, role) => debug!(?purpose, ?role, "Link does not match this node's role"),
        }
    }

    fn start(self: Arc<Self>, a: Assignment, retiring: Vec<JoinHandle<()>>, events: Events) -> Running {
        let a_kept = a.clone();
        let cancel = CancellationToken::new();
        let generation = a.generation;
        {
            let mut v = self.rt.view.write().unwrap();
            v.generation = Some(generation);
            v.model_id = Some(a.model.id.clone());
            v.role = Some(match a.role {
                Role::Head { .. } => "head",
                Role::Worker { .. } => "worker",
            });
            v.state = None;
        }
        let token = cancel.clone();
        let handle = tokio::spawn(async move {
            for h in retiring {
                let _ = h.await;
            }
            if token.is_cancelled() {
                return;
            }
            let report = |s: EngineState| {
                let _ = events.send(Outbound::Engine(generation, s));
            };
            let state = match self.bring_up(&a, &token, &events).await {
                Ok(Some(mut up)) => {
                    let reporter = up.head.clone().map(|ctx| {
                        *self.rt.head.write().unwrap() = Some(ctx.clone());
                        tokio::spawn(report_stats(ctx, events.clone()))
                    });
                    report(EngineState::Ready);
                    let end = tokio::select! {
                        _ = token.cancelled() => None,
                        reason = up.engine.wait_exit() => Some(reason),
                    };
                    if let Some(r) = reporter {
                        r.abort();
                    }
                    {
                        let mut h = self.rt.head.write().unwrap();
                        if h.as_ref().is_some_and(|c| c.generation == generation) {
                            *h = None;
                        }
                    }
                    match end {
                        None => {
                            up.engine.stop().await;
                            EngineState::Stopped
                        }
                        Some(reason) => EngineState::Failed { detail: reason },
                    }
                }
                Ok(None) => EngineState::Stopped,
                Err(detail) => {
                    warn!(generation, %detail, "Assignment failed");
                    EngineState::Failed { detail }
                }
            };
            report(state);
        });
        Running { generation, assignment: a_kept, cancel, handle }
    }

    /// Start the engine for `a`. `Ok(None)` when cancelled on the way.
    async fn bring_up(&self, a: &Assignment, cancel: &CancellationToken, events: &Events) -> Result<Option<Up>, String> {
        let bins = self.binaries.as_ref().ok_or("engine binaries missing")?;
        // The hub names the model; the node only runs files it knows from
        // its own catalog, so a hub cannot push arbitrary URLs.
        let own_files = match self.catalog.get(&a.model.id) {
            // Same bytes; the hub's release may size it differently.
            Some(m) if m.same_files(&a.model) => m.files.clone(),
            _ => return Err(format!("model {} is not in this node's catalog", a.model.id)),
        };
        // Sources from this node's own catalog, never the hub's copy
        // (POOL73): the hub names a model, it never names a URL.
        let mut a = a.clone();
        a.model.files = own_files;
        let a = &a;
        let device = self
            .device
            .clone()
            .or_else(|| host::engine_device(self.rt.host.accelerator).map(String::from))
            .ok_or("no supported accelerator")?;
        let budget = self.rt.budget_bytes();
        let logs = self.rt.state_dir.logs();
        let report = |s: EngineState| {
            let _ = events.send(Outbound::Engine(a.generation, s));
        };

        match &a.role {
            Role::Worker { mem_limit_bytes, ram_bytes, head_peer, layers } => {
                let ram_budget = self.rt.ram_budget_bytes();
                check_worker_share(*mem_limit_bytes, *ram_bytes, budget, ram_budget)?;
                // The worker holds the model file too, from the same catalog
                // entry as the head, so its share loads from local disk
                // instead of through the relay (POOL13). Over a trusted LAN
                // (direct) the head sends the bytes itself.
                let llama_cache = self.rt.state_dir.root().join("llama-cache");
                // The local copy only spares the link: a worker whose disk
                // cannot hold the model (the PC on 2026-11-25: 13 GB free
                // for an 84 GB model) takes its share over the link instead
                // of failing the copy.
                // POOL71 phase 1: a worker that does not hold the whole
                // file fetches only the tensors the head asks it for, from
                // the mirror, checked against the signed shard index. It
                // never downloads the whole model.
                let local_complete = self.store.room_for(&a.model).0 == 0;
                let shards = if self.direct || local_complete { None } else { shard_indexes(&a.model).await };
                let room = if let Some(files) = shards {
                    super::models::clear_short();
                    self.tell_disk();
                    engine::reset_rpc_cache(&llama_cache.join("rpc"), &a.model.id);
                    let http = reqwest::Client::builder()
                        .connect_timeout(std::time::Duration::from_secs(15))
                        .build()
                        .map_err(|e| e.to_string())?;
                    let remote = super::seed::Remote::new(http, self.store.shard_dir(&a.model), &files);
                    info!(model = %a.model.id, "Worker share from the mirror, only the tensors this machine gets (POOL71)");
                    let seeder = Arc::new(Seeder::remote(remote, llama_cache.join("rpc")));
                    // Fetch this worker's layers now, in parallel, so the
                    // copy forms as fast as with the whole file on disk; the
                    // head's requests then hit what is already here.
                    if let (Some(l), Some(n_layer)) = (layers, super::seed::layer_count(&files)) {
                        let mine = super::seed::layers_for(&l.split_bytes, n_layer, l.first_device as usize, l.devices as usize);
                        let hashes = super::seed::tensors_of_layers(&files, &mine, n_layer);
                        info!(layers = mine.len(), tensors = hashes.len(), "Prefetching this worker's layers");
                        let started = std::time::Instant::now();
                        let got = tokio::select! {
                            _ = cancel.cancelled() => return Ok(None),
                            got = seeder.prefetch(hashes, |done, total| report(EngineState::Downloading { done_bytes: done, total_bytes: total })) => got,
                        };
                        info!(gib = got as f64 / GIB as f64, secs = started.elapsed().as_secs(), "Worker layers on disk");
                    }
                    *self.seeder.lock().unwrap() = Some((a.generation, seeder));
                    true
                } else {
                    let room = self.direct || self.store.make_room(&a.model, false);
                    self.tell_disk();
                    let missing = self.store.room_for(&a.model).0;
                    if !self.direct && !room {
                        warn!(
                            model = %a.model.id,
                            missing_gib = missing / GIB,
                            "No room on disk for the model; the share comes over the link"
                        );
                        super::models::short_over_link();
                        self.tell_disk();
                        // The models the pool no longer serves go anyway: the
                        // engine caches what it receives (ggml-rpc-server -c), and
                        // that cache needs room so the next start reads it from
                        // disk instead of the link (2026-11-25: the PC had 10 GB
                        // free for a 14 GB share).
                        self.store.prune(&a.model.id);
                    }
                    // The engine's tensor cache holds another model's weights:
                    // they are never asked for again.
                    engine::reset_rpc_cache(&llama_cache.join("rpc"), &a.model.id);
                    if !self.direct && room {
                        let files = tokio::select! {
                            _ = cancel.cancelled() => return Ok(None),
                            r = self.store.ensure_all(&a.model, |done, total| {
                                report(EngineState::Downloading { done_bytes: done, total_bytes: total })
                            }) => r.map_err(|e| e.to_string())?,
                        };
                        self.store.prune(&a.model.id);
                        self.tell_disk();
                        // Every part of a split model: the share can be in any.
                        let rpc_cache = llama_cache.join("rpc");
                        let seeder = tokio::task::spawn_blocking(move || Seeder::load(&files, rpc_cache))
                            .await
                            .map_err(|e| e.to_string())?;
                        match seeder {
                            Ok(seeder) => {
                                *self.seeder.lock().unwrap() = Some((a.generation, Arc::new(seeder)));
                            }
                            Err(e) => warn!(error = %e, "No tensor index; the share comes over the link"),
                        }
                    }
                    room
                };
                report(EngineState::Starting);
                let bind = if self.direct { self.advertised.lock().unwrap().clone() } else { LOOPBACK.into() };
                let spec = if *ram_bytes > 0 {
                    info!(gpu_gib = (*mem_limit_bytes - *ram_bytes) / GIB, ram_gib = *ram_bytes / GIB, "Worker share on the GPU and in system RAM");
                    WorkerSpec {
                        bind: bind.clone(),
                        port: self.rpc_port,
                        device: format!("{device},CPU"),
                        cpu_threads: Some(engine::cpu_share_threads()),
                    }
                } else {
                    WorkerSpec { bind: bind.clone(), port: self.rpc_port, device, cpu_threads: None }
                };
                let engine = Engine::spawn_with_env(
                    a.generation,
                    "worker",
                    &bins.rpc,
                    &engine::worker_args(&spec),
                    &engine_env(self.direct, &[("LLAMA_CACHE", llama_cache.as_os_str())]),
                    &logs.join("engine-worker.log"),
                )
                .map_err(|e| e.to_string())?;
                // Direct links from this generation's head only.
                if let Some(p2p) = &self.p2p {
                    // The hub may have moved the head while this share
                    // downloaded: use its latest address.
                    let moved = self.head_peer.lock().unwrap().clone().filter(|(g, _)| *g == a.generation).map(|(_, p)| p);
                    let head_peer = moved.unwrap_or_else(|| head_peer.clone());
                    self.set_worker_gate(p2p, a.generation, head_peer.as_deref());
                }
                if !self.direct && !room {
                    self.cache_after_serving(a.model.clone(), cancel.clone());
                }
                let addr = format!("{}:{}", url_host(&bind), self.rpc_port);
                tokio::select! {
                    _ = cancel.cancelled() => { engine.stop().await; Ok(None) }
                    r = engine::wait_tcp(&engine, &addr, WORKER_START_TIMEOUT) => {
                        r.map(|_| Some(Up { engine, head: None, _forwarders: Vec::new() }))
                    }
                }
            }
            Role::Head { peers, split_bytes } => {
                if let Some(p2p) = &self.p2p {
                    p2p.set_gate(None);
                }
                // The head also holds what the model keeps on its CPU
                // outside the layer split (Qwen3.8's n-gram table).
                let head_share = split_bytes.first().copied().unwrap_or(u64::MAX).saturating_add(a.model.head_bytes);
                if head_share > budget {
                    return Err(format!("head share {head_share} B exceeds local budget {budget} B"));
                }
                // POOL71 phase 2: with our patched engine, the head holds
                // only its share; the rest stays with the workers.
                let head_layers = hyverk_pool::protocol::WorkerLayers { split_bytes: split_bytes.clone(), first_device: 0, devices: 1 };
                let share_only = match self.share_only_files(&a.model).await {
                    Some(files) => Some(tokio::select! {
                        _ = cancel.cancelled() => return Ok(None),
                        r = self.lay_out_head_share(&a.model, &files, &head_layers, |done, total| {
                            report(EngineState::Downloading { done_bytes: done, total_bytes: total })
                        }) => r?,
                    }),
                    None => None,
                };
                let (model_path, remote_idx) = match share_only {
                    Some((entry, idx)) => {
                        super::models::clear_short();
                        self.tell_disk();
                        (entry, Some(idx))
                    }
                    None => {
                        // Disk short: the old models go first when that is
                        // enough; if not, the owner is told.
                        self.store.make_room(&a.model, true);
                        self.tell_disk();
                        let p = tokio::select! {
                            _ = cancel.cancelled() => return Ok(None),
                            r = self.store.ensure(&a.model, |done, total| {
                                report(EngineState::Downloading { done_bytes: done, total_bytes: total })
                            }) => r.map_err(|e| e.to_string())?,
                        };
                        // The new model is verified: older ones go but one
                        // reserve (POOL26, POOL69).
                        self.store.prune(&a.model.id);
                        self.tell_disk();
                        (p, None)
                    }
                };
                report(EngineState::Starting);

                let peer_devices: Vec<u8> = peers.iter().map(|p| p.devices.max(1)).collect();
                let devices = 1 + peer_devices.iter().map(|&d| d as usize).sum::<usize>();
                if split_bytes.len() != devices {
                    return Err(format!("split has {} entries for {devices} devices", split_bytes.len()));
                }
                let mut forwarders = Vec::new();
                let mut meters = Vec::with_capacity(peers.len());
                let mut rpc = Vec::with_capacity(peers.len());
                for p in peers {
                    match &p.direct {
                        Some(addr) if self.direct && hyverk_pool::protocol::is_private_host(addr) => rpc.push(addr.clone()),
                        _ => {
                            let direct = self
                                .p2p
                                .clone()
                                .and_then(|p2p| p.peer.as_deref().and_then(super::p2p::parse_addr).map(|addr| (p2p, addr)));
                            let meter = super::link::LinkMeter::new();
                            meters.push((p.node_id.clone(), meter.clone()));
                            let f = Forwarder::bind_metered(
                                self.rt.clone(),
                                p.node_id.clone(),
                                LinkPurpose::Rpc,
                                a.generation,
                                direct,
                                Some(meter),
                                p.e2e,
                            )
                            .await
                            .map_err(|e| format!("RPC forwarder: {e}"))?;
                            rpc.push(f.addr.to_string());
                            forwarders.push(f);
                        }
                    }
                }

                // Generated here and never sent anywhere: every request,
                // local or from a link, goes through `head::forward`.
                let key = identity::random_secret();
                let key_file = self.rt.state_dir.root().join("head.key");
                engine::write_key_file(&key_file, &key).map_err(|e| e.to_string())?;
                // Opt-in speculative decoding for the bake-off (POOL76).
                let draft = super::engine::mtp_draft_for(&model_path, &a.model.id);
                if let Some(d) = &draft {
                    info!(model = %a.model.id, draft = %d.display(), "Head drafts with an MTP head");
                }
                let spec = HeadSpec {
                    model_path,
                    model_id: a.model.id.clone(),
                    bind: LOOPBACK.into(),
                    port: self.head_port,
                    api_key_file: key_file,
                    local_device: device,
                    peers: rpc,
                    peer_devices,
                    split_bytes: split_bytes.clone(),
                    context: a.model.context,
                    parallel: a.model.parallel,
                    draft,
                };
                let engine = Engine::spawn_with_env(
                    a.generation,
                    "head",
                    &bins.server,
                    &engine::head_args(&spec),
                    &engine_env(self.direct, &remote_idx.as_ref().map(|p| ("LLAMA_RPC_HASH_INDEX", p.as_os_str())).into_iter().collect::<Vec<_>>()),
                    &logs.join("engine-head.log"),
                )
                .map_err(|e| e.to_string())?;
                let base = format!("http://{LOOPBACK}:{}", self.head_port);
                // Loading sends each worker its share over the link, which
                // takes most of an hour on a home uplink (Qwen3.8 to the PC:
                // 14 GB at 5 MB/s). Tell the hub it is moving, so its stall
                // timeout does not release the copy mid-load.
                let outcome = {
                    let healthy = engine::wait_healthy(&engine, &base, HEAD_START_TIMEOUT);
                    tokio::pin!(healthy);
                    let mut tick = tokio::time::interval(LOAD_PROGRESS_EVERY);
                    tick.tick().await;
                    let mut seen = link_activity(&meters);
                    loop {
                        tokio::select! {
                            _ = cancel.cancelled() => break None,
                            r = &mut healthy => break Some(r),
                            _ = tick.tick() => {
                                let now = link_activity(&meters);
                                if now != seen {
                                    seen = now;
                                    report(EngineState::Starting);
                                }
                            }
                        }
                    }
                };
                let Some(r) = outcome else {
                    engine.stop().await;
                    return Ok(None);
                };
                r.map(|_| {
                    let mut ctx = HeadCtx::new(a.generation, base, key);
                    ctx.links = meters;
                    let ctx = Arc::new(ctx);
                    Some(Up { engine, head: Some(ctx), _forwarders: forwarders })
                })
            }
        }
    }
}

/// Round trips the head's links have completed so far: it changes while
/// the head sends its workers their shares.
fn link_activity(meters: &[(String, Arc<super::link::LinkMeter>)]) -> u64 {
    meters.iter().map(|(_, m)| m.waits.load(std::sync::atomic::Ordering::Relaxed)).sum()
}

/// `b` is `a` with only the worker's head address changed.
fn same_but_head_peer(a: &Assignment, b: &Assignment) -> bool {
    match (&a.role, &b.role) {
        (
            Role::Worker { mem_limit_bytes: m1, ram_bytes: r1, head_peer: p1, .. },
            Role::Worker { mem_limit_bytes: m2, ram_bytes: r2, head_peer: p2, .. },
        ) => a.generation == b.generation && a.model == b.model && m1 == m2 && r1 == r2 && p1 != p2,
        _ => false,
    }
}

/// What a node reports about an engine it still runs. A head only once it
/// answers: a head still loading has nothing a new hub can route to. A
/// worker once its RPC server is starting or up; the hub adopts only when
/// every member is ready.
fn running_report(a: &Assignment, state: Option<&EngineState>) -> Option<RunningReport> {
    let ready = state == Some(&EngineState::Ready);
    let report = match a.role {
        Role::Head { .. } => ready,
        Role::Worker { .. } => ready || state == Some(&EngineState::Starting),
    };
    report.then(|| RunningReport { assignment: a.clone(), ready })
}

/// A worker share fits what this node lends: the GPU part in its GPU
/// budget, the RAM part in its RAM budget (POOL28).
fn check_worker_share(share: u64, ram: u64, gpu_budget: u64, ram_budget: u64) -> Result<(), String> {
    if ram > share {
        return Err(format!("RAM part {ram} B exceeds share {share} B"));
    }
    if share - ram > gpu_budget {
        return Err(format!("GPU part {} B exceeds local budget {gpu_budget} B", share - ram));
    }
    if ram > ram_budget {
        return Err(format!("RAM part {ram} B exceeds local RAM budget {ram_budget} B"));
    }
    Ok(())
}

/// Environment for an engine. Over hub links the RPC stream must stay on
/// the TCP socket the link carries: the b12606 and b12977 releases negotiate RDMA over
/// Thunderbolt on its own during HELLO, which would move the stream off the
/// link (and off the tensor seeding) whenever both ends happen to share a
/// Thunderbolt fabric, and cannot work across the internet anyway. On a
/// trusted LAN (`direct`) it stays available.
fn engine_env<'a>(direct: bool, extra: &[(&'a str, &'a std::ffi::OsStr)]) -> Vec<(&'a str, &'a std::ffi::OsStr)> {
    let mut env = extra.to_vec();
    if !direct {
        env.push(("GGML_RPC_NO_RDMA", std::ffi::OsStr::new("1")));
    }
    env
}

async fn report_stats(ctx: Arc<HeadCtx>, events: Events) {
    let mut tick = tokio::time::interval(STATS_EVERY);
    loop {
        tick.tick().await;
        if events.send(Outbound::Stats(head::stats(&ctx).await)).is_err() {
            return;
        }
    }
}

fn url_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn jitter(d: Duration) -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.subsec_nanos())
        .unwrap_or(0);
    d + Duration::from_millis((nanos % 1000) as u64)
}

async fn next_msg<S>(stream: &mut S) -> Result<ToNode, String>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.next()).await {
            Err(_) => return Err("handshake timed out".into()),
            Ok(None) => return Err("closed during handshake".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(Message::Text(t)))) => {
                return serde_json::from_str(&t).map_err(|e| format!("bad message: {e}"))
            }
            Ok(Some(Ok(_))) => continue,
        }
    }
}

async fn send<S>(sink: &mut S, msg: &ToCoordinator) -> Result<(), String>
where
    S: SinkExt<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let text = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    sink.send(Message::Text(text)).await.map_err(|e| e.to_string())
}

fn engine_state_word(s: &EngineState) -> String {
    match s {
        EngineState::Downloading { done_bytes, total_bytes } => {
            format!("downloading {}%", done_bytes.saturating_mul(100) / (*total_bytes).max(1))
        }
        EngineState::Failed { .. } => "failed".into(),
        other => format!("{other:?}").split(|c: char| !c.is_alphanumeric()).next().unwrap_or("").to_lowercase(),
    }
}

/// The signed shard index of every file of `model` (POOL71), from next to
/// each file on our mirror. `None` when any is missing or fails its
/// signature: the worker then falls back to the whole file.
async fn shard_indexes(model: &hyverk_pool::catalog::ModelSpec) -> Option<Vec<(String, super::seed::ShardIndex)>> {
    const MIRROR: &str = "https://data.meshkore.com/models/";
    // Debug builds only: a local mirror for the end-to-end canary. A
    // release binary always reads ours.
    let mirror = if cfg!(debug_assertions) {
        std::env::var("HYVERK_TEST_MIRROR").ok().filter(|m| !m.is_empty()).unwrap_or_else(|| MIRROR.to_string())
    } else {
        MIRROR.to_string()
    };
    let mirror = mirror.as_str();
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build().ok()?;
    let mut out = Vec::with_capacity(model.files.len());
    for f in &model.files {
        let url = f.urls.iter().find(|u| u.starts_with(mirror))?.clone();
        let get = |u: String| {
            let http = http.clone();
            async move {
                let r = http.get(&u).send().await.ok()?;
                r.status().is_success().then_some(())?;
                r.bytes().await.ok()
            }
        };
        let body = get(format!("{url}.shards.json")).await?;
        let sig = get(format!("{url}.shards.json.sig")).await?;
        let sig = String::from_utf8_lossy(&sig).to_string();
        if let Err(e) = hyverk_pool::release::verify_bytes(&body, &sig, hyverk_pool::release::RELEASE_KEY_HEX) {
            warn!(file = %f.name, error = %e, "A shard index fails its signature; using the whole file");
            return None;
        }
        let idx: super::seed::ShardIndex = serde_json::from_slice(&body).ok()?;
        if idx.file != f.name || idx.bytes != f.bytes {
            warn!(file = %f.name, "A shard index names another file; using the whole file");
            return None;
        }
        out.push((url, idx));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assignment(head: bool) -> Assignment {
        let model = Catalog::builtin().ranked()[0].clone();
        let role = if head {
            Role::Head { peers: vec![], split_bytes: vec![1] }
        } else {
            Role::Worker { mem_limit_bytes: 1, ram_bytes: 0, head_peer: None, layers: None }
        };
        Assignment { generation: 7, model, role }
    }

    /// INT-6: drop at t=0, back at t=5, drop again at t=100. The first
    /// drop's timer fires at t=120 and must not stop the engine kept on the
    /// second drop. Negative control: the second drop's own timer does.
    #[tokio::test]
    async fn a_stop_timer_from_an_earlier_drop_spares_a_later_one() {
        let running = || Running {
            generation: 7,
            assignment: assignment(false),
            cancel: CancellationToken::new(),
            handle: tokio::spawn(async {}),
        };
        let mut keep = Keep::default();
        let first = keep.store(running());
        let back = keep.running.take();
        assert!(back.is_some(), "the next session takes the engine back");
        let second = keep.store(back.unwrap());
        assert!(keep.take_stale(first).is_none(), "the old timer leaves the engine alone");
        assert!(keep.running.is_some());
        assert!(keep.take_stale(second).is_some(), "its own timer stops it");
    }

    /// INT-2 phase 3: the hello reports a ready head, and a worker that is
    /// starting or ready. Negative controls: a head that is still loading,
    /// a failed or stopped engine and no engine state report nothing.
    #[test]
    fn hello_reports_only_engines_a_new_hub_can_adopt() {
        let (head, worker) = (assignment(true), assignment(false));
        let r = running_report(&head, Some(&EngineState::Ready)).expect("ready head");
        assert!(r.ready);
        assert_eq!(r.assignment, head);
        assert!(running_report(&head, Some(&EngineState::Starting)).is_none());
        assert!(running_report(&head, None).is_none());
        assert!(running_report(&worker, Some(&EngineState::Ready)).is_some_and(|r| r.ready));
        assert!(running_report(&worker, Some(&EngineState::Starting)).is_some_and(|r| !r.ready));
        for s in [EngineState::Stopped, EngineState::Failed { detail: "x".into() }, EngineState::Downloading { done_bytes: 0, total_bytes: 1 }] {
            assert!(running_report(&worker, Some(&s)).is_none(), "{s:?}");
            assert!(running_report(&head, Some(&s)).is_none(), "{s:?}");
        }
    }

    #[test]
    fn worker_share_must_fit_each_device_budget() {
        // 7 GiB GPU budget, 11 GiB RAM budget.
        let (gpu, ram) = (7 * GIB, 11 * GIB);
        assert!(check_worker_share(10 * GIB, 3 * GIB, gpu, ram).is_ok());
        assert!(check_worker_share(7 * GIB, 0, gpu, ram).is_ok());
        // Negative controls: too much on the GPU, too much in RAM, a RAM
        // part that a node lending no RAM cannot take, a nonsense split.
        assert!(check_worker_share(10 * GIB, 2 * GIB, gpu, ram).is_err());
        assert!(check_worker_share(19 * GIB, 12 * GIB, gpu, ram).is_err());
        assert!(check_worker_share(8 * GIB, 1 * GIB, gpu, 0).is_err());
        assert!(check_worker_share(1 * GIB, 2 * GIB, gpu, ram).is_err());
    }

    /// A head that restarted comes back at a new address: the worker keeps
    /// its share (and its download). Negative controls: another share,
    /// another generation, or the same address are not this case.
    #[test]
    fn a_moved_head_keeps_the_worker_share() {
        let m = hyverk_pool::catalog::Catalog::builtin().ranked()[0].clone();
        let w = |g: u64, mem: u64, peer: &str| Assignment {
            generation: g,
            model: m.clone(),
            role: Role::Worker { mem_limit_bytes: mem, ram_bytes: 0, head_peer: Some(peer.into()), layers: None },
        };
        assert!(same_but_head_peer(&w(1, 5, "a"), &w(1, 5, "b")));
        assert!(!same_but_head_peer(&w(1, 5, "a"), &w(1, 6, "b")));
        assert!(!same_but_head_peer(&w(1, 5, "a"), &w(2, 5, "b")));
        assert!(!same_but_head_peer(&w(1, 5, "a"), &w(1, 5, "a")));
    }

    /// POOL73: a telemetry line carries no colour codes and no user name.
    /// Negative control: a line without either is unchanged.
    #[test]
    fn telemetry_lines_carry_no_home_path() {
        let l = "\u{1b}[32m INFO\u{1b}[0m loading model '/Users/alice/.hyverk/models/x.gguf'";
        assert_eq!(scrub(l, Some("/Users/alice")), " INFO loading model '~/.hyverk/models/x.gguf'");
        assert_eq!(scrub("srv  update_slots: all slots are idle", Some("/Users/alice")), "srv  update_slots: all slots are idle");
        assert_eq!(scrub(&"x".repeat(500), None).len(), 200);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("e.log");
        std::fs::write(&p, (0..50).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
        let t = tail(&p, 20);
        assert_eq!((t.len(), t[0].as_str(), t[19].as_str()), (20, "line 30", "line 49"));
    }

}

//! Control session with the coordinator.
//!
//! The loop owns the WebSocket and reacts to four sources: coordinator
//! messages, engine events, the owner's settings, and a keepalive tick. Each
//! assignment runs in its own task so a 30 GB download never blocks a
//! `Release` or a lending switch. A new assignment first waits for the
//! previous engine to exit, so ports and memory are free before reuse.
//!
//! When the session drops, the engine stops too: the coordinator has
//! already replanned without this node.

use super::engine::{self, Binaries, Engine, HeadSpec, WorkerSpec};
use super::host;
use super::models::ModelStore;
use super::Runtime;
use futures_util::{SinkExt, StreamExt};
use hyverk_pool::catalog::Catalog;
use hyverk_pool::protocol::{Assignment, EngineState, Hello, Role, ToCoordinator, ToNode, PROTOCOL_VERSION};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(20);
const WORKER_START_TIMEOUT: Duration = Duration::from_secs(60);
/// Loading streams the workers' share of the weights over the LAN: 30 GB
/// over 1 GbE is about five minutes, slower links take longer.
const HEAD_START_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

pub struct Session {
    pub rt: Arc<Runtime>,
    pub catalog: Arc<Catalog>,
    pub store: Arc<ModelStore>,
    pub binaries: Option<Binaries>,
    pub advertise_host: Option<String>,
    pub rpc_port: u16,
    pub head_port: u16,
    pub advertised: std::sync::Mutex<String>,
}

struct Running {
    generation: u64,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

type Events = UnboundedSender<(u64, EngineState)>;

impl Session {
    pub async fn run(self, shutdown: CancellationToken) {
        let me = Arc::new(self);
        let mut backoff = Duration::from_secs(1);
        while !shutdown.is_cancelled() {
            match me.clone().connect_once(&shutdown).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(e) => warn!(error = %e, retry_secs = backoff.as_secs(), "Pool session ended"),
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
        let ws_url = format!("{}/pool/v1/ws", self.rt.coordinator.replacen("http", "ws", 1));
        let (ws, _) = connect_async(&ws_url).await.map_err(|e| format!("connect {ws_url}: {e}"))?;
        let (mut sink, mut stream) = ws.split();

        let nonce = match next_msg(&mut stream).await? {
            ToNode::Challenge { protocol, nonce } if protocol == PROTOCOL_VERSION => nonce,
            ToNode::Challenge { protocol, .. } => {
                return Err(format!("coordinator speaks protocol {protocol}, this node {PROTOCOL_VERSION}"))
            }
            other => return Err(format!("expected challenge, got {other:?}")),
        };

        let advertise = match &self.advertise_host {
            Some(h) => h.clone(),
            None => host::detect_advertise_host(&self.rt.coordinator)
                .await
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "127.0.0.1".into()),
        };
        *self.advertised.lock().unwrap() = advertise.clone();
        let settings = *self.rt.settings.borrow();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            node_id: self.rt.node_id.clone(),
            sig: self.rt.key.sign_hello(&nonce),
            name: self.rt.name.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            host: self.rt.host,
            budget_bytes: self.rt.budget_bytes(),
            lending: settings.lending && self.binaries.is_some(),
            advertise_host: advertise.clone(),
            rpc_port: self.rpc_port,
            head_port: self.head_port,
            cached_models: self.store.cached_models(&self.catalog),
        };
        send(&mut sink, &ToCoordinator::Hello(hello)).await?;
        match next_msg(&mut stream).await? {
            ToNode::Welcome { .. } => {}
            ToNode::Reject { reason } => return Err(format!("rejected: {reason}")),
            other => return Err(format!("expected welcome, got {other:?}")),
        }
        info!(coordinator = %self.rt.coordinator, %advertise, "Joined pool");
        self.rt.view.write().unwrap().connected = true;

        let (ev_tx, mut ev_rx) = unbounded_channel::<(u64, EngineState)>();
        let mut settings_rx = self.rt.settings.subscribe();
        let mut running: Option<Running> = None;
        let mut retiring: Vec<JoinHandle<()>> = Vec::new();
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;

        let result = loop {
            tokio::select! {
                _ = shutdown.cancelled() => break Ok(()),
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break Err("ping failed".into());
                    }
                }
                changed = settings_rx.changed() => {
                    if changed.is_err() {
                        break Ok(());
                    }
                    let s = *settings_rx.borrow_and_update();
                    let lending = s.lending && self.binaries.is_some();
                    if !lending {
                        if let Some(r) = running.take() {
                            r.cancel.cancel();
                            retiring.push(r.handle);
                        }
                    }
                    let msg = ToCoordinator::Lending { lending, budget_bytes: self.rt.budget_bytes() };
                    if let Err(e) = send(&mut sink, &msg).await {
                        break Err(e);
                    }
                }
                Some((generation, state)) = ev_rx.recv() => {
                    {
                        let mut v = self.rt.view.write().unwrap();
                        if v.generation == Some(generation) {
                            v.state = Some(state.clone());
                        }
                    }
                    if let Err(e) = send(&mut sink, &ToCoordinator::Engine { generation, state }).await {
                        break Err(e);
                    }
                }
                msg = stream.next() => {
                    let text = match msg {
                        Some(Ok(Message::Text(t))) => t,
                        Some(Ok(Message::Close(_))) | None => break Ok(()),
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => break Err(e.to_string()),
                    };
                    let Ok(msg) = serde_json::from_str::<ToNode>(&text) else { continue };
                    match msg {
                        ToNode::Assign(a) => {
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
                        ToNode::Reject { reason } => break Err(format!("rejected: {reason}")),
                        ToNode::Challenge { .. } | ToNode::Welcome { .. } => {}
                    }
                }
            }
        };

        if let Some(r) = running.take() {
            r.cancel.cancel();
            retiring.push(r.handle);
        }
        for h in retiring {
            let _ = h.await;
        }
        *self.rt.view.write().unwrap() = super::EngineView::default();
        result
    }

    fn start(self: Arc<Self>, a: Assignment, retiring: Vec<JoinHandle<()>>, events: Events) -> Running {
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
                let _ = events.send((generation, s));
            };
            let state = match self.bring_up(&a, &token, &events).await {
                Ok(Some(mut engine)) => {
                    report(EngineState::Ready);
                    tokio::select! {
                        _ = token.cancelled() => {
                            engine.stop().await;
                            EngineState::Stopped
                        }
                        reason = engine.wait_exit() => EngineState::Failed { detail: reason },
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
        Running { generation, cancel, handle }
    }

    /// Start the engine for `a`. `Ok(None)` when cancelled on the way.
    async fn bring_up(
        &self,
        a: &Assignment,
        cancel: &CancellationToken,
        events: &Events,
    ) -> Result<Option<Engine>, String> {
        let bins = self.binaries.as_ref().ok_or("engine binaries missing")?;
        // The coordinator names the model; the node only runs files it knows
        // from its own catalog, so a coordinator cannot push arbitrary URLs.
        match self.catalog.get(&a.model.id) {
            Some(m) if *m == a.model => {}
            _ => return Err(format!("model {} is not in this node's catalog", a.model.id)),
        }
        let device = host::engine_device(self.rt.host.accelerator).ok_or("no supported accelerator")?;
        let budget = self.rt.budget_bytes();
        let logs = self.rt.state_dir.logs();
        let report = |s: EngineState| {
            let _ = events.send((a.generation, s));
        };
        let advertise = self.rt_advertise();

        match &a.role {
            Role::Worker { port, mem_limit_bytes } => {
                if *mem_limit_bytes > budget {
                    return Err(format!("share {mem_limit_bytes} B exceeds local budget {budget} B"));
                }
                report(EngineState::Starting);
                let spec = WorkerSpec { bind: advertise.clone(), port: *port, device: device.into() };
                let engine = Engine::spawn(
                    a.generation,
                    "worker",
                    &bins.rpc,
                    &engine::worker_args(&spec),
                    &logs.join("engine-worker.log"),
                )
                .map_err(|e| e.to_string())?;
                let addr = format!("{advertise}:{port}");
                tokio::select! {
                    _ = cancel.cancelled() => { engine.stop().await; Ok(None) }
                    r = engine::wait_tcp(&engine, &addr, WORKER_START_TIMEOUT) => r.map(|_| Some(engine)),
                }
            }
            Role::Head { port, api_key, peers, split_bytes } => {
                if split_bytes.first().copied().unwrap_or(u64::MAX) > budget {
                    return Err(format!("head share exceeds local budget {budget} B"));
                }
                let model_path = tokio::select! {
                    _ = cancel.cancelled() => return Ok(None),
                    r = self.store.ensure(&a.model, |done, total| {
                        report(EngineState::Downloading { done_bytes: done, total_bytes: total })
                    }) => r.map_err(|e| e.to_string())?,
                };
                report(EngineState::Starting);
                let key_file = self.rt.state_dir.root().join("head.key");
                engine::write_key_file(&key_file, api_key).map_err(|e| e.to_string())?;
                let spec = HeadSpec {
                    model_path,
                    bind: advertise.clone(),
                    port: *port,
                    api_key_file: key_file,
                    local_device: device.into(),
                    peers: peers.iter().map(|p| p.addr.clone()).collect(),
                    split_bytes: split_bytes.clone(),
                    context: a.model.context,
                    parallel: a.model.parallel,
                };
                let engine = Engine::spawn(
                    a.generation,
                    "head",
                    &bins.server,
                    &engine::head_args(&spec),
                    &logs.join("engine-head.log"),
                )
                .map_err(|e| e.to_string())?;
                let base = format!("http://{}:{port}", url_host(&advertise));
                tokio::select! {
                    _ = cancel.cancelled() => { engine.stop().await; Ok(None) }
                    r = engine::wait_healthy(&engine, &base, HEAD_START_TIMEOUT) => r.map(|_| Some(engine)),
                }
            }
        }
    }

    /// The address sent in the last hello. Engines bind to it so they listen
    /// on the interface the other members were told about.
    fn rt_advertise(&self) -> String {
        self.advertised.lock().unwrap().clone()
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

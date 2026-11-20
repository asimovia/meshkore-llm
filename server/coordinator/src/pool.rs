//! Pool scheduler: which nodes serve which model, generation by generation.
//!
//! A generation is one plan (model + members) with its own engine API key.
//! Lifecycle:
//!
//! 1. Forming: workers get `Assign(Worker)` and start their RPC servers.
//! 2. Once every worker reports `Ready`, the head gets `Assign(Head)`, loads
//!    the model across itself and the workers, and starts the HTTP server.
//! 3. Serving: the head reported `Ready`; `/pool/v1/route` hands out its
//!    address and key.
//!
//! Any change in the lending set re-runs placement. A plan that is still
//! feasible stays (see `hyverk_pool::placement`). A member that fails or
//! stalls is benched for a cooldown so the pool does not retry the same
//! broken node in a loop.
//!
//! All state sits behind one `std::sync::Mutex`. Every critical section is
//! short and never awaits; outbound messages go through unbounded channels
//! drained by each node's WebSocket task.

use hyverk_pool::budget::Accelerator;
use hyverk_pool::catalog::{Catalog, ModelSpec};
use hyverk_pool::identity::{self, MAX_SKEW_SECS};
use hyverk_pool::placement::{self, Candidate, Decision, Plan, Policy};
use hyverk_pool::protocol::{
    Assignment, EngineState, Hello, PoolState, PoolStatus, Role, Route, RpcPeer, ToCoordinator,
    ToNode, PROTOCOL_VERSION,
};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// How long the lending set must stay unchanged before moving to a
    /// bigger model.
    pub upgrade_after: Duration,
    /// How long a node that failed is left out of placement.
    pub failure_cooldown: Duration,
    /// A forming generation with no engine progress for this long is
    /// abandoned and its silent members benched.
    pub stall_timeout: Duration,
    pub policy: Policy,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            upgrade_after: Duration::from_secs(600),
            failure_cooldown: Duration::from_secs(300),
            stall_timeout: Duration::from_secs(900),
            policy: Policy::default(),
        }
    }
}

impl PoolConfig {
    pub fn from_env() -> Self {
        let secs = |k: &str, d: Duration| {
            std::env::var(k).ok().and_then(|v| v.parse().ok()).map(Duration::from_secs).unwrap_or(d)
        };
        let base = Self::default();
        Self {
            upgrade_after: secs("HYVERK_POOL_UPGRADE_SECS", base.upgrade_after),
            failure_cooldown: secs("HYVERK_POOL_COOLDOWN_SECS", base.failure_cooldown),
            stall_timeout: secs("HYVERK_POOL_STALL_SECS", base.stall_timeout),
            policy: Policy {
                max_members: std::env::var("HYVERK_POOL_MAX_MEMBERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(base.policy.max_members),
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RouteError {
    UnknownNode,
    NotServing,
}

pub struct PoolHub {
    catalog: Catalog,
    cfg: PoolConfig,
    inner: Mutex<Inner>,
    replay: Mutex<HashMap<String, u64>>,
}

struct NodeEntry {
    hello: Hello,
    lending: bool,
    budget_bytes: u64,
    session: u64,
    tx: UnboundedSender<ToNode>,
}

struct Generation {
    id: u64,
    plan: Plan,
    model: ModelSpec,
    api_key: String,
    states: HashMap<String, EngineState>,
    head_sent: bool,
    serving: bool,
    last_progress: Instant,
}

struct Inner {
    nodes: HashMap<String, NodeEntry>,
    next_generation: u64,
    next_session: u64,
    current: Option<Generation>,
    pool_changed_at: Instant,
    benched_until: HashMap<String, Instant>,
}

impl PoolHub {
    pub fn new(catalog: Catalog, cfg: PoolConfig) -> Self {
        Self {
            catalog,
            cfg,
            inner: Mutex::new(Inner {
                nodes: HashMap::new(),
                next_generation: 1,
                next_session: 1,
                current: None,
                pool_changed_at: Instant::now(),
                benched_until: HashMap::new(),
            }),
            replay: Mutex::new(HashMap::new()),
        }
    }

    pub fn challenge(&self) -> ToNode {
        ToNode::Challenge { protocol: PROTOCOL_VERSION, nonce: identity::random_nonce() }
    }

    /// Verify a hello against the nonce this connection was challenged with
    /// and register the node. Returns the session id the caller passes back
    /// to [`PoolHub::disconnect`].
    pub fn admit(&self, nonce: &str, hello: Hello, tx: UnboundedSender<ToNode>) -> Result<u64, String> {
        if hello.protocol != PROTOCOL_VERSION {
            return Err(format!("protocol {} not supported, need {PROTOCOL_VERSION}", hello.protocol));
        }
        identity::verify_hello(&hello.node_id, nonce, &hello.sig).map_err(|e| e.to_string())?;
        if hello.advertise_host.is_empty() || hello.advertise_host.len() > 253 {
            return Err("advertise_host must be a host name or IP".into());
        }

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        let session = inner.next_session;
        inner.next_session += 1;
        let node_id = hello.node_id.clone();
        let entry = NodeEntry {
            lending: hello.lending,
            budget_bytes: hello.budget_bytes,
            hello,
            session,
            tx,
        };
        let _ = entry.tx.send(ToNode::Welcome { node_id: node_id.clone() });
        if let Some(old) = inner.nodes.insert(node_id.clone(), entry) {
            info!(node = %short(&node_id), old_session = old.session, "Node reconnected; old session replaced");
        }
        info!(
            node = %short(&node_id),
            name = %inner.nodes[&node_id].hello.name,
            budget_gib = gib(inner.nodes[&node_id].budget_bytes),
            lending = inner.nodes[&node_id].lending,
            "Pool node admitted"
        );
        inner.pool_changed_at = now;
        self.reconcile(&mut inner, now);
        Ok(session)
    }

    pub fn disconnect(&self, node_id: &str, session: u64) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if inner.nodes.get(node_id).map(|n| n.session) != Some(session) {
            return;
        }
        inner.nodes.remove(node_id);
        info!(node = %short(node_id), "Pool node left");
        inner.pool_changed_at = now;
        self.reconcile(&mut inner, now);
    }

    pub fn on_message(&self, node_id: &str, msg: ToCoordinator) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        match msg {
            ToCoordinator::Hello(_) => warn!(node = %short(node_id), "Duplicate hello ignored"),
            ToCoordinator::Lending { lending, budget_bytes } => {
                let Some(n) = inner.nodes.get_mut(node_id) else { return };
                if n.lending == lending && n.budget_bytes == budget_bytes {
                    return;
                }
                n.lending = lending;
                n.budget_bytes = budget_bytes;
                info!(node = %short(node_id), lending, budget_gib = gib(budget_bytes), "Lending changed");
                inner.pool_changed_at = now;
                self.reconcile(&mut inner, now);
            }
            ToCoordinator::Engine { generation, state } => {
                let Some(g) = inner.current.as_mut() else { return };
                if g.id != generation || !g.plan.contains(node_id) {
                    return;
                }
                g.last_progress = now;
                let failed = matches!(state, EngineState::Failed { .. } | EngineState::Stopped);
                if let EngineState::Failed { detail } = &state {
                    warn!(node = %short(node_id), generation, %detail, "Engine failed");
                }
                let head_ready = node_id == g.plan.head() && state == EngineState::Ready;
                g.states.insert(node_id.to_string(), state);
                if head_ready && !g.serving {
                    g.serving = true;
                    info!(generation, model = %g.model.id, members = g.plan.members.len(), "Pool serving");
                }
                if failed {
                    inner.benched_until.insert(node_id.to_string(), now + self.cfg.failure_cooldown);
                }
                self.reconcile(&mut inner, now);
            }
        }
    }

    /// Periodic housekeeping: cooldown expiry, stalled generations, upgrades.
    pub fn tick(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        let before = inner.benched_until.len();
        inner.benched_until.retain(|_, until| *until > now);
        if inner.benched_until.len() != before {
            inner.pool_changed_at = now;
        }

        let stalled: Vec<String> = match inner.current.as_ref() {
            Some(g) if !g.serving && now.duration_since(g.last_progress) > self.cfg.stall_timeout => g
                .plan
                .members
                .iter()
                .filter(|m| g.states.get(&m.node_id) != Some(&EngineState::Ready))
                .map(|m| m.node_id.clone())
                .collect(),
            _ => vec![],
        };
        for id in stalled {
            warn!(node = %short(&id), "Generation stalled on this node; benching it");
            inner.benched_until.insert(id, now + self.cfg.failure_cooldown);
        }
        self.reconcile(&mut inner, now);
        drop(inner);

        let wall = unix_now();
        self.replay.lock().unwrap().retain(|_, expires| *expires > wall);
    }

    /// Where a registered node should send its owner's request.
    pub fn route(&self, node_id: &str) -> Result<Route, RouteError> {
        let inner = self.inner.lock().unwrap();
        if !inner.nodes.contains_key(node_id) {
            return Err(RouteError::UnknownNode);
        }
        let g = inner.current.as_ref().filter(|g| g.serving).ok_or(RouteError::NotServing)?;
        let head = inner.nodes.get(g.plan.head()).ok_or(RouteError::NotServing)?;
        Ok(Route {
            generation: g.id,
            model_id: g.model.id.clone(),
            model_name: g.model.name.clone(),
            base_url: format!("http://{}:{}", url_host(&head.hello.advertise_host), head.hello.head_port),
            api_key: g.api_key.clone(),
            context: g.model.context,
        })
    }

    pub fn status(&self) -> PoolStatus {
        let inner = self.inner.lock().unwrap();
        let lending: Vec<&NodeEntry> = inner.nodes.values().filter(|n| n.lending).collect();
        let g = inner.current.as_ref();
        PoolStatus {
            state: match g {
                None => PoolState::Idle,
                Some(g) if g.serving => PoolState::Serving,
                Some(_) => PoolState::Forming,
            },
            generation: g.map(|g| g.id),
            model_id: g.map(|g| g.model.id.clone()),
            model_name: g.map(|g| g.model.name.clone()),
            members: g.map_or(0, |g| g.plan.members.len()),
            nodes_online: inner.nodes.len(),
            nodes_lending: lending.len(),
            lent_bytes: lending.iter().map(|n| n.budget_bytes).sum(),
        }
    }

    /// Record a signed-request nonce. False when it was already used inside
    /// the replay window.
    pub fn remember_nonce(&self, node_id: &str, nonce: &str) -> bool {
        let key = format!("{node_id}:{nonce}");
        let expires = unix_now() + 2 * MAX_SKEW_SECS;
        let mut replay = self.replay.lock().unwrap();
        if replay.contains_key(&key) {
            return false;
        }
        replay.insert(key, expires);
        true
    }

    fn reconcile(&self, inner: &mut Inner, now: Instant) {
        let candidates: Vec<Candidate> = inner
            .nodes
            .values()
            .filter(|n| n.lending && n.hello.host.accelerator != Accelerator::None)
            .filter(|n| !inner.benched_until.get(&n.hello.node_id).is_some_and(|t| *t > now))
            .map(|n| Candidate {
                node_id: n.hello.node_id.clone(),
                budget_bytes: n.budget_bytes,
                cached_models: n.hello.cached_models.clone(),
            })
            .collect();

        let upgrade_allowed = now.duration_since(inner.pool_changed_at) >= self.cfg.upgrade_after;
        let decision = placement::decide(
            &self.catalog,
            &candidates,
            inner.current.as_ref().map(|g| &g.plan),
            upgrade_allowed,
            self.cfg.policy,
        );

        match decision {
            Decision::Keep => {}
            Decision::Idle => {
                if inner.current.is_some() {
                    info!("Nothing fits the lending nodes; pool idle");
                }
                release_current(inner);
            }
            Decision::Switch(plan) => {
                release_current(inner);
                self.start_generation(inner, plan, now);
            }
        }

        maybe_send_head(inner);
    }

    fn start_generation(&self, inner: &mut Inner, plan: Plan, now: Instant) {
        let Some(model) = self.catalog.get(&plan.model_id).cloned() else { return };
        let id = inner.next_generation;
        inner.next_generation += 1;
        info!(
            generation = id,
            model = %model.id,
            footprint_gib = gib(model.footprint_bytes()),
            members = plan.members.len(),
            head = %short(plan.head()),
            "New generation"
        );
        for m in plan.members.iter().skip(1) {
            if let Some(n) = inner.nodes.get(&m.node_id) {
                let _ = n.tx.send(ToNode::Assign(Assignment {
                    generation: id,
                    model: model.clone(),
                    role: Role::Worker { port: n.hello.rpc_port, mem_limit_bytes: m.share_bytes },
                }));
            }
        }
        inner.current = Some(Generation {
            id,
            plan,
            model,
            api_key: identity::random_secret(),
            states: HashMap::new(),
            head_sent: false,
            serving: false,
            last_progress: now,
        });
    }
}

fn release_current(inner: &mut Inner) {
    let Some(g) = inner.current.take() else { return };
    for m in &g.plan.members {
        if let Some(n) = inner.nodes.get(&m.node_id) {
            let _ = n.tx.send(ToNode::Release { generation: g.id });
        }
    }
    info!(generation = g.id, model = %g.model.id, "Generation released");
}

/// The head connects to every worker at start-up, so it is only assigned
/// once all of them listen.
fn maybe_send_head(inner: &mut Inner) {
    let Some(g) = inner.current.as_mut() else { return };
    if g.head_sent {
        return;
    }
    let workers_ready = g
        .plan
        .members
        .iter()
        .skip(1)
        .all(|m| g.states.get(&m.node_id) == Some(&EngineState::Ready));
    if !workers_ready {
        return;
    }
    let mut peers = Vec::with_capacity(g.plan.members.len() - 1);
    for m in g.plan.members.iter().skip(1) {
        let Some(n) = inner.nodes.get(&m.node_id) else { return };
        peers.push(RpcPeer {
            node_id: m.node_id.clone(),
            addr: format!("{}:{}", url_host(&n.hello.advertise_host), n.hello.rpc_port),
        });
    }
    let Some(head) = inner.nodes.get(g.plan.head()) else { return };
    let _ = head.tx.send(ToNode::Assign(Assignment {
        generation: g.id,
        model: g.model.clone(),
        role: Role::Head {
            port: head.hello.head_port,
            api_key: g.api_key.clone(),
            peers,
            split_bytes: g.plan.members.iter().map(|m| m.share_bytes).collect(),
        },
    }));
    g.head_sent = true;
    info!(generation = g.id, head = %short(g.plan.head()), "Head assigned");
}

fn url_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn short(node_id: &str) -> &str {
    &node_id[..node_id.len().min(12)]
}

fn gib(bytes: u64) -> f64 {
    (bytes as f64 / hyverk_pool::GIB as f64 * 10.0).round() / 10.0
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyverk_pool::budget::HostMemory;
    use hyverk_pool::catalog::ModelFile;
    use hyverk_pool::identity::NodeKey;
    use hyverk_pool::GIB;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    fn catalog() -> Catalog {
        let m = |id: &str, rank: u32, weights: u64| ModelSpec {
            id: id.into(),
            name: id.into(),
            rank,
            license: "MIT".into(),
            params_total_b: 1.0,
            params_active_b: 1.0,
            context: 4096,
            parallel: 1,
            overhead_pct: 0,
            files: vec![ModelFile {
                name: format!("{id}.gguf"),
                bytes: weights * GIB,
                sha256: "0".repeat(64),
                urls: vec![],
            }],
        };
        Catalog::from_models(vec![m("small", 10, 20), m("mid", 20, 40)]).unwrap()
    }

    fn hub(upgrade_after: Duration) -> PoolHub {
        PoolHub::new(
            catalog(),
            PoolConfig { upgrade_after, ..PoolConfig::default() },
        )
    }

    struct FakeNode {
        key: NodeKey,
        rx: UnboundedReceiver<ToNode>,
        session: u64,
    }

    impl FakeNode {
        fn id(&self) -> String {
            self.key.node_id()
        }

        fn drain(&mut self) -> Vec<ToNode> {
            let mut out = vec![];
            while let Ok(m) = self.rx.try_recv() {
                out.push(m);
            }
            out
        }
    }

    fn join(hub: &PoolHub, name: &str, budget_gib: u64) -> FakeNode {
        let key = NodeKey::generate();
        let nonce = "nonce-1";
        let (tx, rx) = unbounded_channel();
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            node_id: key.node_id(),
            sig: key.sign_hello(nonce),
            name: name.into(),
            version: "test".into(),
            os: "macos".into(),
            host: HostMemory { total_ram_bytes: 48 * GIB, accelerator: Accelerator::AppleUnified },
            budget_bytes: budget_gib * GIB,
            lending: true,
            advertise_host: format!("{name}.lan"),
            rpc_port: 50052,
            head_port: 18200,
            cached_models: vec![],
        };
        let session = hub.admit(nonce, hello, tx).expect("admitted");
        FakeNode { key, rx, session }
    }

    fn assignment(msgs: &[ToNode]) -> Option<&Assignment> {
        msgs.iter().find_map(|m| match m {
            ToNode::Assign(a) => Some(a),
            _ => None,
        })
    }

    #[test]
    fn rejects_bad_signature_and_wrong_protocol() {
        let hub = hub(Duration::ZERO);
        let key = NodeKey::generate();
        let (tx, _rx) = unbounded_channel();
        let mut hello = Hello {
            protocol: PROTOCOL_VERSION,
            node_id: key.node_id(),
            sig: key.sign_hello("a"),
            name: "x".into(),
            version: "t".into(),
            os: "linux".into(),
            host: HostMemory { total_ram_bytes: GIB, accelerator: Accelerator::None },
            budget_bytes: 0,
            lending: false,
            advertise_host: "x".into(),
            rpc_port: 1,
            head_port: 2,
            cached_models: vec![],
        };
        assert!(hub.admit("b", hello.clone(), tx.clone()).is_err());
        hello.protocol = 99;
        assert!(hub.admit("a", hello, tx).is_err());
    }

    #[test]
    fn single_node_becomes_head_and_serves() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let msgs = a.drain();
        assert!(matches!(msgs[0], ToNode::Welcome { .. }));
        let asg = assignment(&msgs).expect("head assignment");
        let Role::Head { peers, split_bytes, .. } = &asg.role else { panic!("expected head") };
        assert!(peers.is_empty());
        assert_eq!(split_bytes, &vec![20 * GIB]);
        assert_eq!(hub.status().state, PoolState::Forming);
        assert_eq!(hub.route(&a.id()), Err(RouteError::NotServing));

        hub.on_message(&a.id(), ToCoordinator::Engine { generation: asg.generation, state: EngineState::Ready });
        let route = hub.route(&a.id()).unwrap();
        assert_eq!(route.base_url, "http://a.lan:18200");
        assert_eq!(route.model_id, "small");
        assert_eq!(hub.status().state, PoolState::Serving);
    }

    #[test]
    fn upgrade_waits_for_stable_pool() {
        let hub = hub(Duration::from_secs(3600));
        let mut a = join(&hub, "a", 23);
        assert_eq!(assignment(&a.drain()).unwrap().model.id, "small");
        let _b = join(&hub, "b", 23);
        assert_eq!(hub.status().model_id.as_deref(), Some("small"));
    }

    #[test]
    fn head_waits_for_workers() {
        let hub = hub(Duration::ZERO);
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"));
        let gen = hub.status().generation.unwrap();

        let in_gen = |msgs: Vec<ToNode>| {
            msgs.into_iter().rev().find_map(|m| match m {
                ToNode::Assign(a) if a.generation == gen => Some(a),
                _ => None,
            })
        };
        let (worker, head, worker_host) = match (in_gen(x.drain()), in_gen(y.drain())) {
            (Some(a), None) => {
                assert!(matches!(a.role, Role::Worker { .. }));
                (&x, &mut y, "x.lan")
            }
            (None, Some(a)) => {
                assert!(matches!(a.role, Role::Worker { .. }));
                (&y, &mut x, "y.lan")
            }
            other => panic!("expected exactly one worker assignment, got {other:?}"),
        };

        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        let msgs = head.drain();
        let asg = assignment(&msgs).expect("head assigned after worker ready");
        let Role::Head { peers, split_bytes, .. } = &asg.role else { panic!("expected head") };
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].addr, format!("{worker_host}:50052"));
        assert_eq!(peers[0].node_id, worker.id());
        assert_eq!(split_bytes.iter().sum::<u64>(), 40 * GIB);
    }

    #[test]
    fn member_leaving_releases_and_replans() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let mut b = join(&hub, "b", 23);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"));
        a.drain();
        b.drain();

        hub.disconnect(&b.id(), b.session);
        assert_eq!(hub.status().model_id.as_deref(), Some("small"));
        let msgs = a.drain();
        assert!(msgs.iter().any(|m| matches!(m, ToNode::Release { .. })));
        assert!(assignment(&msgs).is_some());
    }

    #[test]
    fn failed_engine_benches_node() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let gen = assignment(&a.drain()).unwrap().generation;
        hub.on_message(
            &a.id(),
            ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "oom".into() } },
        );
        assert_eq!(hub.status().state, PoolState::Idle);
        // Still benched: a fresh tick does not reassign.
        hub.tick();
        assert_eq!(hub.status().state, PoolState::Idle);
    }

    #[test]
    fn pausing_lending_keeps_route_access_but_leaves_plan() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let mut b = join(&hub, "b", 23);
        a.drain();
        b.drain();
        hub.on_message(&b.id(), ToCoordinator::Lending { lending: false, budget_bytes: 23 * GIB });
        let st = hub.status();
        assert_eq!(st.model_id.as_deref(), Some("small"));
        assert_eq!(st.nodes_lending, 1);
        assert_eq!(st.nodes_online, 2);
        // b is still a registered node, so it may ask for routes.
        assert_ne!(hub.route(&b.id()), Err(RouteError::UnknownNode));
    }

    #[test]
    fn stale_session_disconnect_is_ignored() {
        let hub = hub(Duration::ZERO);
        let a = join(&hub, "a", 23);
        hub.disconnect(&a.id(), a.session + 100);
        assert_eq!(hub.status().nodes_online, 1);
    }

    #[test]
    fn nonce_replay_is_detected() {
        let hub = hub(Duration::ZERO);
        assert!(hub.remember_nonce("n", "1"));
        assert!(!hub.remember_nonce("n", "1"));
        assert!(hub.remember_nonce("n", "2"));
    }

    #[test]
    fn ipv6_hosts_are_bracketed() {
        assert_eq!(url_host("fe80::1"), "[fe80::1]");
        assert_eq!(url_host("10.0.0.2"), "10.0.0.2");
    }
}

//! Direct links between nodes (POOL20): QUIC with NAT hole punching (iroh).
//!
//! The hub relay puts a second internet trip into every RPC call of every
//! token. When two members can reach each other, the head's RPC traffic
//! goes straight to the worker instead:
//!
//! - Every node binds an iroh endpoint with its own key (`p2p.key` in the
//!   state dir) and sends its address in the hello. The hub passes it on,
//!   opaque: the worker's address to the head in `RpcPeer::peer`, and the
//!   head's id to the worker in `Role::Worker::head_peer`.
//! - The worker accepts connections only from its current head's id, and
//!   only on [`ALPN`]. Each QUIC stream becomes one TCP connection to its
//!   loopback `ggml-rpc-server`, through the same tensor seeding as a hub
//!   link.
//! - The head dials the worker. When the direct path cannot be made, the
//!   connection goes through the hub link as before, so nothing breaks
//!   where hole punching fails.
//!
//! The relay is ours, on the hub's host, and there is no address lookup
//! (POOL27): nothing goes to a third party. Traffic stays end-to-end
//! encrypted by QUIC; the relay only forwards it. The link log says which path
//! was used and its round trip, so a measurement always names its path
//! (POOL18).

use super::seed::{forward_commands, Seeder};
use iroh::endpoint::{presets, Connection};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tracing::{debug, info, warn};

pub const ALPN: &[u8] = b"meshkore-llm/rpc/1";
const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Tries at a direct connection before an RPC stream settles for the hub
/// link, and the pause between them. llama.cpp opens its RPC connections
/// once, when the model loads, and keeps them for the life of the cluster:
/// a stream that falls back stays on the hub (two internet trips per token)
/// until the cluster reforms. Half a minute of patience at load time is
/// cheap against that (audit PERF-1).
const DIRECT_ATTEMPTS: usize = 3;
const DIRECT_PAUSE: Duration = Duration::from_secs(2);
/// After a peer could not be reached with full patience, later streams to
/// it try once: on a network that blocks QUIC, every connection would
/// otherwise wait the whole time again.
const GAVE_UP_FOR: Duration = Duration::from_secs(300);

/// Run `attempt` up to `attempts` times, `pause` apart, until it succeeds.
pub async fn with_patience<T, F, Fut>(attempts: usize, pause: Duration, mut attempt: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut last = String::from("no attempt made");
    for i in 0..attempts.max(1) {
        if i > 0 {
            tokio::time::sleep(pause).await;
        }
        match attempt().await {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Peers a patient connect failed for, and when.
#[derive(Default)]
pub struct GaveUp(Mutex<HashMap<EndpointId, std::time::Instant>>);

impl GaveUp {
    /// How many tries a stream to `peer` gets now.
    pub fn attempts(&self, peer: &EndpointId, now: std::time::Instant) -> usize {
        match self.0.lock().unwrap().get(peer) {
            Some(at) if now.duration_since(*at) < GAVE_UP_FOR => 1,
            _ => DIRECT_ATTEMPTS,
        }
    }

    pub fn record(&self, peer: EndpointId, reached: bool, now: std::time::Instant) {
        let mut m = self.0.lock().unwrap();
        if reached {
            m.remove(&peer);
        } else {
            m.insert(peer, now);
        }
    }
}

/// Longest address string accepted from the hub.
pub const MAX_ADDR_LEN: usize = 2048;

/// What a worker accepts right now: connections from one head, into one
/// local port.
#[derive(Clone)]
pub struct WorkerGate {
    pub generation: u64,
    pub head: EndpointId,
    pub rpc_port: u16,
    pub seeder: Option<Arc<Seeder>>,
}

pub struct P2p {
    pub endpoint: Endpoint,
    gate: Mutex<Option<WorkerGate>>,
    conns: Mutex<HashMap<EndpointId, Connection>>,
    /// Connections this worker accepted, with the gate (generation, head)
    /// they came in under. Closed when the gate changes (SEC-4).
    accepted: Mutex<Vec<(u64, EndpointId, Connection)>>,
    gave_up: GaveUp,
}

/// Whether a connection accepted under `(generation, head)` may go on with
/// the gate as it is now.
pub fn gate_admits(now: Option<(u64, EndpointId)>, generation: u64, head: EndpointId) -> bool {
    now == Some((generation, head))
}

/// The node's iroh key, created once next to the identity key.
fn load_key(path: &Path) -> std::io::Result<SecretKey> {
    if let Ok(b) = std::fs::read(path) {
        if let Ok(bytes) = <[u8; 32]>::try_from(b.as_slice()) {
            return Ok(SecretKey::from_bytes(&bytes));
        }
    }
    let key = SecretKey::generate();
    std::fs::write(path, key.to_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}

/// Our production hub's relay, on a machine of its own (POOL75): a hub
/// deploy no longer restarts it, so a copy riding the relay keeps its link.
pub const PRODUCTION_HUB: &str = "https://llm.meshkore.com";
pub const PRODUCTION_RELAY: &str = "https://relay.llm.meshkore.com";

/// The relay: ours on its own machine for the production hub, the hub's
/// own host (`<hub>/relay`) for any other https hub, none for an `http://`
/// test hub. Never the default (number 0) relays.
pub fn relay_mode(hub_url: &str) -> iroh::RelayMode {
    let hub = hub_url.trim_end_matches('/');
    let relay = if hub == PRODUCTION_HUB { PRODUCTION_RELAY } else { hub };
    match relay.parse::<iroh::RelayUrl>() {
        Ok(url) if hub_url.starts_with("https://") => iroh::RelayMode::Custom(iroh::RelayMap::from(url)),
        _ => iroh::RelayMode::Disabled,
    }
}

pub fn parse_addr(s: &str) -> Option<EndpointAddr> {
    if s.len() > MAX_ADDR_LEN {
        return None;
    }
    serde_json::from_str(s).ok()
}

impl P2p {
    /// Bind the endpoint. `None` when the machine cannot (no network); the
    /// node then uses hub links only.
    pub async fn start(state_dir: &Path, hub_url: &str) -> Option<Arc<Self>> {
        let key = match load_key(&state_dir.join("p2p.key")) {
            Ok(k) => k,
            Err(e) => {
                warn!(error = %e, "No p2p key; direct links off");
                return None;
            }
        };
        // Our relay, on the hub's own host, and no address lookup (POOL27):
        // the hub passes addresses, so nothing leaves for a third party. The
        // QUIC connection rides out a reset relay socket, which company
        // proxies do every few minutes.
        let relay = relay_mode(hub_url);
        let endpoint = match Endpoint::builder(presets::Minimal)
            .relay_mode(relay)
            .clear_address_lookup()
            // The relay is HTTPS. Trust what the OS trusts, so a network whose
            // TLS goes through a company CA in the system keychain reaches it.
            .ca_tls_config(iroh::tls::CaTlsConfig::system())
            .secret_key(key).alpns(vec![ALPN.to_vec()]).bind().await {
            Ok(e) => e,
            Err(e) => {
                warn!(error = %e, "Could not bind the p2p endpoint; direct links off");
                return None;
            }
        };
        // The relay makes the address reachable behind NAT; without it the
        // address still carries the local candidates.
        let _ = tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online()).await;
        let p2p = Arc::new(Self {
            endpoint,
            gate: Mutex::new(None),
            conns: Mutex::new(HashMap::new()),
            accepted: Mutex::new(Vec::new()),
            gave_up: GaveUp::default(),
        });
        tokio::spawn(accept_loop(p2p.clone()));
        info!(id = %p2p.endpoint.id().fmt_short(), "Direct links ready");
        Some(p2p)
    }

    /// This node's address for the hello, as JSON.
    pub fn addr_json(&self) -> Option<String> {
        serde_json::to_string(&self.endpoint.addr()).ok().filter(|s| s.len() <= MAX_ADDR_LEN)
    }

    /// Admit direct links from this head for this generation only. Links
    /// already open under another gate are closed: they reached the RPC
    /// server under a head or generation that no longer holds (SEC-4).
    /// The generation the worker gate admits, if any.
    pub fn gate_generation(&self) -> Option<u64> {
        self.gate.lock().unwrap().as_ref().map(|g| g.generation)
    }

    pub fn set_gate(&self, gate: Option<WorkerGate>) {
        let now = gate.as_ref().map(|g| (g.generation, g.head));
        *self.gate.lock().unwrap() = gate;
        self.accepted.lock().unwrap().retain(|(generation, head, c)| {
            let keep = gate_admits(now, *generation, *head) && c.close_reason().is_none();
            if !keep {
                c.close(2u32.into(), b"gate changed");
            }
            keep
        });
    }

    fn current_gate(&self) -> Option<(u64, EndpointId)> {
        self.gate.lock().unwrap().as_ref().map(|g| (g.generation, g.head))
    }

    /// A connection to `addr`, reused while it lives.
    async fn connection(&self, addr: &EndpointAddr) -> Result<Connection, String> {
        if let Some(c) = self.conns.lock().unwrap().get(&addr.id).cloned() {
            if c.close_reason().is_none() {
                return Ok(c);
            }
        }
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(addr.clone(), ALPN))
            .await
            .map_err(|_| "direct connect timed out".to_string())?
            .map_err(|e| e.to_string())?;
        let (path, rtt) = path_of(&conn);
        info!(peer = %addr.id.fmt_short(), path, net = network_of(&conn), rtt_ms = rtt.as_millis() as u64, "Direct link up");
        self.conns.lock().unwrap().insert(addr.id, conn.clone());
        Ok(conn)
    }

    /// Carry one local TCP connection from the head's engine to the worker
    /// at `addr`. `Err(tcp)` gives the socket back when no direct stream
    /// could be opened, so the caller can use a hub link instead.
    pub async fn carry(
        &self,
        tcp: TcpStream,
        addr: &EndpointAddr,
        meter: Option<Arc<super::link::LinkMeter>>,
    ) -> Result<(), TcpStream> {
        let attempts = self.gave_up.attempts(&addr.id, std::time::Instant::now());
        let conn = match with_patience(attempts, DIRECT_PAUSE, || self.connection(addr)).await {
            Ok(c) => {
                self.gave_up.record(addr.id, true, std::time::Instant::now());
                c
            }
            Err(e) => {
                self.gave_up.record(addr.id, false, std::time::Instant::now());
                warn!(peer = %addr.id.fmt_short(), attempts, error = %e, "No direct path to this worker; its RPC stream goes through the hub for the life of the cluster");
                return Err(tcp);
            }
        };
        let (mut send, mut recv) = match conn.open_bi().await {
            Ok(s) => s,
            Err(e) => {
                debug!(error = %e, "Direct stream refused; using the hub link");
                self.conns.lock().unwrap().remove(&addr.id);
                return Err(tcp);
            }
        };
        let _ = tcp.set_nodelay(true);
        let (mut tcp_rd, mut tcp_wr) = tcp.into_split();
        if let Some(m) = &meter {
            let (path, rtt) = path_of(&conn);
            *m.path.lock().unwrap() = path;
            *m.net.lock().unwrap() = match network_of(&conn) {
                n @ ("lan" | "internet") => n,
                _ => "",
            };
            m.rtt_ms.store(rtt.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let (m_up, m_down) = (meter.clone(), meter);
        let up = async {
            let r = super::link::copy_noting(&mut tcp_rd, &mut send, || {
                if let Some(m) = &m_up {
                    m.sent();
                }
            })
            .await;
            let _ = send.finish();
            r
        };
        let down = async {
            let r = super::link::copy_noting(&mut recv, &mut tcp_wr, || {
                if let Some(m) = &m_down {
                    m.received();
                }
            })
            .await;
            let _ = tcp_wr.shutdown().await;
            r
        };
        let (u, d) = tokio::join!(up, down);
        debug!(up = ?u.ok(), down = ?d.ok(), "Direct RPC stream closed");
        Ok(())
    }
}

/// Label of the path a connection uses now: direct IP or iroh relay.
/// Whether the selected direct path runs inside the local network (a
/// private address) or across the internet (a public one, NAT hairpin
/// included): `lan`, `internet`, or `relay`.
pub fn network_of(conn: &Connection) -> &'static str {
    let paths = conn.paths();
    match paths.iter().find(|p| p.is_selected()).map(|p| p.remote_addr().clone()) {
        Some(iroh::TransportAddr::Ip(a)) if is_lan(a.ip()) => "lan",
        Some(iroh::TransportAddr::Ip(_)) => "internet",
        Some(_) => "relay",
        None => "unknown",
    }
}

fn is_lan(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => v.is_private() || v.is_link_local() || v.is_loopback(),
        std::net::IpAddr::V6(v) => (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80 || v.is_loopback(),
    }
}

pub fn path_of(conn: &Connection) -> (&'static str, Duration) {
    let paths = conn.paths();
    match paths.iter().find(|p| p.is_selected()) {
        Some(p) if p.is_ip() => ("direct", p.rtt()),
        Some(p) => ("relay", p.rtt()),
        None => ("unknown", Duration::ZERO),
    }
}

async fn accept_loop(p2p: Arc<P2p>) {
    while let Some(incoming) = p2p.endpoint.accept().await {
        let p2p = p2p.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => return debug!(error = %e, "Incoming direct link failed"),
            };
            let Some(gate) = p2p.gate.lock().unwrap().clone() else {
                return conn.close(0u32.into(), b"not a worker");
            };
            if conn.remote_id() != gate.head || conn.alpn() != ALPN {
                warn!(remote = %conn.remote_id().fmt_short(), "Direct link from a node that is not this worker's head");
                return conn.close(1u32.into(), b"not your worker");
            }
            let (path, rtt) = path_of(&conn);
            info!(generation = gate.generation, path, net = network_of(&conn), rtt_ms = rtt.as_millis() as u64, "Head connected directly");
            p2p.accepted.lock().unwrap().push((gate.generation, gate.head, conn.clone()));
            while let Ok((send, recv)) = conn.accept_bi().await {
                // Each stream checks the gate as it is now, not as it was
                // when the connection came in.
                if !gate_admits(p2p.current_gate(), gate.generation, gate.head) {
                    conn.close(2u32.into(), b"gate changed");
                    break;
                }
                let gate = gate.clone();
                tokio::spawn(async move {
                    let tcp = match TcpStream::connect(("127.0.0.1", gate.rpc_port)).await {
                        Ok(t) => t,
                        Err(e) => return warn!(error = %e, "Direct link: engine not reachable"),
                    };
                    serve_stream(tcp, send, recv, gate.seeder).await;
                });
            }
        });
    }
}

async fn serve_stream(tcp: TcpStream, mut send: iroh::endpoint::SendStream, recv: iroh::endpoint::RecvStream, seeder: Option<Arc<Seeder>>) {
    let _ = tcp.set_nodelay(true);
    let (mut tcp_rd, tcp_wr) = tcp.into_split();
    let inbound = async move {
        match seeder {
            Some(s) => forward_commands(recv, tcp_wr, s).await.map(|st| st.hits),
            None => {
                let (mut recv, mut tcp_wr) = (recv, tcp_wr);
                let r = tokio::io::copy(&mut recv, &mut tcp_wr).await.map(|_| 0);
                let _ = tcp_wr.shutdown().await;
                r
            }
        }
    };
    let outbound = async move {
        // 256 KiB at a time, like the head's side (audit PERF-3).
        let r = super::link::copy_noting(&mut tcp_rd, &mut send, || {}).await;
        let _ = send.finish();
        r
    };
    let (i, o) = tokio::join!(inbound, outbound);
    debug!(hits = ?i.ok(), down = ?o.ok(), "Direct RPC stream served");
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    /// SEC-4: a link accepted under one gate is admitted only while the
    /// gate is the same generation and head. Negative controls: another
    /// generation, another head, no gate.
    #[test]
    fn a_changed_gate_admits_no_old_link() {
        let (h1, h2) = (SecretKey::generate().public(), SecretKey::generate().public());
        assert!(gate_admits(Some((5, h1)), 5, h1));
        assert!(!gate_admits(Some((6, h1)), 5, h1));
        assert!(!gate_admits(Some((5, h2)), 5, h1));
        assert!(!gate_admits(None, 5, h1));
    }

    /// POOL27/75: the production hub's relay is ours on its own machine;
    /// another https hub's is its own host; number 0's never.
    #[test]
    fn the_relay_is_ours() {
        let urls = |hub: &str| {
            let iroh::RelayMode::Custom(map) = relay_mode(hub) else { panic!("expected our relay") };
            map.urls::<Vec<_>>().into_iter().map(|u| u.to_string()).collect::<Vec<String>>()
        };
        assert_eq!(urls("https://llm.meshkore.com"), vec!["https://relay.llm.meshkore.com/".to_string()]);
        assert_eq!(urls("https://llm.meshkore.com/"), vec!["https://relay.llm.meshkore.com/".to_string()]);
        assert_eq!(urls("https://staging.example.com"), vec!["https://staging.example.com/".to_string()]);
        // Negative controls: a plain-http test hub gets no relay at all, and
        // neither case falls back to the default (number 0) relays.
        assert!(matches!(relay_mode("http://127.0.0.1:8090"), iroh::RelayMode::Disabled));
        assert!(!matches!(relay_mode("https://llm.meshkore.com"), iroh::RelayMode::Default));
    }

    /// Audit PERF-1: a direct path that is not up at the first try is
    /// tried again before the stream settles for the hub. Negative control:
    /// with one try the same peer falls back.
    #[tokio::test]
    async fn a_direct_path_that_comes_up_late_is_still_used() {
        let late = |fails: usize| {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            move || {
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move { if n < fails { Err(format!("try {n} timed out")) } else { Ok(n) } }
            }
        };
        let pause = Duration::from_millis(5);
        assert_eq!(with_patience(DIRECT_ATTEMPTS, pause, late(2)).await, Ok(2));
        assert_eq!(with_patience(1, pause, late(2)).await, Err("try 0 timed out".into()));
        assert_eq!(with_patience(DIRECT_ATTEMPTS, pause, late(9)).await, Err("try 2 timed out".into()));
    }

    #[test]
    fn a_peer_that_could_not_be_reached_is_tried_once_for_a_while() {
        let (a, b) = (SecretKey::generate().public(), SecretKey::generate().public());
        let gave_up = GaveUp::default();
        let t0 = std::time::Instant::now();
        assert_eq!(gave_up.attempts(&a, t0), DIRECT_ATTEMPTS);
        gave_up.record(a, false, t0);
        assert_eq!(gave_up.attempts(&a, t0 + Duration::from_secs(10)), 1);
        assert_eq!(gave_up.attempts(&b, t0), DIRECT_ATTEMPTS, "other peers keep their patience");
        assert_eq!(gave_up.attempts(&a, t0 + GAVE_UP_FOR), DIRECT_ATTEMPTS);
        gave_up.record(a, false, t0);
        gave_up.record(a, true, t0);
        assert_eq!(gave_up.attempts(&a, t0), DIRECT_ATTEMPTS, "reaching it clears the memory");
    }

    #[test]
    fn private_addresses_are_the_lan() {
        for ip in ["192.168.1.37", "10.0.0.2", "172.20.1.1", "fd12::1", "fe80::1"] {
            assert!(is_lan(ip.parse().unwrap()), "{ip}");
        }
        // Negative controls: public addresses, a NAT hairpin's included.
        for ip in ["203.0.113.10", "198.51.100.8", "2001:db8::1"] {
            assert!(!is_lan(ip.parse().unwrap()), "{ip}");
        }
    }
}

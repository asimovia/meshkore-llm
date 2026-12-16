//! Messages between the hub and a node on `/pool/v1/ws`, plus the HTTP
//! bodies of the pool API.
//!
//! The control WebSocket carries a few messages per minute. Model traffic
//! (llama.cpp RPC between head and workers, chat requests from a node to the
//! head) runs over links: one WebSocket per TCP connection on
//! `/pool/v1/link`, spliced by the hub after it checked that both ends are
//! members allowed to talk. Engines listen on loopback only, so a link is
//! the only way in.
//!
//! Session:
//!
//! 1. Hub sends [`ToNode::Challenge`].
//! 2. Node answers [`ToCoordinator::Hello`] signed over the nonce.
//! 3. Hub answers [`ToNode::Welcome`] or [`ToNode::Reject`].
//! 4. From then on: [`ToNode::Assign`], [`ToNode::Release`] and
//!    [`ToNode::Link`] one way; [`ToCoordinator::Lending`],
//!    [`ToCoordinator::Engine`] and [`ToCoordinator::Stats`] the other.
//!
//! Link (opener A, target B):
//!
//! 1. A opens `GET /pool/v1/link?to=B&purpose=..&generation=..`, signed.
//! 2. The hub checks membership and limits, then sends B
//!    [`ToNode::Link`] with a fresh stream id.
//! 3. B opens `GET /pool/v1/link?accept=<stream>`, signed.
//! 4. The hub forwards binary frames both ways until either side closes.

use serde::{Deserialize, Serialize};

use crate::budget::HostMemory;
use crate::catalog::ModelSpec;

pub const PROTOCOL_VERSION: u16 = 2;

pub const WS_PATH: &str = "/pool/v1/ws";
pub const LINK_PATH: &str = "/pool/v1/link";
/// The `privacy` value of a request that may only run on a copy made
/// entirely of machines the hub trusts (pool-trust-and-balance B2). Sent
/// in the route lookup's body; the front door is trusted-only already.
pub const PRIVACY_TRUSTED: &str = "trusted";
/// The most models the hub has a node keep on disk (POOL89): the one it
/// serves and one ready for the next switch.
pub const KEEP_MODELS: usize = 2;
pub const ROUTE_PATH: &str = "/pool/v1/route";
/// A connected node lets another iroh endpoint use the hub's relay for a
/// while (bake-offs of other engines on our machines). Signed like a route.
pub const RELAY_GUEST_PATH: &str = "/pool/v1/relay-guest";

/// `POST /pool/v1/relay-guest` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayGuest {
    /// iroh endpoint id, 64 hex characters.
    pub endpoint_id: String,
    pub ttl_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToNode {
    Challenge { protocol: u16, nonce: String },
    Welcome { node_id: String },
    Reject { reason: String },
    Assign(Assignment),
    /// Stop the engine for this generation and free its memory.
    Release { generation: u64 },
    /// Another member opened a link to this node; accept it with `stream`.
    Link(LinkOffer),
    /// Answer to [`ToCoordinator::UpdateLease`]: restart now, or ask again
    /// after `retry_secs`. Older nodes ignore it.
    UpdateLease { granted: bool, retry_secs: u64 },
    /// The head of a copy that is forming: fetch the model now, alongside
    /// the workers, instead of after them (POOL41). The head's role follows
    /// once the workers are ready. Older nodes ignore it.
    Prefetch {
        generation: u64,
        model: ModelSpec,
        /// The head's place in its copy's split (device 0), so a head that
        /// holds only its share fetches its layers now (POOL71 phase 2).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layers: Option<WorkerLayers>,
    },
    /// The models this node keeps on disk, in the hub's order of need
    /// (POOL89): the ones it serves or is forming first, then the ones the
    /// hub keeps ready for a switch. At most [`KEEP_MODELS`]. The node
    /// removes every other model folder, except one it is using right now.
    /// Older nodes ignore it and keep their own reserve (POOL69).
    Keep { models: Vec<String> },
    /// Any of the orders above, signed by the hub (POOL73): `body` is a
    /// [`crate::order::SignedOrder`] as JSON, `sig` its Ed25519 signature
    /// with the hub's key, hex. A node with the hub key built in acts on
    /// orders only in this form. Older nodes ignore it.
    Signed { body: String, sig: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToCoordinator {
    Hello(Hello),
    /// The owner switched lending on or off, or moved the resource slider,
    /// or the power source paused or resumed lending.
    Lending {
        lending: bool,
        budget_bytes: u64,
        /// Why lending is off although the owner switched it on:
        /// [`PAUSE_ON_BATTERY`] or [`PAUSE_LOW_POWER`]. Older hubs ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paused: Option<String>,
        /// As in [`Hello::ram_budget_bytes`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ram_budget_bytes: Option<u64>,
    },
    Engine { generation: u64, state: EngineState },
    /// Sent by a serving head every few seconds.
    Stats(HeadStats),
    /// The node has a verified update staged and asks to restart into it.
    /// The hub lets one machine of a cluster go at a time, so a cluster's
    /// members never restart together. Older hubs ignore it.
    UpdateLease { version: String },
    /// The node's last update check, for the monitor (POOL43). Sent after
    /// every check and when a session starts. Older hubs ignore it.
    UpdateCheck(UpdateCheck),
    /// The node has no room on its disk for the model the hub assigned it:
    /// its owner has to free space (the machines are
    /// theirs). `None` once it fits again. Older hubs ignore it.
    ///
    /// A struct variant: an internally tagged enum cannot serialize a
    /// newtype variant holding an `Option` (0.1.29 dropped every session
    /// on its first such message, 2026-11-26).
    /// Every minute (POOL73). Older hubs ignore it.
    Telemetry(Telemetry),
    DiskShort {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        short: Option<DiskShort>,
        /// What the models take on this node's disk and what is free
        /// (POOL69), shown on its public page. Older nodes leave it out;
        /// older hubs ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk: Option<DiskUse>,
    },
}

/// What a node reports every minute for remote diagnosis (POOL73): no
/// prompt, no answer, no personal data (home paths are written `~`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    /// System memory free now.
    pub free_ram_bytes: u64,
    /// Every model folder on disk.
    pub models: Vec<ModelOnDisk>,
    /// What the node says it is doing, in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The engine log's last lines (llama.cpp writes no request content at
    /// the level the node runs it, POOL68), at most 20 of 200 characters.
    #[serde(default)]
    pub engine_log: Vec<String>,
    /// Seconds since the node started.
    pub uptime_secs: u64,
}

impl Telemetry {
    /// Bounded as the hub keeps it: 20 log lines of 200 characters, 32
    /// models, short ids and state.
    pub fn sanitized(mut self) -> Self {
        let clip = |s: &str, n: usize| s.chars().filter(|c| !c.is_control()).take(n).collect::<String>();
        let skip = self.engine_log.len().saturating_sub(20);
        self.engine_log = self.engine_log.iter().skip(skip).map(|l| clip(l, 200)).collect();
        self.models.truncate(32);
        for m in &mut self.models {
            m.id = clip(&m.id, 64);
        }
        self.state = self.state.map(|s| clip(&s, 120));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelOnDisk {
    pub id: String,
    pub bytes: u64,
    /// Every file of it is on disk and was checked against the catalog's
    /// sha256.
    pub complete: bool,
    /// Tensors this machine keeps for its share only (POOL71), each checked
    /// against the signed index when fetched.
    pub shard_tensors: u64,
}

/// The disk that holds a node's models, in bytes (POOL69).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUse {
    /// Bytes under the models folder, partial downloads included.
    pub models_bytes: u64,
    /// Free space on that disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// The owner's cap on the models, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskShort {
    /// Free space the model needs on that disk, margin included.
    pub needs_free_bytes: u64,
    /// Free space now, when the node can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// The disk: a drive (`C:`) or a mount point (`/`), never a full path.
    pub volume: String,
    /// The node serves anyway, its share coming over the link (a worker):
    /// information for the owner, not a fault. Older nodes leave it out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub over_link: bool,
}

/// What a node reports in [`ToCoordinator::UpdateCheck`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheck {
    /// `app` (desktop, Tauri updater), `headless` (signed manifest) or
    /// `source` (a build that does not update itself).
    pub mode: String,
    /// The newest version the check found, when it got that far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// Unix seconds of the check.
    pub checked_at: u64,
    /// `up_to_date`, `downloading`, `waiting_for_turn`, `restarting`, `error: ...`.
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub node_id: String,
    /// Signature over the challenge nonce, see [`crate::identity`].
    pub sig: String,
    /// Shown on the public dashboard.
    pub name: String,
    pub version: String,
    pub os: String,
    pub host: HostMemory,
    pub budget_bytes: u64,
    pub lending: bool,
    /// Set only when the owner opted into plain RPC on a trusted LAN.
    #[serde(default)]
    pub direct: Option<DirectRpc>,
    /// Model ids already complete on disk; placement prefers these as heads.
    #[serde(default)]
    pub cached_models: Vec<String>,
    /// Address for direct links between nodes (iroh `EndpointAddr` as JSON).
    /// Opaque to the hub, which only passes it to the node's cluster mates.
    #[serde(default)]
    pub peer: Option<String>,
    /// As in [`ToCoordinator::Lending`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    /// System RAM lent next to the GPU, on top of `budget_bytes` (POOL28).
    /// Present, even as 0, from nodes that can serve a worker share on two
    /// devices and drive such workers as head. Older nodes leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_budget_bytes: Option<u64>,
    /// The assignment this node's engine is still running from an earlier
    /// session (INT-2 phase 3): after a hub restart the hub adopts a live
    /// cluster whose members all report the same generation and a
    /// consistent plan, instead of reloading 29 GiB on every machine.
    /// Present only while the engine is loaded or ready (a head: ready).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Running>,
    /// The wallet this node earns into (POOL47): `mkw_` and the wallet's
    /// public key in hex. Left out, the node earns into its own key. Only
    /// ever a public key: a node needs no wallet secret to earn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallet: Option<String>,
    /// What the machine is, for the public monitor (POOL42): chip or GPU
    /// model, CPU, cores, operating system version, free disk. Never a
    /// host name, a user name or a path. Older nodes leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<HostCaps>,
    /// An update turn this node holds (POOL75): the version it was granted
    /// and how many seconds ago. A hub that restarted learns it back and
    /// grants no second turn while this one runs. Older nodes leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<HeldLease>,
    /// It speaks end-to-end encrypted links (POOL65). Older nodes leave it
    /// out; links to or from them stay plain.
    #[serde(default, skip_serializing_if = "is_false")]
    pub e2e: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldLease {
    pub version: String,
    pub age_secs: u64,
}

/// See [`Hello::caps`]. Every field is optional: a node sends what it
/// could read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCaps {
    /// The accelerator's model: `Apple M5 Pro`, `NVIDIA GeForce RTX 4060`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    /// The CPU's brand string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u32>,
    /// `macOS 26.1`, `Windows 11 (26100)`, `Linux (Ubuntu 24.04)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// It runs our patched engine and can head a copy holding only its
    /// share (POOL71 phase 2). Older nodes leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_only_head: Option<bool>,
    /// Free space on the disk that holds the models, when the node joined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
    /// System memory free when the node started, before any engine: what
    /// the owner's own work leaves. Placement puts the head where most is
    /// free (2026-11-26). Older nodes leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_ram_bytes: Option<u64>,
    /// The llama.cpp build number of its engines (`12977` for `b12977`,
    /// POOL15). llama.cpp RPC changes its wire format between builds, so a
    /// copy is only formed from nodes on one build. Nodes before 0.1.40 leave
    /// it out; every packaged one of them runs [`LEGACY_ENGINE_BUILD`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_build: Option<u32>,
}

/// The engine build every node before 0.1.40 shipped (POOL15): a node that
/// does not report one is taken to run it.
pub const LEGACY_ENGINE_BUILD: u32 = 12606;

impl HostCaps {
    /// The engine build this node runs, [`LEGACY_ENGINE_BUILD`] when it
    /// does not say.
    pub fn engine_build_or_legacy(caps: Option<&HostCaps>) -> u32 {
        caps.and_then(|c| c.engine_build).unwrap_or(LEGACY_ENGINE_BUILD)
    }

    /// Bound what a stranger's node may put on the public monitor: short,
    /// printable text only.
    pub fn sanitized(mut self) -> Self {
        let clean = |v: Option<String>| {
            v.map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(64).collect::<String>())
                .filter(|s| !s.is_empty())
        };
        self.gpu = clean(self.gpu);
        self.cpu = clean(self.cpu);
        self.os_version = clean(self.os_version);
        self.cpu_cores = self.cpu_cores.filter(|c| (1..=4096).contains(c));
        self
    }
}

/// What a node reports in [`Hello::running`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub assignment: Assignment,
    /// The engine answers (head) or its RPC server is up (worker).
    pub ready: bool,
}

/// Pause reasons a node may report (POOL25).
pub const PAUSE_ON_BATTERY: &str = "on_battery";
pub const PAUSE_LOW_POWER: &str = "low_power";
/// The host stayed under memory pressure (POOL31).
pub const PAUSE_MEMORY: &str = "memory_pressure";

/// Whether `ip` belongs to a private network: the only kind direct RPC may
/// use, since llama.cpp RPC has no authentication (audit SEC-4). RFC 1918,
/// loopback and link-local for IPv4; loopback, unique local (fc00::/7) and
/// link-local (fe80::/10) for IPv6.
pub fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_ip(std::net::IpAddr::V4(v4));
            }
            let s = v6.segments()[0];
            v6.is_loopback() || (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfe80
        }
    }
}

/// `host` or `host:port` (IPv6 in brackets) names a private IP literal.
pub fn is_private_host(host: &str) -> bool {
    let h = host.trim();
    if let Ok(sa) = h.parse::<std::net::SocketAddr>() {
        return is_private_ip(sa.ip());
    }
    h.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(is_private_ip)
}

/// Address where this node's RPC server listens without a link, for a head
/// on the same trusted network. llama.cpp RPC has no authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectRpc {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub generation: u64,
    pub model: ModelSpec,
    pub role: Role,
}

/// A worker's place in its head's split (POOL71).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLayers {
    /// The head's `split_bytes`: one entry per device, the head's first.
    pub split_bytes: Vec<u64>,
    /// Index of this worker's first device in it.
    pub first_device: u32,
    /// Devices this worker exposes (2 with a RAM share).
    pub devices: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Role {
    /// Expose this node's accelerator to the head over llama.cpp RPC.
    Worker {
        /// Whole share, GPU and system RAM together.
        mem_limit_bytes: u64,
        /// Part of `mem_limit_bytes` placed in system RAM (POOL28). Above 0
        /// the RPC server exposes the GPU and then the CPU device.
        #[serde(default, skip_serializing_if = "is_zero")]
        ram_bytes: u64,
        /// The head's direct-link address; the worker accepts direct links
        /// from that node only.
        #[serde(default)]
        head_peer: Option<String>,
        /// The head's split and where this worker sits in it (POOL71), so
        /// it fetches the layers it will get before the head asks. Older
        /// hubs leave it out; older nodes ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layers: Option<WorkerLayers>,
    },
    /// Load the model, spread it across the local device and `peers`, and
    /// answer requests. The head picks its own engine key and never shares it.
    Head {
        peers: Vec<RpcPeer>,
        /// Share of the model per device: this node first, then each of
        /// `peers` in order, one entry per device it exposes (see
        /// [`RpcPeer::devices`]). Bytes, not fractions, so rounding stays on
        /// the node.
        split_bytes: Vec<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcPeer {
    pub node_id: String,
    /// Present when both ends opted into direct RPC; otherwise use a link.
    #[serde(default)]
    pub direct: Option<String>,
    /// The worker's direct-link address. Tried first; the hub link is the
    /// fallback.
    #[serde(default)]
    pub peer: Option<String>,
    /// Devices the worker's RPC server exposes: 1 (its GPU), or 2 (GPU,
    /// then system RAM) when it lends RAM (POOL28). llama.cpp numbers the
    /// RPC devices of all peers in a row, so the head needs the count.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub devices: u8,
    /// Both ends speak end-to-end links (POOL65): the head encrypts a link
    /// to this worker that goes through the hub.
    #[serde(default, skip_serializing_if = "is_false")]
    pub e2e: bool,
}

fn one() -> u8 {
    1
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_one(n: &u8) -> bool {
    *n == 1
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EngineState {
    Downloading { done_bytes: u64, total_bytes: u64 },
    Starting,
    Ready,
    Failed { detail: String },
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPurpose {
    /// Head to worker: llama.cpp RPC.
    Rpc,
    /// Any node to the head: OpenAI-compatible HTTP.
    Api,
}

impl LinkPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rpc => "rpc",
            Self::Api => "api",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rpc" => Some(Self::Rpc),
            "api" => Some(Self::Api),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkOffer {
    pub stream: String,
    pub from: String,
    pub purpose: LinkPurpose,
    pub generation: u64,
    /// The dialer opens with a Noise handshake (POOL65); the accepting side
    /// answers it before any engine bytes flow.
    #[serde(default, skip_serializing_if = "is_false")]
    pub e2e: bool,
}

/// Counters from the head's engine, cumulative for the generation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HeadStats {
    pub generation: u64,
    pub requests_total: u64,
    pub requests_active: u32,
    pub prompt_tokens_total: u64,
    pub predicted_tokens_total: u64,
    /// Average single-stream generation speed reported by the engine.
    pub predicted_tps: f64,
    /// The head's RPC links to its workers, measured on the real stream
    /// (POOL21). Older heads send none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkStats>,
}

/// One head-to-worker RPC link, cumulative for the generation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkStats {
    pub node_id: String,
    /// `direct` (iroh, IP path), `relay` (iroh through our relay) or `hub`
    /// (WebSocket link through the hub).
    pub path: String,
    /// Where a direct path runs: `lan` (private addresses) or `internet`.
    /// Empty from older heads and for relay or hub links.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub net: String,
    /// Round trip the transport reports; 0 when unknown (hub links).
    pub rtt_ms: u64,
    /// Times the head sent commands and then waited for an answer.
    pub waits: u64,
    /// Total time the head spent waiting on this worker, in milliseconds:
    /// network both ways plus the worker's compute.
    pub wait_ms: u64,
}

/// `POST /pool/v1/route` response: where the owner's request goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub generation: u64,
    pub model_id: String,
    pub model_name: String,
    /// Node id of the head. Equal to the caller's id when it is the head.
    pub head: String,
    pub context: u32,
    /// The caller and the head both speak end-to-end links (POOL65).
    #[serde(default, skip_serializing_if = "is_false")]
    pub e2e: bool,
}

/// `GET /pool/v1/status`: aggregate view, no addresses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolStatus {
    pub state: PoolState,
    pub generation: Option<u64>,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub members: usize,
    pub nodes_online: usize,
    pub nodes_lending: usize,
    pub lent_bytes: u64,
    /// Clusters serving or forming. `generation` and `model_*` describe the
    /// first of them (the strongest serving one).
    #[serde(default)]
    pub clusters: usize,
    /// Set while no copy runs: which model the pool waits to form and what
    /// it is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
}

/// What the pool needs before it can serve its model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub model_id: String,
    pub model_name: String,
    pub footprint_bytes: u64,
    /// Fewest machines in one copy.
    pub min_members: usize,
    pub lent_bytes: u64,
    pub nodes_lending: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolState {
    /// Nothing fits the lending nodes.
    Idle,
    /// A generation is loading.
    Forming,
    /// A generation is answering requests.
    Serving,
}

/// Chat request fields a head is sent from outside its own machine
/// (audit SEC-2): the OpenAI ones plus the common sampling knobs. Anything
/// else is llama-server's own (`id_slot` pins a slot, `n_probs` and
/// `cache_prompt` cost the pool, `grammar` can be made arbitrarily slow)
/// and is dropped.
pub const CHAT_FIELDS: &[&str] = &[
    "model",
    "messages",
    "stream",
    "stream_options",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "top_k",
    "min_p",
    "stop",
    "presence_penalty",
    "frequency_penalty",
    "repeat_penalty",
    "seed",
    "response_format",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "logprobs",
    "top_logprobs",
    "user",
    // Only `enable_thinking` survives inside it (see `allow_chat_fields`):
    // our agents turn Qwen's thinking off with it, and without it every
    // answer starts with minutes of reasoning.
    "chat_template_kwargs",
];

/// Keep only [`CHAT_FIELDS`] of a chat request. Returns the names dropped.
pub fn allow_chat_fields(obj: &mut serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    let dropped: Vec<String> = obj.keys().filter(|k| !CHAT_FIELDS.contains(&k.as_str())).cloned().collect();
    for k in &dropped {
        obj.remove(k);
    }
    if let Some(kw) = obj.get_mut("chat_template_kwargs") {
        let thinking = kw.get("enable_thinking").and_then(|v| v.as_bool());
        match thinking {
            Some(t) => *kw = serde_json::json!({ "enable_thinking": t }),
            None => {
                obj.remove("chat_template_kwargs");
            }
        }
    }
    if let Some(n) = obj.get("top_logprobs").and_then(|v| v.as_u64()) {
        obj.insert("top_logprobs".into(), n.min(20).into());
    }
    dropped
}

#[cfg(test)]
mod tests {

    /// POOL42: a hello from a node before `caps` still parses, and caps
    /// are bounded before anyone shows them. Negative control: an empty
    /// or control-only string becomes nothing; a zero core count too.
    #[test]
    fn host_caps_are_optional_and_bounded() {
        // A hello as an older node writes it: every field it had, no `caps`.
        let mut old: serde_json::Value = serde_json::from_str(
            r#"{"protocol":2,"node_id":"ab","sig":"x","name":"n","version":"0.1.20","os":"macos","budget_bytes":1,"lending":true}"#,
        )
        .unwrap();
        old["host"] = serde_json::to_value(crate::budget::HostMemory { total_ram_bytes: 1, accelerator: crate::budget::Accelerator::AppleUnified }).unwrap();
        let h: Hello = serde_json::from_value(old).unwrap();
        assert!(h.caps.is_none());
        let c = HostCaps { gpu: Some("\u{1b}[31m".into()), cpu: Some("  Apple M5 Pro  ".into()), cpu_cores: Some(0), os_version: None, disk_free_bytes: Some(5), free_ram_bytes: None, share_only_head: None, engine_build: None }.sanitized();
        assert_eq!(c.gpu, Some("[31m".into()), "control characters dropped");
        assert_eq!(c.cpu.as_deref(), Some("Apple M5 Pro"));
        assert_eq!(c.cpu_cores, None);
        assert_eq!(HostCaps { gpu: Some("\u{7}".into()), ..Default::default() }.sanitized().gpu, None);
    }

    use super::*;
    use crate::budget::Accelerator;

    /// Our agents send `chat_template_kwargs.enable_thinking=false`; it must
    /// reach the head. Negative control: any other template key is dropped.
    #[test]
    fn enable_thinking_passes_and_nothing_else_in_template_kwargs() {
        let mut o = serde_json::json!({"messages": [], "chat_template_kwargs": {"enable_thinking": false, "x": 1}, "id_slot": 3});
        let dropped = allow_chat_fields(o.as_object_mut().unwrap());
        assert_eq!(dropped, vec!["id_slot".to_string()]);
        assert_eq!(o["chat_template_kwargs"], serde_json::json!({"enable_thinking": false}));
        let mut o = serde_json::json!({"chat_template_kwargs": {"x": 1}});
        allow_chat_fields(o.as_object_mut().unwrap());
        assert!(o.get("chat_template_kwargs").is_none());
    }

    /// SEC-4: direct RPC only on private networks. Negative controls: a
    /// public address and a host name are not private.
    #[test]
    fn only_private_addresses_count_for_direct_rpc() {
        for h in ["192.168.1.5", "10.0.0.2:50052", "172.16.3.4", "127.0.0.1", "169.254.1.1", "[fd00::1]:5", "fe80::1", "::1", "::ffff:10.1.2.3"] {
            assert!(is_private_host(h), "{h}");
        }
        for h in ["8.8.8.8", "203.0.113.9:50052", "[2001:db8::1]:5", "2606:4700::1", "mac.local", "example.com:1", "172.32.0.1"] {
            assert!(!is_private_host(h), "{h}");
        }
    }

    /// SEC-2: known fields pass, llama-server's own are dropped. Negative
    /// control: a plain OpenAI request comes through unchanged.
    #[test]
    fn only_allowed_chat_fields_pass() {
        let plain = serde_json::json!({"model": "m", "messages": [], "stream": true, "temperature": 0.2});
        let mut obj = plain.as_object().unwrap().clone();
        assert!(allow_chat_fields(&mut obj).is_empty());
        assert_eq!(serde_json::Value::Object(obj), plain);
        let mut obj = serde_json::json!({"messages": [], "id_slot": 0, "n_probs": 99, "cache_prompt": false, "grammar": "x", "top_logprobs": 500})
            .as_object()
            .unwrap()
            .clone();
        let mut dropped = allow_chat_fields(&mut obj);
        dropped.sort();
        assert_eq!(dropped, ["cache_prompt", "grammar", "id_slot", "n_probs"]);
        assert_eq!(obj["top_logprobs"], 20);
    }

    #[test]
    fn messages_round_trip_with_stable_tags() {
        let hello = ToCoordinator::Hello(Hello {
            caps: None,
            wallet: None,
            lease: None,
            protocol: PROTOCOL_VERSION,
            node_id: "ab".into(),
            sig: "cd".into(),
            name: "m5".into(),
            version: "0.1.0".into(),
            os: "macos".into(),
            host: HostMemory { total_ram_bytes: 1, accelerator: Accelerator::AppleUnified },
            budget_bytes: 1,
            lending: true,
            direct: None,
            cached_models: vec![],
            peer: None,
            paused: None,
            ram_budget_bytes: None,
            running: None,
            e2e: false,
        });
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains("\"type\":\"hello\""));
        assert!(!json.contains("paused"), "no pause, no field: older hubs see the same message");
        assert_eq!(serde_json::from_str::<ToCoordinator>(&json).unwrap(), hello);

        // An older node sends no `paused`; a newer one sends the reason.
        let old = r#"{"type":"lending","lending":false,"budget_bytes":0}"#;
        assert_eq!(
            serde_json::from_str::<ToCoordinator>(old).unwrap(),
            ToCoordinator::Lending { lending: false, budget_bytes: 0, paused: None, ram_budget_bytes: None }
        );
        let new = ToCoordinator::Lending {
            lending: false,
            budget_bytes: 0,
            paused: Some(PAUSE_ON_BATTERY.into()),
            ram_budget_bytes: None,
        };
        let json = serde_json::to_string(&new).unwrap();
        assert!(json.contains("\"paused\":\"on_battery\""));
        assert_eq!(serde_json::from_str::<ToCoordinator>(&json).unwrap(), new);

        let engine = ToCoordinator::Engine { generation: 3, state: EngineState::Ready };
        let json = serde_json::to_string(&engine).unwrap();
        assert_eq!(json, r#"{"type":"engine","generation":3,"state":{"state":"ready"}}"#);

        let link = ToNode::Link(LinkOffer {
            stream: "s".into(),
            from: "a".into(),
            purpose: LinkPurpose::Rpc,
            generation: 1,
            e2e: false,
        });
        let json = serde_json::to_string(&link).unwrap();
        assert_eq!(json, r#"{"type":"link","stream":"s","from":"a","purpose":"rpc","generation":1}"#);
    }

    #[test]
    fn e2e_flags_are_absent_unless_set() {
        // Older nodes and hubs see the same messages; a plain link stays plain.
        let offer = LinkOffer { stream: "s".into(), from: "a".into(), purpose: LinkPurpose::Api, generation: 2, e2e: false };
        assert!(!serde_json::to_string(&offer).unwrap().contains("e2e"));
        let old = r#"{"stream":"s","from":"a","purpose":"api","generation":2}"#;
        assert_eq!(serde_json::from_str::<LinkOffer>(old).unwrap(), offer);
        let on = LinkOffer { e2e: true, ..offer };
        let json = serde_json::to_string(&on).unwrap();
        assert!(json.contains("\"e2e\":true"));
        assert_eq!(serde_json::from_str::<LinkOffer>(&json).unwrap(), on);

        let route = r#"{"generation":1,"model_id":"m","model_name":"M","head":"h","context":8}"#;
        assert!(!serde_json::from_str::<Route>(route).unwrap().e2e);
        assert!(!serde_json::from_str::<RpcPeer>(r#"{"node_id":"w"}"#).unwrap().e2e);
    }

    #[test]
    fn two_device_fields_are_absent_unless_used() {
        // An older head reads a one-device worker exactly as before.
        let peer = RpcPeer { node_id: "w".into(), direct: None, peer: None, devices: 1, e2e: false };
        let json = serde_json::to_string(&peer).unwrap();
        assert!(!json.contains("devices"));
        assert_eq!(serde_json::from_str::<RpcPeer>(r#"{"node_id":"w"}"#).unwrap(), peer);
        let two = RpcPeer { devices: 2, ..peer };
        assert!(serde_json::to_string(&two).unwrap().contains("\"devices\":2"));

        let worker = Role::Worker { mem_limit_bytes: 5, ram_bytes: 0, head_peer: None, layers: None };
        assert!(!serde_json::to_string(&worker).unwrap().contains("ram_bytes"));
        let old = r#"{"role":"worker","mem_limit_bytes":5}"#;
        assert_eq!(serde_json::from_str::<Role>(old).unwrap(), worker);
        let ram = Role::Worker { mem_limit_bytes: 5, ram_bytes: 3, head_peer: None, layers: None };
        assert_eq!(serde_json::from_str::<Role>(&serde_json::to_string(&ram).unwrap()).unwrap(), ram);

        let lending = ToCoordinator::Lending { lending: true, budget_bytes: 1, paused: None, ram_budget_bytes: Some(0) };
        assert!(serde_json::to_string(&lending).unwrap().contains("\"ram_budget_bytes\":0"));
    }

    #[test]
    fn purpose_parses_only_known_values() {
        assert_eq!(LinkPurpose::parse("rpc"), Some(LinkPurpose::Rpc));
        assert_eq!(LinkPurpose::parse("api"), Some(LinkPurpose::Api));
        assert_eq!(LinkPurpose::parse("RPC"), None);
    }

    /// Every message a node sends serializes and parses back. 0.1.29 sent a
    /// variant serde could not serialize, and the session ended on it.
    /// Negative control: the shape that broke it fails to serialize.
    #[test]
    fn every_node_message_round_trips() {
        let short = DiskShort { needs_free_bytes: 1, free_bytes: None, volume: "C:".into(), over_link: true };
        let msgs = vec![
            ToCoordinator::DiskShort { short: Some(short), disk: None },
            ToCoordinator::DiskShort { short: None, disk: Some(DiskUse { models_bytes: 2, free_bytes: Some(3), limit_bytes: None }) },
            ToCoordinator::UpdateCheck(UpdateCheck { mode: "app".into(), latest: None, checked_at: 1, state: "x".into() }),
            ToCoordinator::UpdateLease { version: "0.1.30".into() },
            ToCoordinator::Lending { lending: true, budget_bytes: 1, paused: None, ram_budget_bytes: Some(0) },
        ];
        for m in msgs {
            let text = serde_json::to_string(&m).expect("serializes");
            assert_eq!(serde_json::from_str::<ToCoordinator>(&text).unwrap(), m);
        }
        #[derive(serde::Serialize)]
        #[serde(tag = "type")]
        enum Broken {
            DiskShort(Option<u8>),
        }
        assert!(serde_json::to_string(&Broken::DiskShort(None)).is_err());
    }
}

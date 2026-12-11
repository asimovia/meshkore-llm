//! Pool scheduler: which nodes serve which model, generation by generation,
//! and who may open a link to whom.
//!
//! A generation is one cluster: one plan (model + members). The pool runs
//! several clusters of the same model at once (POOL16); each has its own
//! generation id. Lifecycle of each:
//!
//! 1. Forming: workers get `Assign(Worker)` and start their RPC servers.
//! 2. Once every worker reports `Ready`, the head gets `Assign(Head)`, loads
//!    the model across itself and the workers, and starts its engine.
//! 3. Serving: the head reported `Ready`; `/pool/v1/route` names it and
//!    API links to it are allowed.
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
use hyverk_pool::placement::{self, Candidate, Plan, Policy, DEFAULT_MAX_MEMBERS};
use hyverk_pool::protocol::{
    Assignment, EngineState, HeadStats, Hello, LinkOffer, LinkPurpose, PoolState, PoolStatus, Role, Route,
    RpcPeer, ToCoordinator, ToNode, Waiting, PAUSE_LOW_POWER, PAUSE_ON_BATTERY, PROTOCOL_VERSION,
};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

/// Signed-request nonces remembered at once (ESC-7). At the per-node link
/// rate (2/s, burst 40) over the 240 s window this is hundreds of nodes
/// opening links flat out.
pub const MAX_REPLAY: usize = 200_000;
/// Messages the hub may have queued for one node's control session; a
/// node that reads slower than that is dropped instead of growing the
/// hub's memory without bound (ESC-7).
pub const MAX_PENDING_TO_NODE: usize = 4096;

/// Nodes listed one by one in the public feed; the rest only count.
pub const PUBLIC_NODES: usize = 50;

/// Samples kept for the dashboard chart; one per head report.
const HISTORY_LEN: usize = 120;
const RATE_WINDOW: Duration = Duration::from_secs(60);

/// What a node's engine failure says when its network refused the model
/// source (the node's `ModelError::Blocked`).
pub const BLOCKED_MARK: &str = "blocked by this network";

#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// How long the lending set must stay unchanged before moving to a
    /// bigger model.
    pub upgrade_after: Duration,
    /// How long the fixed model may not fit before the pool steps down to
    /// the strongest model the lending machines hold (two
    /// machines always serve). `None` never steps down.
    pub fallback_after: Option<Duration>,
    /// How long a node that failed is left out of placement.
    pub failure_cooldown: Duration,
    /// How long a node whose network blocked the model source is left out.
    pub blocked_cooldown: Duration,
    /// A forming generation with no engine progress for this long is
    /// abandoned and its silent members benched.
    pub stall_timeout: Duration,
    pub policy: Policy,
    pub max_nodes: usize,
    /// Sessions from one client address. Stops one machine from filling the
    /// registry with throwaway keys.
    pub max_nodes_per_ip: usize,
    /// Concurrent API links per consuming node, so one node cannot take
    /// every engine slot.
    pub max_api_links_per_node: u32,
    /// Link opens per node: sustained rate and burst.
    pub link_rate_per_sec: f64,
    pub link_burst: f64,
    /// Pass node p2p addresses on so heads dial workers over iroh. Off, every
    /// RPC byte goes through this hub's own link relay and the pool depends
    /// on no third-party relay or address lookup (POOL27).
    pub p2p_links: bool,
    /// How long a cluster keeps a member whose session dropped, waiting for
    /// it to reconnect. Company proxies reset long sockets every few
    /// minutes; the member's engine keeps running meanwhile.
    pub reconnect_grace: Duration,
    /// The same for a session that went silent (no frame for the idle
    /// timeout) instead of closing. A node from INT-6 on drops a silent
    /// session itself after 25 s and dials again at once, so by the time
    /// the hub notices, a live node is already back: one that is still
    /// missing is gone for good (powered off, cut off) and its cluster
    /// should reform on the reserve without waiting out the full grace
    /// (POOL30).
    pub silent_grace: Duration,
    /// A serving cluster whose head reports requests in flight and no work
    /// on its RPC links for this long is hung and gets reformed (audit
    /// INT-3). Zero turns the check off.
    pub hung_after: Duration,
    /// A serving copy whose head fails this many answers in a row (engine
    /// error, nothing generated) with none answered in between is broken
    /// while its node keeps pinging: it gets reformed. Zero turns the
    /// check off.
    pub failing_after: u32,
    /// Node ids the operator trusts (SEC-1, audit 2026-11-25). Only copies
    /// made entirely of them take front-door traffic, and placement never
    /// mixes them with other nodes. `None` trusts every node (tests, a
    /// fully open pool).
    pub trusted: Option<std::collections::HashSet<String>>,
    /// After a restart, how long the hub waits for every member of a live
    /// cluster to report it before giving up on adopting it (INT-2 phase 3).
    /// Its members stay out of placement meanwhile.
    pub adopt_window: Duration,
    /// After the hub starts, how long it starts no new copy (POOL72): the
    /// nodes reconnect with up to 30 s of backoff, and a member of a
    /// serving copy that comes back late must find its copy waiting, not
    /// replaced by a plan made without it. Zero in tests.
    pub boot_grace: Duration,
    /// The hub's order key (POOL73), from `HYVERK_HUB_ORDER_KEY` (hex
    /// secret): orders to nodes that check them (0.1.37 and later) go
    /// signed. `None`: unsigned, for tests and private pools.
    pub order_key: Option<[u8; 32]>,
    /// While set, only nodes whose id starts with one of these may restart
    /// into an update (`HYVERK_UPDATE_ONLY`, comma separated): the canary.
    pub update_only: Option<Vec<String>>,
    /// Machines updated last and never as canary (POOL75, e.g. a
    /// machine its owner works on): id prefixes, `HYVERK_POOL_PROTECTED`.
    pub protected: Vec<String>,
    /// The operator accepts one reload of the only serving copy for this
    /// release (`HYVERK_UPDATE_GAP_OK=1`): its members switch together.
    pub update_gap_ok: bool,
    /// Where the credits ledger is kept (POOL37); `None`: memory only.
    pub credits_file: Option<std::path::PathBuf>,
    /// Where the link history is kept across restarts (ESC-2); `None`:
    /// memory only. See [`crate::linkbook`].
    pub links_file: Option<std::path::PathBuf>,
    /// Where the dashboard history is kept (see [`crate::history`]).
    pub history_file: Option<std::path::PathBuf>,
    /// Share of what each machine lends that placement fills, in percent
    /// (`HYVERK_POOL_FILL_PCT`, default 100): below 100 every machine keeps
    /// that much of its lent memory free (slack).
    pub fill_pct: u8,
    /// Whether layers may go to system RAM next to a GPU (POOL28;
    /// `HYVERK_POOL_RAM=off` keeps every share on accelerators).
    pub use_ram: bool,
}

/// `trusted-nodes.txt`: `<label> <node id hex>` per line.
static PREFERRED_HEADS: std::sync::LazyLock<std::collections::HashSet<String>> =
    std::sync::LazyLock::new(|| parse_preferred_heads(include_str!(env!("HYVERK_TRUSTED_NODES_SRC"))));

/// Ids whose line in the trust list ends with `prefer-head`: the
/// operator's preferred head.
pub fn parse_preferred_heads(text: &str) -> std::collections::HashSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter(|l| l.split_whitespace().nth(2) == Some("prefer-head"))
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(|id| id.to_ascii_lowercase())
        .collect()
}

pub fn parse_trusted(text: &str) -> std::collections::HashSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|id| id.to_ascii_lowercase())
        .collect()
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            upgrade_after: Duration::from_secs(600),
            fallback_after: None,
            failure_cooldown: Duration::from_secs(300),
            blocked_cooldown: Duration::from_secs(6 * 3600),
            // A copy that loads is never cut for being slow: a
            // dead process (Failed) or a lost session ends it.
            stall_timeout: hyverk_pool::NO_LIMIT,
            policy: Policy::new(DEFAULT_MAX_MEMBERS, None),
            max_nodes: 5000,
            max_nodes_per_ip: 8,
            max_api_links_per_node: 4,
            link_rate_per_sec: 2.0,
            link_burst: 40.0,
            p2p_links: true,
            // Off by default (and in tests); `from_env` turns it on.
            reconnect_grace: Duration::ZERO,
            silent_grace: Duration::ZERO,
            hung_after: Duration::from_secs(120),
            failing_after: 4,
            trusted: None,
            adopt_window: Duration::from_secs(45),
            boot_grace: Duration::ZERO,
            order_key: None,
            update_only: None,
            protected: Vec::new(),
            update_gap_ok: false,
            credits_file: None,
            links_file: None,
            history_file: None,
            fill_pct: 100,
            use_ram: true,
        }
    }
}

impl PoolConfig {
    pub fn from_env() -> Self {
        fn var<T: std::str::FromStr>(k: &str) -> Option<T> {
            std::env::var(k).ok().and_then(|v| v.parse().ok())
        }
        let secs = |k: &str, d: Duration| var::<u64>(k).map(Duration::from_secs).unwrap_or(d);
        let base = Self::default();
        Self {
            upgrade_after: secs("HYVERK_POOL_UPGRADE_SECS", base.upgrade_after),
            // Three minutes: past a hub restart and a reconnect, short
            // enough that a machine that left for good costs little.
            // "off" keeps the fixed model or nothing.
            fallback_after: match std::env::var("HYVERK_POOL_FALLBACK_SECS").as_deref() {
                Ok("off") => None,
                Ok(v) => v.parse().ok().map(Duration::from_secs).or(Some(Duration::from_secs(180))),
                Err(_) => Some(Duration::from_secs(180)),
            },
            failure_cooldown: secs("HYVERK_POOL_COOLDOWN_SECS", base.failure_cooldown),
            blocked_cooldown: secs("HYVERK_POOL_BLOCKED_COOLDOWN_SECS", base.blocked_cooldown),
            stall_timeout: secs("HYVERK_POOL_STALL_SECS", base.stall_timeout),
            // Two machines at least by default: the pool serves what one
            // machine cannot (decision 2026-11-23, POOL26).
            policy: Policy::new(
                var("HYVERK_POOL_MAX_MEMBERS").unwrap_or(base.policy.max_members),
                std::env::var("HYVERK_POOL_MODEL").ok().filter(|m| !m.is_empty()),
            )
            // Never below two: the operator's rule, not a tunable.
            .with_min_members(var::<usize>("HYVERK_POOL_MIN_MEMBERS").unwrap_or(2).max(2))
            // One copy on every lending machine (HYVERK_POOL_SPREAD=on).
            .with_spread(std::env::var("HYVERK_POOL_SPREAD").is_ok_and(|v| v == "on")),
            max_nodes: var("HYVERK_POOL_MAX_NODES").unwrap_or(base.max_nodes),
            max_nodes_per_ip: var("HYVERK_POOL_MAX_NODES_PER_IP").unwrap_or(base.max_nodes_per_ip),
            max_api_links_per_node: var("HYVERK_POOL_MAX_API_LINKS").unwrap_or(base.max_api_links_per_node),
            link_rate_per_sec: base.link_rate_per_sec,
            link_burst: base.link_burst,
            p2p_links: std::env::var("HYVERK_POOL_P2P").map(|v| v != "off").unwrap_or(base.p2p_links),
            // A live node reconnects within seconds of a reset (its backoff
            // restarts at 1 s after a session that held); 30 s covers a slow
            // TLS handshake through a company proxy. It was 90 s, from
            // before nodes noticed a dead session themselves (POOL30).
            // A dropped session never re-forms a copy while its member can
            // still come back: ten minutes, whatever
            // the way the session ended. The node keeps its engine through
            // it and gets the same role back.
            reconnect_grace: secs("HYVERK_POOL_GRACE_SECS", Duration::from_secs(600)),
            silent_grace: secs("HYVERK_POOL_SILENT_GRACE_SECS", Duration::from_secs(600)),
            hung_after: secs("HYVERK_POOL_HUNG_SECS", base.hung_after),
            failing_after: std::env::var("HYVERK_POOL_FAILING_ANSWERS").ok().and_then(|v| v.parse().ok()).unwrap_or(base.failing_after),
            trusted: Some(parse_trusted(include_str!(env!("HYVERK_TRUSTED_NODES_SRC")))),
            // A deploy must not tear down a serving copy: members get 150 s to report it back, and no new
            // copy starts for the first 90 s.
            adopt_window: secs("HYVERK_POOL_ADOPT_SECS", Duration::from_secs(150)),
            boot_grace: secs("HYVERK_POOL_BOOT_GRACE_SECS", Duration::from_secs(90)),
            order_key: order_key_from_env(),
            protected: std::env::var("HYVERK_POOL_PROTECTED")
                .ok()
                .map(|v| v.split(',').map(|p| p.trim().to_ascii_lowercase()).filter(|p| p.len() >= 8).collect())
                .unwrap_or_default(),
            update_gap_ok: std::env::var("HYVERK_UPDATE_GAP_OK").as_deref() == Ok("1"),
            update_only: std::env::var("HYVERK_UPDATE_ONLY").ok().map(|v| {
                // Never the protected machine as canary (S5).
                let protected: Vec<String> = std::env::var("HYVERK_POOL_PROTECTED")
                    .unwrap_or_default()
                    .split(',')
                    .map(|p| p.trim().to_ascii_lowercase())
                    .filter(|p| p.len() >= 8)
                    .collect();
                v.split(',')
                    .map(|p| p.trim().to_ascii_lowercase())
                    .filter(|p| p.len() >= 8 && !protected.iter().any(|q| p.starts_with(q.as_str()) || q.starts_with(p.as_str())))
                    .collect::<Vec<_>>()
            }),
            credits_file: std::env::var_os("HYVERK_CREDITS_FILE").filter(|p| !p.is_empty()).map(Into::into),
            links_file: crate::linkbook::path_from_env(),
            history_file: crate::history::path_from_env(),
            fill_pct: var::<u8>("HYVERK_POOL_FILL_PCT").filter(|p| (10..=100).contains(p)).unwrap_or(100),
            use_ram: std::env::var("HYVERK_POOL_RAM").map(|v| v != "off").unwrap_or(true),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RouteError {
    UnknownNode,
    NotServing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    /// The opener has no live session.
    UnknownNode,
    /// The pair is not allowed to talk in this generation.
    NotAllowed,
    NotServing,
    /// Too many API links open for this node.
    Busy,
    RateLimited,
    TargetGone,
}

impl LinkError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownNode => "node is not connected; only running nodes can open links",
            Self::NotAllowed => "link not allowed for this generation",
            Self::NotServing => "the pool is not serving",
            Self::Busy => "too many open requests for this node",
            Self::RateLimited => "too many links opened; slow down",
            Self::TargetGone => "target node is not connected",
        }
    }
}

pub struct PoolHub {
    catalog: Catalog,
    cfg: PoolConfig,
    inner: Mutex<Inner>,
    replay: Mutex<HashMap<String, u64>>,
    started: Instant,
    pub relay_bytes: AtomicU64,
    /// Woken whenever a front-door slot frees or the clusters change
    /// (POOL29), so queued requests look again.
    pub front_notify: tokio::sync::Notify,
    /// Full replans so far.
    pub replans: AtomicU64,
    draining: std::sync::atomic::AtomicBool,
    /// Link streams waiting for their target (see [`crate::relay`]).
    pub relay: Arc<crate::relay::Relay>,
    /// What keys spend and lending nodes earn (POOL37).
    pub ledger: crate::credits::Ledger,
    /// What the pool did over the last hours and days (dashboard).
    pub history: crate::history::History,
    /// When lending time was last added to the ledger's daily rows.
    uptime_at: Mutex<Option<Instant>>,
}

/// How long a link measurement counts for placement. A node kept out for
/// a slow link gets its chance again after this (and is measured again).
/// How long a link measurement counts. Long, and kept across restarts
/// (ESC-2): a machine's link changes rarely, and a planner that forgets it
/// puts a slow worker back in. A slow-marked machine is tried again once
/// its measurement ages out.
const LINK_MEMORY: Duration = Duration::from_secs(12 * 3600);
/// How long a restarted hub keeps the relay open to the nodes the last hub
/// had, while they say hello again (POOL54).
const RELAY_RESTART_GRACE: Duration = Duration::from_secs(600);
/// A known relay id is saved again only when its record is this old, so a
/// node that reconnects often does not rewrite the file each time.
const RELAY_REFRESH: Duration = Duration::from_secs(3600);
/// How long a hub with a history file but no relay ids in it keeps the
/// relay open to any endpoint after it starts.
const RELAY_OPEN_START: Duration = Duration::from_secs(120);
/// A machine tried in place of a slow worker is not tried again sooner.
const TRIAL_COOLDOWN: Duration = LINK_MEMORY;
/// Round trips a head must have made on a link before it counts.
const LINK_MIN_WAITS: u64 = 50;
/// How long the front-door queue must stay non-empty to reshape the pool.
pub const DEMAND_SUSTAIN: Duration = Duration::from_secs(60);

/// 2026-01-01T00:00:00Z.
const GENERATION_EPOCH: u64 = 1_767_225_600;

/// The first generation id of a hub started at `unix_secs`: seconds since
/// 2026. Ids used to restart at 1 with every hub, so the same number meant
/// a different cluster after a restart, and a node compares that number to
/// decide whether a link or an assignment is for the engine it runs (audit
/// INT-2). A later start is always past every id an earlier one handed out,
/// short of one new generation per second for its whole life.
pub fn first_generation(unix_secs: u64) -> u64 {
    unix_secs.saturating_sub(GENERATION_EPOCH).max(1)
}

/// A member that rejoined this recently may be why its head failed.
/// Two machines of one cluster restart into an update at least this far
/// apart; a mate that rejoined for any reason counts too.
const LEASE_SPACING: Duration = Duration::from_secs(600);
const LEASE_RETRY: Duration = Duration::from_secs(120);
/// A node whose cluster keeps taking requests still gets its turn after
/// asking this long (POOL43: never mid-request, at most 30 min).
const LEASE_MAX_WAIT: Duration = Duration::from_secs(30 * 60);
const MATE_RETURN_WINDOW: Duration = Duration::from_secs(60);
/// llama.cpp aborts the head (SIGABRT) when an RPC peer goes away, so a head
/// abort is usually a worker's link, not the head (POOL54): it reforms at
/// once and the likely culprit takes a strike (POOL56).
///
/// Strikes (POOL56): a node that broke a copy takes one. Two inside
/// [`STRIKE_WINDOW`] leave it out of placement while the copy fits without
/// it, for [`STRIKE_OUT_BASE`] doubling per further strike up to
/// [`STRIKE_OUT_MAX`]; then it comes back on probation. A pool of dozens
/// never needs a node that keeps breaking copies, and a pool that cannot
/// fit the model without it keeps it: something serving beats nothing.
/// The generation number a staging download reports under: real ones are
/// numbered from the clock (`first_generation`), never 0.
const STAGE_GENERATION: u64 = 0;
/// Free disk a node must have beyond the model before it is asked to
/// stage it: the node's own download makes room by deleting other models,
/// which must never be the one it serves.
const STAGE_DISK_MARGIN: u64 = 15 * hyverk_pool::GIB;
/// A member with a warm reserve is replaced after this, not the full
/// reconnect grace (design: failover under two minutes).
const WARM_GRACE: Duration = Duration::from_secs(45);

const STRIKE_WINDOW: Duration = Duration::from_secs(2 * 3600);
const STRIKE_OUT_BASE: Duration = Duration::from_secs(30 * 60);
const STRIKE_OUT_MAX: Duration = Duration::from_secs(6 * 3600);

struct NodeEntry {
    hello: Hello,
    lending: bool,
    budget_bytes: u64,
    /// System RAM lent next to the GPU (POOL28). `None` from nodes older
    /// than two-device workers.
    ram_budget_bytes: Option<u64>,
    /// Why the node is not lending although its owner switched it on.
    paused: Option<&'static str>,
    session: u64,
    ip: Option<IpAddr>,
    joined: Instant,
    api_links: u32,
    links: Bucket,
    tx: UnboundedSender<ToNode>,
    /// The node's iroh endpoint id, hex, from its hello: who may use our
    /// relay (POOL27).
    p2p_id: Option<String>,
    /// Its session dropped while it was in a cluster: the cluster waits for
    /// it until [`PoolConfig::reconnect_grace`] runs out (POOL27).
    away_since: Option<Instant>,
    /// How long its cluster waits for it, by how the session ended.
    away_grace: Duration,
    /// Its last update check (POOL43), and when the hub heard it.
    update_check: Option<(hyverk_pool::protocol::UpdateCheck, Instant)>,
    /// Its disk cannot hold its model: what its owner must free (POOL41).
    disk_short: Option<hyverk_pool::protocol::DiskShort>,
    /// What the models take on its disk and what is free (POOL69).
    disk: Option<hyverk_pool::protocol::DiskUse>,
    /// Its last minute report (POOL73), and when it came.
    telemetry: Option<(hyverk_pool::protocol::Telemetry, Instant)>,
    /// Download rate: last (bytes, when) and a smoothed bytes per second.
    dl_rate: Option<(u64, Instant, f64)>,
}

/// How a node's control session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Departure {
    /// The socket closed or reset: a proxy, a hub-side drop, a restart.
    Closed,
    /// Nothing arrived for the idle timeout.
    Silent,
}

impl NodeEntry {
    /// Its local network for placement (POOL78); see [`site_label`].
    fn site(&self) -> Option<String> {
        self.ip.map(site_label)
    }

    /// Everything the node lends, GPU and RAM.
    fn lent_bytes(&self) -> u64 {
        self.budget_bytes + self.ram_budget_bytes.unwrap_or(0)
    }
}

struct Generation {
    id: u64,
    plan: Plan,
    model: ModelSpec,
    states: HashMap<String, EngineState>,
    head_sent: bool,
    serving: bool,
    /// It has served at least once. A head that restarts (an update, a
    /// crash) sets `serving` false while it reloads from disk; the copy is
    /// still the one serving for make-before-break (production,
    /// 2026-12-02: an update reload let the hub switch to a model on no
    /// disk).
    served: bool,
    last_progress: Instant,
    stats: Option<HeadStats>,
    /// Work the head last reported (see [`head_activity`]) and since when
    /// it has not moved while requests were in flight.
    activity: u64,
    idle_since: Option<Instant>,
    /// Answers the head failed in a row (see [`PoolHub::record_answer`]).
    failed_answers: u32,
    /// Said once per generation: a worker's RPC goes through the hub.
    hub_path_logged: bool,
    /// Chosen to be replaced (bigger model, repack) while it still holds
    /// requests: it takes no new ones and is released when they end.
    draining: bool,
}

#[derive(Default)]
struct Traffic {
    links_active: u32,
    requests_total: u64,
    tokens_total: u64,
    prompt_tokens_total: u64,
    /// Last report of each cluster's head, by generation.
    last: HashMap<u64, (Instant, HeadStats)>,
    /// One entry per stats report over the last [`RATE_WINDOW`].
    window: VecDeque<RateEntry>,
    tokens_per_sec: f64,
    /// Prompt (input) tokens per second over the same window.
    prompt_tokens_per_sec: f64,
    requests_per_min: f64,
    /// Generated tokens per second of each cluster over the same window.
    cluster_tps: HashMap<u64, f64>,
    history: VecDeque<Sample>,
}

/// One head report inside the rate window.
struct RateEntry {
    at: Instant,
    /// Seconds the report covers.
    dt: f64,
    generation: u64,
    tokens: u64,
    prompt_tokens: u64,
    requests: u64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Sample {
    pub t: u64,
    pub tokens_per_sec: f64,
    /// Prompt (input) tokens per second, same window.
    pub prompt_tokens_per_sec: f64,
    pub requests_per_min: f64,
    pub active: u32,
}

struct Inner {
    nodes: HashMap<String, NodeEntry>,
    next_generation: u64,
    next_session: u64,
    /// Strongest model first, then by generation.
    clusters: Vec<Generation>,
    /// When the set of eligible candidates last changed (ESC-4): admits,
    /// reconnects and messages that leave it as it was do not move it, so
    /// churn of nodes that do not lend, or that come straight back, never
    /// holds an upgrade or a repack off for good.
    pool_changed_at: Instant,
    /// Since when the fixed model has not fitted, per planning group
    /// (trusted or not, engine build).
    fixed_unfit_since: HashMap<(bool, u32), Instant>,
    /// Fingerprint of that set: ids and what each lends.
    candidate_set: u64,
    benched_until: HashMap<String, Instant>,
    traffic: Traffic,
    /// Endpoint ids a connected node invited onto our relay, until when.
    /// After a restart, also the pool's own nodes from the saved history
    /// for [`RELAY_RESTART_GRACE`] (POOL54).
    relay_guests: HashMap<String, Instant>,
    /// Relay endpoint ids of pool nodes and when each was last recorded,
    /// saved with the link history.
    relay_known: crate::linkbook::RelayIds,
    /// When each node last broke a copy, inside [`STRIKE_WINDOW`] (POOL56).
    strikes: HashMap<String, Vec<Instant>>,
    /// POOL59 phase 1: the model each node was asked to download ahead
    /// (once per session), and its progress (done, total) as it reports.
    staged: HashMap<String, (String, u64, u64)>,
    /// Models each node finished staging (POOL72): with `staged` (the one in
    /// flight) the hub knows what is on its disk for each plan.
    staged_done: HashMap<String, std::collections::HashSet<String>>,
    /// Members of a serving copy whose `rep` already holds the copy's
    /// model: their departure is repaired after `WARM_GRACE`, not the
    /// full reconnect grace.
    warm: std::collections::HashSet<String>,
    /// A hub that starts with no relay history (the first one that keeps it,
    /// or a lost volume) cannot tell the pool's nodes apart yet: the relay
    /// admits any endpoint until then, so that start does not cut live links.
    relay_open_until: Option<Instant>,
    /// API requests running on each cluster, by generation: the front
    /// door's, members' API links and the demo's, one counter for all so
    /// none of them oversubscribes the engine's slots behind the others'
    /// backs (ESC-6).
    active: HashMap<u64, u32>,
    /// Of those, the front door's (what a stopping hub waits for).
    front_in_flight: u32,
    /// The first generation id of this hub's life: anything below was
    /// handed out by an earlier hub and may be adopted (INT-2 phase 3).
    first_generation: u64,
    /// Clusters from an earlier hub whose members are reporting back.
    adopting: HashMap<u64, Adoption>,
    /// No new copy starts before this (POOL72, [`PoolConfig::boot_grace`]).
    boot_until: Instant,
    /// What the staging last logged (POOL72): its plan, and why a node was
    /// skipped, so the log says it once per change.
    stage_plan_logged: Option<String>,
    stage_skip_logged: HashMap<String, String>,
    /// "Switch waits" said once per member and model, not every tick.
    switch_wait_logged: std::collections::HashSet<(String, String)>,
    /// Why each node's update is held, logged once per change (POOL75).
    lease_hold_logged: HashMap<String, String>,
    /// The hub is stopping (set by [`PoolHub::begin_drain`]): placement is
    /// frozen and no node is told to stop its engine. Sessions close one by
    /// one as the hub goes; replanning on each close released live
    /// clusters to members still connected, and the next hub found nothing
    /// to adopt (seen on the v66 to v67 deploy).
    frozen: bool,
    /// When each node was last let restart into an update.
    leases: HashMap<String, Instant>,
    /// When each node waiting for an update turn first asked.
    lease_asks: HashMap<String, Instant>,
    /// Control sessions ended since the hub started, by cause.
    session_ends: std::collections::BTreeMap<&'static str, u64>,
    /// Each node's RPC link as its last head measured it (ESC-2).
    links: HashMap<String, (Instant, placement::LinkQuality)>,
    /// Worker -> head, for links a head measured as `lan` (POOL78): the
    /// two share a local network even when they reach the hub by
    /// different public addresses (IPv4 and IPv6 from one home).
    lan_with: HashMap<String, String>,
    /// Each machine's measured speed as head, by model (POOL79).
    heads: crate::linkbook::Heads,
    /// When each node was last tried in place of a slow worker.
    tried: HashMap<String, Instant>,
    /// The trial running now, if any.
    trial: Option<Trial>,
    /// `links` or `tried` changed since the last save.
    links_dirty: bool,
    /// Requests waiting at the front door, and since when it has not been
    /// empty (POOL35).
    queued: usize,
    queued_since: Option<Instant>,
}

/// A copy re-formed with an unmeasured machine in place of a slow worker,
/// to learn whether it is faster (ESC-2). Kept if its measured wait beats
/// the worker it replaced; otherwise the earlier layout comes back.
#[derive(Debug, Clone)]
struct Trial {
    generation: u64,
    machine: String,
    replaced: String,
    baseline_ms: f64,
    started: Instant,
    before: Plan,
}

/// A live cluster from before a restart, as its members report it.
struct Adoption {
    since: Instant,
    reports: HashMap<String, hyverk_pool::protocol::Running>,
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn full(burst: f64, now: Instant) -> Self {
        Self { tokens: burst, at: now }
    }

    fn take(&mut self, now: Instant, rate: f64, burst: f64) -> bool {
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * rate).min(burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Holds a link's slot in the per-node and global counters until dropped.
pub struct LinkGuard {
    hub: Arc<PoolHub>,
    from: String,
    purpose: LinkPurpose,
    /// The cluster whose engine slot this link holds, when it counts one.
    slot: Option<u64>,
    /// Resolves when the target accepts. Registered with the relay before
    /// the offer went out (INT-5), so a fast target never finds no link.
    accepted: Option<tokio::sync::oneshot::Receiver<axum::extract::ws::WebSocket>>,
}

impl LinkGuard {
    /// The target's socket once it accepts; once per link.
    pub fn take_accepted(&mut self) -> tokio::sync::oneshot::Receiver<axum::extract::ws::WebSocket> {
        self.accepted.take().unwrap_or_else(|| tokio::sync::oneshot::channel().1)
    }
}

impl Drop for LinkGuard {
    fn drop(&mut self) {
        {
            let mut inner = self.hub.inner.lock().unwrap();
            inner.traffic.links_active = inner.traffic.links_active.saturating_sub(1);
            if self.purpose == LinkPurpose::Api {
                if let Some(n) = inner.nodes.get_mut(&self.from) {
                    n.api_links = n.api_links.saturating_sub(1);
                }
            }
            if let Some(n) = self.slot.and_then(|g| inner.active.get_mut(&g)) {
                *n = n.saturating_sub(1);
            }
        }
        if self.slot.is_some() {
            self.hub.front_notify.notify_waiters();
        }
    }
}

/// Opener id of the hub's own links (the try-it page). Node ids are hex
/// public keys, so this can never collide with one.
pub const DEMO_OPENER: &str = "hub-demo";
/// Opener id of the front door's links (POOL29).
pub const FRONT_OPENER: &str = "hub-front";

/// One front-door request holding a slot on a cluster. Dropping it frees
/// the slot and wakes the queue.
pub struct FrontSlot {
    hub: Arc<PoolHub>,
    pub generation: u64,
    pub head: String,
}

impl Drop for FrontSlot {
    fn drop(&mut self) {
        {
            let mut inner = self.hub.inner.lock().unwrap();
            if let Some(n) = inner.active.get_mut(&self.generation) {
                *n = n.saturating_sub(1);
            }
            inner.front_in_flight = inner.front_in_flight.saturating_sub(1);
        }
        self.hub.front_notify.notify_waiters();
    }
}

/// The cluster that answered a try-it request, summed over its machines.
#[derive(Debug, Clone, Serialize)]
pub struct DemoCluster {
    pub generation: u64,
    pub head: String,
    pub model_id: String,
    pub model_name: String,
    pub params_total_b: f32,
    pub params_active_b: f32,
    pub context: u32,
    pub machines: usize,
    pub weights_bytes: u64,
    pub footprint_bytes: u64,
    pub lent_bytes: u64,
    pub ram_bytes: u64,
    pub accelerators: Vec<&'static str>,
}

/// Public dashboard payload. Node ids are shortened and no address leaves
/// the hub.
#[derive(Debug, Clone, Serialize)]
pub struct PoolStats {
    /// Control sessions ended since the hub started, by cause (`silent`,
    /// `socket closed`, `closed by node`, `read error`, `send failed`).
    pub session_ends: std::collections::BTreeMap<&'static str, u64>,
    pub state: PoolState,
    pub generation: Option<u64>,
    pub model: Option<ModelInfo>,
    pub nodes_online: usize,
    pub nodes_lending: usize,
    pub lent_bytes: u64,
    pub members: usize,
    /// The first [`PUBLIC_NODES`] nodes: cluster members, then by budget.
    pub nodes: Vec<NodeInfo>,
    /// All nodes connected, of which `nodes` is the head of the list.
    pub nodes_total: usize,
    pub traffic: TrafficInfo,
    /// One entry per cluster, strongest model first.
    pub clusters: Vec<ClusterInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    pub history: Vec<Sample>,
    pub hub: HubInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub license: String,
    pub params_total_b: f32,
    pub params_active_b: f32,
    pub context: u32,
    pub parallel: u32,
    pub footprint_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeInfo {
    pub id: String,
    pub name: String,
    pub os: String,
    pub accelerator: &'static str,
    pub ram_bytes: u64,
    /// Accelerator memory lent.
    pub budget_bytes: u64,
    /// System RAM lent next to the GPU (POOL28).
    pub ram_budget_bytes: u64,
    pub lending: bool,
    /// `on_battery` or `low_power` while the node's power source pauses it.
    pub paused: Option<&'static str>,
    /// Generation id of the cluster this node is a member of.
    pub cluster: Option<u64>,
    pub role: Option<&'static str>,
    pub share_bytes: Option<u64>,
    /// Part of `share_bytes` in system RAM, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_ram_bytes: Option<u64>,
    /// The head's RPC link to this worker, measured on the real stream
    /// (POOL21): path, round trip, and how long the head waits on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkInfo>,
    pub engine: Option<&'static str>,
    /// Memory of a discrete GPU; absent on Apple silicon (unified memory,
    /// see `ram_bytes`) and on CPU-only machines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_bytes: Option<u64>,
    /// What the machine reports it is (POOL42): chip or GPU model, CPU,
    /// cores, OS version, free disk. Bounded text, no names or paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caps: Option<hyverk_pool::protocol::HostCaps>,
    /// The ledger's account of this machine's key (POOL37, POOL46): what it
    /// earned serving, was granted, spent as an agent, and its balance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<NodeCreditInfo>,
    /// While its engine downloads the model: bytes done and total.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<DownloadInfo>,
    pub online_secs: u64,
    /// Local network it shares with other machines online (POOL78): "1",
    /// "2"... by the order of their ids. Absent when no other machine is
    /// behind its router. Never the address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Its measured average ms per token as head, by model (POOL79): what
    /// placement compares to pick a copy's head.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub head_ms: std::collections::BTreeMap<String, u64>,
    pub version: String,
    /// Its disk cannot hold its model: free space its owner must make.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_short: Option<hyverk_pool::protocol::DiskShort>,
    /// What the models take on its disk and what is free (POOL69).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<hyverk_pool::protocol::DiskUse>,
    /// Its last update check (POOL43). Absent from nodes before 0.1.24.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateInfo>,
    /// Why a machine outside every copy is there, in plain words: its
    /// owner has collaboration off, it waits for more machines, it is the
    /// reserve, or it is left out for a while after breaking copies. No
    /// names, no addresses: only the pool's own view of the machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct NodeCreditInfo {
    /// Credits earned (1 credit = 1 token), truncated: the ledger's
    /// `NodeCredit.credits`.
    pub earned: u64,
    /// The welcome credits this key was given, once (POOL46).
    pub granted: u64,
    /// Prompt plus answer tokens this key spent calling the network as an
    /// agent. The owner's local endpoint is free and never counted.
    pub spent: u64,
    /// `granted + earned - spent`, from [`crate::credits::Ledger::balance`];
    /// slightly below zero after a last answer that cost more than was left.
    pub balance: i64,
    /// Tokens served by the clusters it was in.
    pub tokens_served: u64,
    /// Of those, as head.
    pub tokens_as_head: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DownloadInfo {
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Bytes per second over the last reports, and the time left at that
    /// rate (POOL73). Zero and absent until two reports are in.
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub bytes_per_sec: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateInfo {
    /// `app`, `headless` or `source`.
    pub mode: String,
    pub latest: Option<String>,
    /// Seconds since the check, as the hub measured it.
    pub checked_secs_ago: u64,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkInfo {
    pub path: String,
    /// `lan` or `internet` for a direct path, as the head sees it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub net: String,
    pub rtt_ms: u64,
    pub waits: u64,
    pub wait_ms: u64,
    /// Average wait per round trip: network both ways plus the worker's compute.
    pub ms_per_wait: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficInfo {
    pub requests_active: u32,
    pub requests_per_min: f64,
    /// Generated (output) tokens per second, last minute, all clusters.
    pub tokens_per_sec: f64,
    /// Prompt (input) tokens per second, same window.
    pub prompt_tokens_per_sec: f64,
    /// Generation speed of one request, as the head's engine measures it.
    pub single_stream_tps: f64,
    /// `single_stream_tps` times the engine's parallel slots.
    pub capacity_tps: f64,
    pub requests_total: u64,
    pub tokens_total: u64,
    pub prompt_tokens_total: u64,
    pub links_active: u32,
    pub relay_bytes: u64,
}

/// One cluster on the dashboard: sums over its machines, never per machine.
#[derive(Debug, Clone, Serialize)]
pub struct ClusterInfo {
    pub generation: u64,
    pub state: PoolState,
    pub model_id: String,
    pub model_name: String,
    pub head: String,
    pub machines: usize,
    pub lent_bytes: u64,
    pub footprint_bytes: u64,
    pub requests_active: u32,
    pub slots: u32,
    pub single_stream_tps: f64,
    pub capacity_tps: f64,
    /// Tokens this cluster generated per second over the last minute.
    pub tokens_per_sec: f64,
    /// Workers whose RPC stream runs through the hub relay instead of a
    /// direct link, as the head reports it (audit PERF-1). 0 is the goal.
    pub rpc_through_hub: usize,
    /// The local network all its machines share (POOL78), as
    /// [`NodeInfo::network`] names it; absent when they span networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_network: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubInfo {
    pub version: &'static str,
    pub protocol: u16,
    pub uptime_secs: u64,
}

impl PoolHub {
    pub fn new(catalog: Catalog, cfg: PoolConfig) -> Self {
        let now = Instant::now();
        let ledger = crate::credits::Ledger::open(cfg.credits_file.clone());
        let cfg_history = cfg.history_file.clone();
        let boot_until = now + cfg.boot_grace;
        let (links, tried, relay_known, heads) =
            cfg.links_file.as_deref().map(|p| crate::linkbook::load(p, now, LINK_MEMORY)).unwrap_or_default();
        // A restarted host starts the relay with the hub, and the relay asks
        // the hub who may use it. Until each node has said hello again it
        // would refuse them, its clients back off, and a copy whose RPC link
        // rides the relay loses it: llama.cpp aborts the head on a lost RPC
        // peer (POOL54; hub deploys were the usual trigger). The pool's
        // own nodes keep the relay through the restart.
        let cfg_links_present = cfg.links_file.is_some();
        let relay_guests: HashMap<String, Instant> =
            relay_known.keys().map(|id| (id.clone(), now + RELAY_RESTART_GRACE)).collect();
        Self {
            catalog,
            cfg,
            inner: Mutex::new(Inner {
                lan_with: HashMap::new(),
                heads,
                nodes: HashMap::new(),
                next_generation: first_generation(unix_now()),
                first_generation: first_generation(unix_now()),
                adopting: HashMap::new(),
                boot_until,
                stage_plan_logged: None,
                stage_skip_logged: HashMap::new(),
                switch_wait_logged: Default::default(),
                lease_hold_logged: HashMap::new(),
                frozen: false,
                leases: HashMap::new(),
                lease_asks: HashMap::new(),
                session_ends: Default::default(),
                links,
                tried,
                trial: None,
                links_dirty: false,
                queued: 0,
                queued_since: None,
                next_session: 1,
                clusters: Vec::new(),
                pool_changed_at: now,
                fixed_unfit_since: HashMap::new(),
                candidate_set: 0,
                benched_until: HashMap::new(),
                relay_guests,
                relay_open_until: (cfg_links_present && relay_known.is_empty()).then(|| now + RELAY_OPEN_START),
                relay_known,
                strikes: HashMap::new(),
                staged: HashMap::new(),
                staged_done: HashMap::new(),
                warm: Default::default(),
                active: HashMap::new(),
                front_in_flight: 0,
                traffic: Traffic::default(),
            }),
            replay: Mutex::new(HashMap::new()),
            started: now,
            relay_bytes: AtomicU64::new(0),
            front_notify: tokio::sync::Notify::new(),
            replans: AtomicU64::new(0),
            draining: std::sync::atomic::AtomicBool::new(false),
            relay: Arc::new(crate::relay::Relay::default()),
            ledger,
            history: crate::history::History::open(cfg_history, unix_now()),
            uptime_at: Mutex::new(None),
        }
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The key that signs orders to a node at `version` (POOL73), when
    /// the hub has one and the node checks signatures.
    pub fn order_key_for(&self, version: &str) -> Option<[u8; 32]> {
        self.cfg.order_key.filter(|_| !hyverk_pool::release::is_newer("0.1.37", version))
    }

    pub fn challenge(&self) -> ToNode {
        ToNode::Challenge { protocol: PROTOCOL_VERSION, nonce: identity::random_nonce() }
    }

    /// Verify a hello against the nonce this connection was challenged with
    /// and register the node. Returns the session id the caller passes back
    /// to [`PoolHub::disconnect`].
    pub fn admit(
        &self,
        nonce: &str,
        hello: Hello,
        ip: Option<IpAddr>,
        tx: UnboundedSender<ToNode>,
    ) -> Result<u64, String> {
        if hello.protocol != PROTOCOL_VERSION {
            return Err(format!("protocol {} not supported, need {PROTOCOL_VERSION}", hello.protocol));
        }
        identity::verify_hello(&hello.node_id, nonce, &hello.sig).map_err(|e| e.to_string())?;
        validate_hello(&hello)?;
        let mut hello = hello;
        let p2p_id = hello
            .peer
            .as_deref()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_ascii_lowercase));
        if !self.cfg.p2p_links {
            hello.peer = None;
        }
        // Plain RPC has no authentication: only on a private network. A
        // node that offers it elsewhere still joins, over links (SEC-4).
        if hello.direct.as_ref().is_some_and(|d| !hyverk_pool::protocol::is_private_host(&d.host)) {
            warn!(node = %short(&hello.node_id), "Direct RPC offered on a public address; ignored");
            hello.direct = None;
        }

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        let replacing = inner.nodes.contains_key(&hello.node_id);
        if !replacing {
            if inner.nodes.len() >= self.cfg.max_nodes {
                return Err("pool is full".into());
            }
            if let Some(ip) = ip {
                // IPv6 by /64: one host routes a whole /64, so counting
                // single addresses limited nothing (audit ESC-7).
                let group = ip_group(ip);
                let same_ip = inner.nodes.values().filter(|n| n.ip.map(ip_group) == Some(group)).count();
                if same_ip >= self.cfg.max_nodes_per_ip {
                    return Err("too many nodes from this address".into());
                }
            }
        }
        let session = inner.next_session;
        inner.next_session += 1;
        let node_id = hello.node_id.clone();
        let running = hello.running.clone();
        let entry = NodeEntry {
            lending: hello.lending,
            budget_bytes: hello.budget_bytes,
            ram_budget_bytes: hello.ram_budget_bytes,
            paused: pause_reason(hello.lending, hello.paused.as_deref()),
            hello,
            session,
            ip,
            joined: now,
            api_links: 0,
            links: Bucket::full(self.cfg.link_burst, now),
            tx,
            p2p_id,
            away_since: None,
            update_check: None,
            disk_short: None,
            disk: None,
            telemetry: None,
            dl_rate: None,
            away_grace: Duration::ZERO,
        };
        if let Some(id) = entry.p2p_id.clone() {
            let stale = inner.relay_known.get(&id).is_none_or(|t| now.saturating_duration_since(*t) >= RELAY_REFRESH);
            if stale {
                inner.relay_known.insert(id, now);
                inner.links_dirty = true;
            }
        }
        let _ = entry.tx.send(ToNode::Welcome { node_id: node_id.clone() });
        // An update turn this node already holds, from before a hub restart
        // (POOL75, S9): no second turn is granted while it runs.
        if let Some(l) = entry.hello.lease.as_ref().filter(|l| l.age_secs < LEASE_ACTIVE.as_secs() && l.version != entry.hello.version) {
            let at = now.checked_sub(Duration::from_secs(l.age_secs)).unwrap_or(now);
            inner.leases.insert(node_id.clone(), at);
            info!(node = %short(&node_id), version = %l.version, age_secs = l.age_secs, "Update turn learned back from the node");
        }
        if let Some(old) = inner.nodes.insert(node_id.clone(), entry) {
            info!(node = %short(&node_id), old_session = old.session, "Node reconnected; old session replaced");
            // Always hand the role back, also when the new session arrives
            // before the old one was seen to drop: a node that restarted
            // fast (an app update) otherwise never gets its role again and
            // the hub routes to an engine that is not there. A node that
            // kept its engine keeps it on the same assignment.
            resend_assignment(&mut inner, &node_id);
        }
        if let Some(r) = running {
            self.report_running(&mut inner, &node_id, r, now);
        }
        let n = &inner.nodes[&node_id];
        info!(
            node = %short(&node_id),
            name = %n.hello.name,
            budget_gib = gib(n.budget_bytes),
            lending = n.lending,
            direct = n.hello.direct.is_some(),
            "Pool node admitted"
        );
        self.reconcile(&mut inner, now);
        Ok(session)
    }

    pub fn disconnect(&self, node_id: &str, session: u64) {
        self.disconnect_as(node_id, session, Departure::Closed);
    }

    /// Count a session end by cause, for /stats and the monitor.
    pub fn session_ended(&self, cause: &'static str) {
        *self.inner.lock().unwrap().session_ends.entry(cause).or_insert(0) += 1;
    }

    pub fn disconnect_as(&self, node_id: &str, session: u64, how: Departure) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if inner.nodes.get(node_id).map(|n| n.session) != Some(session) {
            return;
        }
        let in_cluster = inner.clusters.iter().any(|g| g.plan.members.iter().any(|m| m.node_id == node_id));
        let grace = match how {
            Departure::Closed => self.cfg.reconnect_grace,
            Departure::Silent => self.cfg.silent_grace,
        };
        // A warm reserve takes its place soon (POOL59): waiting the full
        // grace would keep the copy down for minutes for nothing.
        let grace = if inner.warm.contains(node_id) { grace.min(WARM_GRACE) } else { grace };
        if in_cluster && !grace.is_zero() {
            if let Some(n) = inner.nodes.get_mut(node_id) {
                n.away_since = Some(now);
                n.away_grace = grace;
            }
            info!(node = %short(node_id), grace_secs = grace.as_secs(), ?how, "Pool node away; its cluster waits for it");
            return;
        }
        inner.nodes.remove(node_id);
        inner.staged.remove(node_id);
        info!(node = %short(node_id), "Pool node left");
        self.reconcile(&mut inner, now);
    }

    /// A message from the control session `session` of `node_id`. A session
    /// that a newer one replaced may still deliver what it had in flight;
    /// it no longer speaks for the node (INT-6).
    pub fn on_session_message(&self, node_id: &str, session: u64, msg: ToCoordinator) {
        self.handle(node_id, Some(session), msg);
    }

    /// A message from the node's current session.
    pub fn on_message(&self, node_id: &str, msg: ToCoordinator) {
        self.handle(node_id, None, msg);
    }

    fn handle(&self, node_id: &str, session: Option<u64>, msg: ToCoordinator) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if let Some(session) = session {
            if inner.nodes.get(node_id).map(|n| n.session) != Some(session) {
                debug!(node = %short(node_id), session, "Message from a replaced session ignored");
                return;
            }
        }
        match msg {
            ToCoordinator::Hello(_) => warn!(node = %short(node_id), "Duplicate hello ignored"),
            ToCoordinator::DiskShort { short: d, disk } => {
                if let Some(n) = inner.nodes.get_mut(node_id) {
                    if disk.is_some() {
                        n.disk = disk;
                    }
                    if n.disk_short != d {
                        if let Some(d) = &d {
                            warn!(node = %short(node_id), volume = %d.volume, needs_gib = gib(d.needs_free_bytes), "Node's disk cannot hold its model");
                        }
                        n.disk_short = d;
                        // Placement leaves a disk-short node out (POOL56).
                        self.reconcile(&mut inner, now);
                    }
                }
            }
            ToCoordinator::UpdateCheck(c) => {
                if let Some(n) = inner.nodes.get_mut(node_id) {
                    n.update_check = Some((c, now));
                }
            }
            ToCoordinator::UpdateLease { version } => {
                // A canary release (POOL73): with HYVERK_UPDATE_ONLY set,
                // only the machines it names get their turn; the others wait.
                let allowed = self.cfg.update_only.as_ref().is_none_or(|only| only.iter().any(|p| node_id.starts_with(p.as_str())));
                let decision = if allowed {
                    let cfg = self.cfg.clone();
                    let trusted = |id: &str| self.is_trusted(id);
                    update_lease(&mut inner, &cfg, &trusted, node_id, &version, now)
                } else {
                    LeaseDecision::Hold("not in this release's canary list".into())
                };
                let granted = decision == LeaseDecision::Grant;
                if let LeaseDecision::Hold(why) = &decision {
                    if inner.lease_hold_logged.get(node_id) != Some(why) {
                        info!(node = %short(node_id), %version, %why, "Update held");
                        inner.lease_hold_logged.insert(node_id.to_string(), why.clone());
                    }
                }
                if granted {
                    info!(node = %short(node_id), %version, "Update restart allowed");
                }
                if let Some(n) = inner.nodes.get(node_id) {
                    let _ = n.tx.send(ToNode::UpdateLease { granted, retry_secs: LEASE_RETRY.as_secs() });
                }
            }
            ToCoordinator::Lending { lending, budget_bytes, paused, ram_budget_bytes } => {
                let Some(n) = inner.nodes.get_mut(node_id) else { return };
                n.paused = pause_reason(lending, paused.as_deref());
                if n.lending == lending && n.budget_bytes == budget_bytes && n.ram_budget_bytes == ram_budget_bytes {
                    return;
                }
                n.lending = lending;
                n.budget_bytes = budget_bytes;
                n.ram_budget_bytes = ram_budget_bytes;
                info!(node = %short(node_id), lending, budget_gib = gib(budget_bytes), ram_gib = gib(ram_budget_bytes.unwrap_or(0)), paused = n.paused.unwrap_or("no"), "Lending changed");
                self.reconcile(&mut inner, now);
            }
            ToCoordinator::Engine { generation, state } if generation == STAGE_GENERATION => {
                let Some(staged) = inner.staged.get_mut(node_id) else { return };
                if let EngineState::Downloading { done_bytes, total_bytes } = &state {
                    staged.1 = *done_bytes;
                    staged.2 = *total_bytes;
                }
                if staged.2 > 0 && staged.1 >= staged.2 {
                    let m = staged.0.clone();
                    inner.staged_done.entry(node_id.to_string()).or_default().insert(m);
                }
                let Some(staged) = inner.staged.get(node_id) else { return };
                // The node keeps one download per model: when it becomes
                // the head of a forming copy of the model it was staging,
                // its progress still comes under the staging number. Count
                // it for that copy, or the copy would look stalled.
                let model = staged.0.clone();
                for g in inner.clusters.iter_mut().filter(|g| !g.serving && g.model.id == model && g.plan.head() == node_id) {
                    g.last_progress = now;
                    if matches!(state, EngineState::Downloading { .. }) {
                        g.states.insert(node_id.to_string(), state.clone());
                    }
                }
            }
            ToCoordinator::Telemetry(t) => {
                if let Some(n) = inner.nodes.get_mut(node_id) {
                    n.telemetry = Some((t.sanitized(), now));
                }
            }
            ToCoordinator::Engine { generation, state } => {
                if let (EngineState::Downloading { done_bytes, .. }, Some(n)) = (&state, inner.nodes.get_mut(node_id)) {
                    n.dl_rate = Some(match n.dl_rate {
                        Some((b, at, r)) if *done_bytes >= b && now.duration_since(at) >= Duration::from_secs(2) => {
                            let inst = (*done_bytes - b) as f64 / now.duration_since(at).as_secs_f64();
                            (*done_bytes, now, if r > 0.0 { 0.7 * r + 0.3 * inst } else { inst })
                        }
                        Some(keep) if *done_bytes >= keep.0 => keep,
                        _ => (*done_bytes, now, 0.0),
                    });
                }
                // A head whose engine dies while one of its members is away
                // or has just come back died of that member, not of its own
                // fault: benching it would leave a two-machine pool without
                // a copy for the whole cooldown (seen live on 0.1.20 day).
                let mate_missing = inner.clusters.iter().find(|g| g.id == generation).is_some_and(|g| {
                    node_id == g.plan.head()
                        && g.plan.members.iter().filter(|m| m.node_id != node_id).any(|m| {
                            inner.nodes.get(&m.node_id).is_none_or(|n| {
                                n.away_since.is_some() || now.duration_since(n.joined) < MATE_RETURN_WINDOW
                            })
                        })
                });
                // A head that aborted on a lost RPC peer: the first time in
                // the window it forms again at once instead of sitting out
                // the cooldown (POOL54: otherwise each abort adds five minutes).
                let peer_abort = !mate_missing
                    && inner.clusters.iter().find(|g| g.id == generation).is_some_and(|g| node_id == g.plan.head())
                    && matches!(&state, EngineState::Failed { detail } if detail.contains("SIGABRT"));
                // Who broke it (POOL56): the member that was away, or the
                // worker most likely to have dropped its link; the head
                // itself when no worker stands out.
                let culprits: Vec<String> = match inner.clusters.iter().find(|g| g.id == generation) {
                    Some(g) if mate_missing && matches!(state, EngineState::Failed { .. }) => g
                        .plan
                        .members
                        .iter()
                        .filter(|m| m.node_id != node_id)
                        .filter(|m| inner.nodes.get(&m.node_id).is_none_or(|n| n.away_since.is_some()))
                        .map(|m| m.node_id.clone())
                        .collect(),
                    Some(g) if peer_abort => vec![likely_dropout(&inner.nodes, g).unwrap_or_else(|| node_id.to_string())],
                    Some(g) if node_id != g.plan.head() && matches!(state, EngineState::Failed { .. }) => vec![node_id.to_string()],
                    _ => Vec::new(),
                };
                let Some(g) = inner.clusters.iter_mut().find(|g| g.id == generation) else { return };
                if !g.plan.contains(node_id) {
                    return;
                }
                g.last_progress = now;
                // Stopped is the node cancelling its own assignment (a new
                // one replaced it, or it is shutting down), not a fault of
                // the machine: it is not benched. A member of a live copy
                // that stopped although the hub did not release it gets its
                // assignment again, and a download resumes where it was
                // (2026-11-25: a five-minute bench of a worker 30 GiB into
                // Qwen3.8 left the public service idle).
                if state == EngineState::Stopped {
                    g.states.remove(node_id);
                    if inner.nodes.get(node_id).is_some_and(|n| n.away_since.is_none()) {
                        info!(node = %short(node_id), generation, "Member stopped its engine; handing its role back");
                        resend_assignment(&mut inner, node_id);
                    }
                    return;
                }
                let failed = matches!(state, EngineState::Failed { .. });
                let progress_only = matches!(state, EngineState::Downloading { .. } | EngineState::Starting);
                // A network that refuses our model source will refuse it again
                // in five minutes, and on managed networks each refusal can
                // alert the owner: leave that node out for long (POOL27).
                let blocked = matches!(&state, EngineState::Failed { detail } if detail.contains(BLOCKED_MARK));
                if let EngineState::Failed { detail } = &state {
                    warn!(node = %short(node_id), generation, %detail, "Engine failed");
                }
                let head_ready = node_id == g.plan.head() && state == EngineState::Ready;
                // A worker whose engine starts again under a head that is
                // already connected to it: the head's RPC session points at
                // the dead server and aborts on the next request. Reform the
                // copy now instead of waiting for that.
                let restarted = g.head_sent
                    && node_id != g.plan.head()
                    && g.states.get(node_id) == Some(&EngineState::Ready)
                    && matches!(state, EngineState::Starting | EngineState::Downloading { .. });
                g.states.insert(node_id.to_string(), state);
                if head_ready && !g.serving {
                    g.serving = true;
                    g.served = true;
                    info!(generation, model = %g.model.id, members = g.plan.members.len(), "Pool serving");
                }
                if restarted {
                    warn!(node = %short(node_id), generation, "Worker engine restarted under its head; reforming the copy");
                    if let Some(i) = inner.clusters.iter().position(|g| g.id == generation) {
                        let g = inner.clusters.remove(i);
                        release(&mut inner, g);
                    }
                }
                for id in &culprits {
                    strike(&mut inner, id, now, "broke a copy");
                }
                if failed && !((mate_missing || peer_abort) && !blocked) {
                    let pause = if blocked { self.cfg.blocked_cooldown } else { self.cfg.failure_cooldown };
                    inner.benched_until.insert(node_id.to_string(), now + pause);
                } else if failed {
                    if peer_abort {
                        info!(node = %short(node_id), generation, "Head aborted, likely a lost RPC peer; reforming, not benched");
                    } else {
                        info!(node = %short(node_id), generation, "Head failed while a member was away; not benched");
                    }
                    // Its copy is gone all the same: free it so the head
                    // forms again with whoever is there.
                    if let Some(i) = inner.clusters.iter().position(|g| g.id == generation) {
                        let g = inner.clusters.remove(i);
                        release(&mut inner, g);
                    }
                }
                // Download progress and "starting" change nothing placement
                // reads. A downloading node reports once a second, and a
                // replan of the whole pool for each report, under the one
                // lock, is what stopped a large hub (audit ESC-1).
                if progress_only && !restarted {
                    return;
                }
                self.reconcile(&mut inner, now);
            }
            ToCoordinator::Stats(s) => {
                let first_gen = inner.first_generation;
                let Inner { clusters, traffic, links, links_dirty, lan_with, heads, .. } = &mut *inner;
                let Some(g) = clusters.iter_mut().find(|g| g.id == s.generation) else { return };
                if node_id != g.plan.head() {
                    return;
                }
                let (served, first, (d_req, d_in, d_out)) = traffic.record(now, &s);
                // The head's speed for this model, from the copy's own
                // decode rate while it generates (POOL79).
                if d_out > 0 && s.predicted_tps.is_finite() && s.predicted_tps > 0.0 {
                    let key = (node_id.to_string(), g.model.id.clone());
                    let next = crate::linkbook::HeadSpeed::add(heads.get(&key).copied(), 1000.0 / s.predicted_tps);
                    heads.insert(key, next);
                    *links_dirty = true;
                }
                // Same rule as the credits: an adopted cluster's first report
                // carries what it did under the earlier hub.
                if !(first && g.id < first_gen) {
                    self.history.record_heads(unix_now(), d_req, d_in, d_out);
                }
                // Earnings from the head's own counters. A cluster adopted
                // after a restart reports what it served before it: that
                // was credited by the earlier hub.
                if !(first && g.id < first_gen) {
                    let shares: Vec<(String, u64)> = g.plan.members.iter().map(|m| (m.node_id.clone(), m.share_bytes)).collect();
                    let tokens = crate::credits::earned_tokens(served, d_in, earn_prompt());
                    // A copy with machines the hub does not trust reports
                    // its own work: pending until a replay check (B3).
                    let checked = g.plan.members.iter().all(|m| self.cfg.trusted.as_ref().is_none_or(|t| t.contains(&m.node_id.to_ascii_lowercase())));
                    if checked {
                        self.ledger.credit_at(&shares, tokens, d_req, unix_now());
                    } else {
                        self.ledger.credit_pending(&shares, tokens, d_req, unix_now());
                    }
                }
                // A head that holds requests does RPC round trips for every
                // token. None at all for `hung_after` means its engine is
                // stuck (a worker that vanished without closing its socket
                // blocks llama.cpp for good) while its node keeps pinging.
                // Heads that report no links give no signal and are left alone.
                if !g.hub_path_logged {
                    if let Some(l) = s.links.iter().find(|l| l.path == "hub") {
                        g.hub_path_logged = true;
                        warn!(generation = g.id, worker = %short(&l.node_id), "RPC to this worker goes through the hub relay: two extra internet trips per token until the cluster reforms");
                    }
                }
                for l in s.links.iter().filter(|l| l.waits >= LINK_MIN_WAITS) {
                    let q = placement::LinkQuality {
                        path: l.path.clone(),
                        rtt_ms: l.rtt_ms,
                        ms_per_wait: l.wait_ms as f64 / l.waits as f64,
                    };
                    links.insert(l.node_id.clone(), (now, q));
                    *links_dirty = true;
                    if l.path == "direct" && l.net == "lan" {
                        lan_with.insert(l.node_id.clone(), node_id.to_string());
                    } else {
                        lan_with.remove(&l.node_id);
                    }
                }
                let activity = head_activity(&s);
                let working = s.requests_active > 0 && !s.links.is_empty();
                if !working || activity != g.activity {
                    g.idle_since = None;
                } else if g.idle_since.is_none() {
                    g.idle_since = Some(now);
                }
                g.activity = activity;
                let hung = !self.cfg.hung_after.is_zero()
                    && g.serving
                    && g.idle_since.is_some_and(|t| now.duration_since(t) >= self.cfg.hung_after);
                g.stats = Some(s);
                if hung {
                    let generation = g.id;
                    warn!(generation, secs = self.cfg.hung_after.as_secs(), "Head holds requests and its engine does no work; reforming the cluster");
                    if let Some(i) = inner.clusters.iter().position(|g| g.id == generation) {
                        let g = inner.clusters.remove(i);
                        release(&mut inner, g);
                    }
                    self.reconcile(&mut inner, now);
                } else if self.settle_trial(&mut inner, now) {
                    self.reconcile(&mut inner, now);
                }
            }
        }
    }

    /// What the front door holds in its queue now (POOL35). The hub's tick
    /// loop calls this before [`PoolHub::tick`].
    pub fn set_demand(&self, queued: usize) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        inner.queued = queued;
        if queued == 0 {
            inner.queued_since = None;
        } else if inner.queued_since.is_none() {
            inner.queued_since = Some(now);
        }
    }

    /// Feed the dashboard history with what is true now; the hub's feed
    /// loop calls this every couple of seconds.
    pub fn sample_history(&self, queue: usize) {
        let g = {
            let inner = self.inner.lock().unwrap();
            let serving: Vec<&Generation> =
                inner.clusters.iter().filter(|g| g.serving && !g.draining && inner.nodes.contains_key(g.plan.head())).collect();
            crate::history::Gauges {
                tokens_per_sec: inner.traffic.tokens_per_sec,
                queue: queue as u64,
                lending: inner.nodes.values().filter(|n| n.lending && n.away_since.is_none()).count() as u64,
                online: inner.nodes.len() as u64,
                lent_bytes: {
                    let ram = self.ram_counts(&inner);
                    inner.nodes.values().filter(|n| n.lending && n.away_since.is_none()).map(|n| Self::counted_bytes(n, ram)).sum()
                },
                clusters_serving: serving.len() as u64,
                members_serving: serving.iter().map(|g| g.plan.members.len() as u64).sum(),
                model: primary(&inner.clusters).map(|g| g.model.id.clone()),
            }
        };
        self.history.sample(unix_now(), &g);
    }

    /// Save the link history when it changed (ESC-2). The hub's tick loop
    /// calls this; the file is written outside the lock.
    pub fn flush_links(&self) {
        let Some(path) = &self.cfg.links_file else { return };
        let json = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.links_dirty {
                return;
            }
            inner.links_dirty = false;
            crate::linkbook::encode(&inner.links, &inner.tried, &inner.relay_known, &inner.heads, Instant::now())
        };
        if !crate::linkbook::write(path, &json) {
            self.inner.lock().unwrap().links_dirty = true;
        }
    }

    /// In a stable, idle pool, try a machine never measured in place of a
    /// worker whose measured wait is over [`placement::SLOW_FLOOR_MS`]
    /// (ESC-2). The relative slow rule cannot judge a worker when it is the
    /// only one measured, which is the case after every restart for the
    /// spare machines. The trial machine takes the worker's share as it is
    /// (the copy keeps its size: every machine adds or stays out), must
    /// hold the model already, must be of the same trust group, and is not
    /// tried again for [`TRIAL_COOLDOWN`]. One trial at a time.
    fn maybe_trial(&self, inner: &mut Inner, candidates: &[Candidate], upgrade_allowed: bool, now: Instant) {
        if !upgrade_allowed || inner.frozen || inner.trial.is_some() || inner.clusters.iter().any(|g| !g.serving) {
            return;
        }
        let by_id: HashMap<&str, &Candidate> = candidates.iter().map(|c| (c.node_id.as_str(), c)).collect();
        let in_use: std::collections::HashSet<&str> =
            inner.clusters.iter().flat_map(|g| g.plan.members.iter().map(|m| m.node_id.as_str())).collect();
        let measured = |id: &str| by_id.get(id).and_then(|c| c.link.as_ref()).map(|l| l.ms_per_wait).filter(|w| *w > 0.0);
        let mut found = None;
        for (i, g) in inner.clusters.iter().enumerate() {
            let busy = inner.active.get(&g.id).copied().unwrap_or(0) > 0
                || g.stats.as_ref().is_some_and(|s| s.requests_active > 0);
            if busy {
                continue;
            }
            let Some((at, wait)) = g
                .plan
                .members
                .iter()
                .enumerate()
                .skip(1)
                .filter_map(|(k, m)| measured(&m.node_id).map(|w| (k, w)))
                .filter(|(_, w)| *w > placement::SLOW_FLOOR_MS)
                .max_by(|a, b| a.1.total_cmp(&b.1))
            else {
                continue;
            };
            let slow = &g.plan.members[at];
            let group = self.is_trusted(g.plan.head());
            let machine = candidates
                .iter()
                .filter(|c| !in_use.contains(c.node_id.as_str()) && !c.away && c.link.is_none())
                .filter(|c| self.is_trusted(&c.node_id) == group)
                .filter(|c| c.cached_models.iter().any(|m| *m == g.plan.model_id))
                .filter(|c| inner.tried.get(&c.node_id).is_none_or(|t| now.duration_since(*t) >= TRIAL_COOLDOWN))
                .filter(|c| {
                    let mut p = g.plan.clone();
                    p.members[at].node_id = c.node_id.clone();
                    placement::still_feasible(&p, candidates)
                })
                .max_by(|a, b| a.budget_bytes.cmp(&b.budget_bytes).then_with(|| b.node_id.cmp(&a.node_id)));
            if let Some(c) = machine {
                found = Some((i, at, c.node_id.clone(), slow.node_id.clone(), wait));
                break;
            }
        }
        let Some((i, at, machine, replaced, baseline_ms)) = found else { return };
        let before = inner.clusters[i].plan.clone();
        let mut plan = before.clone();
        plan.members[at].node_id = machine.clone();
        info!(
            replaced = %short(&replaced),
            machine = %short(&machine),
            wait_ms = baseline_ms,
            "Trying a machine never measured in place of a slow worker"
        );
        inner.tried.insert(machine.clone(), now);
        inner.links_dirty = true;
        let old = inner.clusters.remove(i);
        release(inner, old);
        let generation = inner.next_generation;
        self.start_generation(inner, plan, now);
        inner.trial = Some(Trial { generation, machine, replaced, baseline_ms, started: now, before });
    }

    /// Decide a running trial once its machine has been measured: keep it
    /// if it waits less than the worker it replaced, else bring the earlier
    /// layout back when its machines are still free. True when the pool
    /// changed.
    fn settle_trial(&self, inner: &mut Inner, now: Instant) -> bool {
        let Some(t) = inner.trial.clone() else { return false };
        if !inner.clusters.iter().any(|g| g.id == t.generation) {
            inner.trial = None;
            return false;
        }
        let Some((at, q)) = inner.links.get(&t.machine) else { return false };
        if *at < t.started {
            return false;
        }
        inner.trial = None;
        if q.ms_per_wait < t.baseline_ms {
            info!(machine = %short(&t.machine), wait_ms = q.ms_per_wait, before_ms = t.baseline_ms, "Trial kept: the copy is faster");
            return false;
        }
        info!(machine = %short(&t.machine), wait_ms = q.ms_per_wait, before_ms = t.baseline_ms, "Trial reverted: the copy was not faster");
        let others: std::collections::HashSet<&str> = inner
            .clusters
            .iter()
            .filter(|g| g.id != t.generation)
            .flat_map(|g| g.plan.members.iter().map(|m| m.node_id.as_str()))
            .collect();
        let free = t.before.members.iter().all(|m| {
            !others.contains(m.node_id.as_str()) && inner.nodes.get(&m.node_id).is_some_and(|n| n.away_since.is_none() && n.lending)
        });
        if !free {
            return false;
        }
        if let Some(i) = inner.clusters.iter().position(|g| g.id == t.generation) {
            let g = inner.clusters.remove(i);
            release(inner, g);
        }
        info!(worker = %short(&t.replaced), "Earlier layout back");
        self.start_generation(inner, t.before, now);
        true
    }

    /// Periodic housekeeping: cooldown expiry, stalled generations, upgrades.
    pub fn tick(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if inner.frozen {
            return;
        }
        let gone: Vec<String> = inner
            .nodes
            .iter()
            .filter(|(_, n)| n.away_since.is_some_and(|t| now.duration_since(t) > n.away_grace))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            inner.nodes.remove(&id);
            info!(node = %short(&id), "Pool node left; it did not come back in time");
        }
        let window = self.cfg.adopt_window;
        let expired: Vec<u64> =
            inner.adopting.iter().filter(|(_, a)| now.duration_since(a.since) >= window).map(|(g, _)| *g).collect();
        for generation in expired {
            warn!(generation, "Not every member of a live cluster came back; reforming it");
            abandon_adoption(&mut inner, generation);
        }
        inner.links.retain(|_, (at, _)| now.duration_since(*at) < LINK_MEMORY);
        // A bench that ends changes the candidates; reconcile notices (ESC-4).
        inner.benched_until.retain(|_, until| *until > now);

        let stalled: Vec<String> = inner
            .clusters
            .iter()
            .filter(|g| !g.serving && now.duration_since(g.last_progress) > self.cfg.stall_timeout)
            .flat_map(|g| {
                g.plan
                    .members
                    .iter()
                    .filter(|m| g.states.get(&m.node_id) != Some(&EngineState::Ready))
                    .map(|m| m.node_id.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        for id in stalled {
            warn!(node = %short(&id), "Generation stalled on this node; benching it");
            strike(&mut inner, &id, now, "stalled a copy");
            inner.benched_until.insert(id, now + self.cfg.failure_cooldown);
        }
        self.reconcile(&mut inner, now);
        // Lending time for the daily rows (pool-trust-and-balance A1): the
        // machines connected and lending since the last tick. A gap longer
        // than a minute (the hub was stopped) is not counted.
        let lending: Vec<String> =
            inner.nodes.iter().filter(|(_, n)| n.lending && n.paused.is_none() && n.away_since.is_none()).map(|(id, _)| id.clone()).collect();
        drop(inner);
        let secs = {
            let mut at = self.uptime_at.lock().unwrap();
            let secs = at.map_or(0, |t| now.duration_since(t).as_secs());
            *at = match *at {
                // Advance by whole seconds so the fractions add up.
                Some(t) if secs <= 60 => Some(t + Duration::from_secs(secs)),
                _ => Some(now),
            };
            secs
        };
        if secs <= 60 {
            self.ledger.online(&lending, secs, unix_now());
        }

        let wall = unix_now();
        self.replay.lock().unwrap().retain(|_, expires| *expires > wall);
    }

    /// Where a registered node should send its owner's request.
    pub fn route(&self, node_id: &str) -> Result<Route, RouteError> {
        self.route_with(node_id, false)
    }

    /// [`Self::route`]; with `trusted_only`, only a copy made entirely of
    /// trusted machines (pool-trust-and-balance B2, `"privacy": "trusted"`).
    pub fn route_with(&self, node_id: &str, trusted_only: bool) -> Result<Route, RouteError> {
        let inner = self.inner.lock().unwrap();
        if !inner.nodes.contains_key(node_id) {
            return Err(RouteError::UnknownNode);
        }
        // The serving cluster with the most free slots now, by the live
        // count of requests on it (ESC-6): a head's own report is up to 5 s
        // old, and every node asking in that window went to one cluster.
        // The strongest model first among equals.
        let g = inner
            .clusters
            .iter()
            .filter(|g| g.serving && !g.draining && inner.nodes.contains_key(g.plan.head()))
            .filter(|g| !trusted_only || self.all_trusted(g))
            .min_by(|a, b| {
                let (la, lb) = (live_load(a, &inner.active), live_load(b, &inner.active));
                la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal).then(b.model.rank.cmp(&a.model.rank))
            })
            .ok_or(RouteError::NotServing)?;
        let speaks = |id: &str| inner.nodes.get(id).is_some_and(|n| n.hello.e2e);
        Ok(Route {
            generation: g.id,
            model_id: g.model.id.clone(),
            model_name: g.model.name.clone(),
            head: g.plan.head().to_string(),
            context: g.model.context,
            e2e: speaks(node_id) && speaks(g.plan.head()),
        })
    }

    /// Authorize a link from `from` to `to` and tell `to` to accept it.
    /// Returns the stream id and a guard that holds the link's slot.
    pub fn open_link(
        self: &Arc<Self>,
        from: &str,
        to: &str,
        purpose: LinkPurpose,
        generation: u64,
    ) -> Result<(String, LinkGuard), LinkError> {
        self.open_link_with(from, to, purpose, generation, false)
    }

    /// [`PoolHub::open_link`] for a dialer that opens with a Noise handshake
    /// when `e2e` (POOL65). Both ends must have said they speak it, or the
    /// accepting side would hand the handshake to its engine.
    pub fn open_link_with(
        self: &Arc<Self>,
        from: &str,
        to: &str,
        purpose: LinkPurpose,
        generation: u64,
        e2e: bool,
    ) -> Result<(String, LinkGuard), LinkError> {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        let Inner { nodes, clusters, traffic, active, .. } = &mut *inner;
        if e2e && !(nodes.get(from).is_some_and(|n| n.hello.e2e) && nodes.get(to).is_some_and(|n| n.hello.e2e)) {
            return Err(LinkError::NotAllowed);
        }
        let opener_api_links = {
            let opener = nodes.get_mut(from).ok_or(LinkError::UnknownNode)?;
            if !opener.links.take(now, self.cfg.link_rate_per_sec, self.cfg.link_burst) {
                return Err(LinkError::RateLimited);
            }
            opener.api_links
        };
        let g = clusters.iter().find(|g| g.id == generation).ok_or(LinkError::NotAllowed)?;
        match purpose {
            LinkPurpose::Rpc => {
                if from != g.plan.head() || to == from || !g.plan.contains(to) {
                    return Err(LinkError::NotAllowed);
                }
            }
            LinkPurpose::Api => {
                if !g.serving {
                    return Err(LinkError::NotServing);
                }
                if to != g.plan.head() || to == from {
                    return Err(LinkError::NotAllowed);
                }
                if opener_api_links >= self.cfg.max_api_links_per_node {
                    return Err(LinkError::Busy);
                }
                // A member's request is batch work like any front-door one:
                // it leaves a slot for a Try it visitor, or a long job from a
                // node's local API can starve the public demo (POOL55).
                let keep_free = crate::front::BATCH_KEEPS_FREE.min(g.model.parallel.max(1) - 1);
                if free_slots(g, active) <= keep_free {
                    return Err(LinkError::Busy);
                }
            }
        }
        let stream = identity::random_nonce();
        let offer = ToNode::Link(LinkOffer { stream: stream.clone(), from: from.to_string(), purpose, generation, e2e });
        let target = nodes.get(to).ok_or(LinkError::TargetGone)?;
        let accepted = self.offer(target, &stream, to, offer)?;
        let mut slot = None;
        if purpose == LinkPurpose::Api {
            if let Some(n) = nodes.get_mut(from) {
                n.api_links += 1;
            }
            // A member's request takes an engine slot like a front-door one:
            // the front door sees it and waits instead of piling a third
            // request onto two slots (ESC-6).
            *active.entry(generation).or_insert(0) += 1;
            slot = Some(generation);
        }
        traffic.links_active += 1;
        Ok((stream, LinkGuard { hub: self.clone(), from: from.to_string(), purpose, slot, accepted: Some(accepted) }))
    }

    /// Register `stream` with the relay, then offer it to `target`: in that
    /// order, so the target can never accept a stream the relay does not
    /// know yet (INT-5).
    fn offer(
        &self,
        target: &NodeEntry,
        stream: &str,
        target_id: &str,
        offer: ToNode,
    ) -> Result<tokio::sync::oneshot::Receiver<axum::extract::ws::WebSocket>, LinkError> {
        let accepted = self.relay.expect(stream.to_string(), target_id.to_string());
        if target.tx.send(offer).is_err() {
            self.relay.forget(stream);
            return Err(LinkError::TargetGone);
        }
        Ok(accepted)
    }

    /// Open an API link from the hub itself to the current head, for the
    /// public try-it page. The head serves it like any member's link; the
    /// opener id is [`DEMO_OPENER`], which is never a node.
    /// Whether the operator trusts this node (SEC-1).
    pub fn is_trusted(&self, node_id: &str) -> bool {
        self.cfg.trusted.as_ref().is_none_or(|t| t.contains(&node_id.to_ascii_lowercase()))
    }

    /// Whether any cluster takes front-door requests now: whole, serving,
    /// and made only of trusted nodes.
    /// How the head of copy `generation` handled one request: `ok` when
    /// it answered, false when its engine failed it (5xx, nothing
    /// generated). After [`PoolConfig::failing_after`] failures in a row
    /// the copy stops taking requests and the same machines form again,
    /// as for a hung head: a head whose engine errors on every request
    /// otherwise keeps "serving" for good while its node pings.
    pub fn record_answer(&self, generation: u64, ok: bool) {
        let mut inner = self.inner.lock().unwrap();
        let Some(i) = inner.clusters.iter().position(|g| g.id == generation) else { return };
        let g = &mut inner.clusters[i];
        if ok {
            g.failed_answers = 0;
            return;
        }
        g.failed_answers += 1;
        if self.cfg.failing_after == 0 || !g.serving || g.failed_answers < self.cfg.failing_after {
            return;
        }
        warn!(generation, failed = g.failed_answers, "Head failed every recent request; reforming the cluster");
        let g = inner.clusters.remove(i);
        release(&mut inner, g);
        self.reconcile(&mut inner, Instant::now());
    }

    pub fn is_serving(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.clusters.iter().any(|g| routable(g, &inner.nodes) && self.all_trusted(g))
    }

    /// Whether the pool serves now or will by itself soon: a copy serves,
    /// a copy is forming, or no copy runs and at least two trusted machines
    /// lend enough to hold the model (the agent stays
    /// online whenever two machines can run the model; a call waits while
    /// the copy wakes). False only when the machines are not there.
    pub fn is_available(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        if inner.clusters.iter().any(|g| !g.draining && self.all_trusted(g)) {
            return true;
        }
        match self.waiting(&inner) {
            Some(w) => {
                let trusted = inner.nodes.iter().filter(|(id, n)| n.lending && n.away_since.is_none() && self.is_trusted(id)).count();
                trusted >= 2 && w.lent_bytes >= w.footprint_bytes
            }
            None => false,
        }
    }

    fn all_trusted(&self, g: &Generation) -> bool {
        g.plan.members.iter().all(|m| self.is_trusted(&m.node_id))
    }

    /// The hub is about to stop: the front door refuses new requests and
    /// finishes the ones it holds (audit INT-2).
    ///
    /// From here on the pool's layout is frozen: no replan, no release, no
    /// new assignment. Whatever runs keeps running for the next hub to
    /// adopt (INT-2 phase 3); requests already accepted finish on it.
    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::SeqCst);
        self.inner.lock().unwrap().frozen = true;
        info!("Hub stopping: placement frozen, engines left running for the next hub");
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    /// Front-door requests holding a slot now.
    pub fn front_in_flight(&self) -> u32 {
        self.inner.lock().unwrap().front_in_flight
    }

    /// Whether a cluster serves or is forming: requests already accepted
    /// keep waiting through a reform; new ones are refused only when this
    /// is false and nothing serves.
    pub fn has_clusters(&self) -> bool {
        !self.inner.lock().unwrap().clusters.is_empty()
    }

    /// A free front-door slot on a serving cluster (POOL29): the strongest
    /// model, then the cluster with the most free slots. A cluster takes as
    /// many front-door requests at once as its engine has slots.
    pub fn reserve_front_slot(self: &Arc<Self>) -> Option<FrontSlot> {
        self.reserve_front_slot_keeping(0)
    }

    /// A front-door slot that leaves `keep_free` slots of its cluster free
    /// (never all of a one-slot cluster): batch work keeps one slot open for
    /// the try-it page, which cannot cut a running answer (a
    /// try starts in seconds).
    pub fn reserve_front_slot_keeping(self: &Arc<Self>, keep_free: u32) -> Option<FrontSlot> {
        let mut inner = self.inner.lock().unwrap();
        let Inner { nodes, clusters, active, front_in_flight, .. } = &mut *inner;
        let g = clusters
            .iter()
            .filter(|g| routable(g, nodes))
            .filter(|g| g.plan.members.iter().all(|m| self.is_trusted(&m.node_id)))
            .filter(|g| free_slots(g, active) > keep_free.min(g.model.parallel.max(1) - 1))
            .max_by(|a, b| {
                a.model.rank.cmp(&b.model.rank).then(free_slots(a, active).cmp(&free_slots(b, active))).then(b.id.cmp(&a.id))
            })?;
        let (generation, head) = (g.id, g.plan.head().to_string());
        *active.entry(generation).or_insert(0) += 1;
        *front_in_flight += 1;
        Some(FrontSlot { hub: self.clone(), generation, head })
    }

    /// A front-door slot on one given cluster (tests).
    #[cfg(test)]
    fn reserve_front_slot_on(self: &Arc<Self>, generation: u64) -> FrontSlot {
        let mut inner = self.inner.lock().unwrap();
        let head = inner.clusters.iter().find(|g| g.id == generation).map(|g| g.plan.head().to_string()).unwrap();
        *inner.active.entry(generation).or_insert(0) += 1;
        inner.front_in_flight += 1;
        FrontSlot { hub: self.clone(), generation, head }
    }

    /// Open an API link from the hub to the head of `generation`.
    pub fn open_front_link(self: &Arc<Self>, generation: u64) -> Result<(String, String, LinkGuard), LinkError> {
        let mut inner = self.inner.lock().unwrap();
        let Inner { nodes, clusters, traffic, .. } = &mut *inner;
        let g = clusters.iter().find(|g| g.id == generation && g.serving).ok_or(LinkError::NotServing)?;
        let head = g.plan.head().to_string();
        let stream = identity::random_nonce();
        let offer = ToNode::Link(LinkOffer {
            stream: stream.clone(),
            from: FRONT_OPENER.to_string(),
            purpose: LinkPurpose::Api,
            generation,
            // The hub is the caller here and must read the request.
            e2e: false,
        });
        let accepted = self.offer(nodes.get(&head).ok_or(LinkError::TargetGone)?, &stream, &head, offer)?;
        traffic.links_active += 1;
        // The front door's slot is its FrontSlot; the link holds none.
        let guard = LinkGuard {
            hub: self.clone(),
            from: FRONT_OPENER.to_string(),
            purpose: LinkPurpose::Api,
            slot: None,
            accepted: Some(accepted),
        };
        Ok((stream, head, guard))
    }

    /// What the try-it page shows about the cluster that served it: summed,
    /// never per machine.
    fn describe_cluster(&self, g: &Generation, nodes: &HashMap<String, NodeEntry>) -> DemoCluster {
        let members: Vec<&NodeEntry> = g.plan.members.iter().filter_map(|m| nodes.get(&m.node_id)).collect();
        let mut accelerators: Vec<&'static str> = members
            .iter()
            .map(|n| accelerator_label(&n.hello.host.accelerator))
            .collect();
        accelerators.sort_unstable();
        accelerators.dedup();
        DemoCluster {
            generation: g.id,
            head: short(g.plan.head()).to_string(),
            model_id: g.model.id.clone(),
            model_name: g.model.name.clone(),
            params_total_b: g.model.params_total_b,
            params_active_b: g.model.params_active_b,
            context: g.model.context,
            machines: g.plan.members.len(),
            weights_bytes: g.model.weights_bytes(),
            footprint_bytes: g.model.footprint_bytes(),
            lent_bytes: { let ram = self.ram_counts_in(nodes); members.iter().map(|n| Self::counted_bytes(n, ram)).sum() },
            ram_bytes: members.iter().map(|n| n.hello.host.total_ram_bytes).sum(),
            accelerators,
        }
    }

    /// [`Self::describe_cluster`] for a cluster serving now.
    pub fn demo_cluster(&self, generation: u64) -> Option<DemoCluster> {
        let inner = self.inner.lock().unwrap();
        let g = inner.clusters.iter().find(|g| g.id == generation)?;
        Some(self.describe_cluster(g, &inner.nodes))
    }

    /// Whether any cluster of trusted machines is serving now.
    pub fn demo_serving(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.clusters.iter().any(|g| routable(g, &inner.nodes) && self.all_trusted(g))
    }

    pub fn open_demo_link(self: &Arc<Self>) -> Result<(String, String, LinkGuard, DemoCluster), LinkError> {
        let mut inner = self.inner.lock().unwrap();
        let Inner { nodes, clusters, traffic, active, .. } = &mut *inner;
        let serving = clusters.iter().any(|g| routable(g, nodes) && self.all_trusted(g));
        // The strongest model, then the least loaded cluster that runs it,
        // among those with a slot free now: the demo never queues behind
        // or ahead of the front door (ESC-6).
        let g = clusters
            .iter()
            .filter(|g| routable(g, nodes) && self.all_trusted(g) && free_slots(g, active) > 0)
            .min_by(|a, b| {
                let (la, lb) = (live_load(a, active), live_load(b, active));
                b.model.rank.cmp(&a.model.rank).then(la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal))
            })
            .ok_or(if serving { LinkError::Busy } else { LinkError::NotServing })?;
        let head = g.plan.head().to_string();
        let cluster = self.describe_cluster(g, nodes);
        let stream = identity::random_nonce();
        let offer = ToNode::Link(LinkOffer {
            stream: stream.clone(),
            from: DEMO_OPENER.to_string(),
            purpose: LinkPurpose::Api,
            generation: g.id,
            e2e: false,
        });
        let generation = g.id;
        let accepted = self.offer(nodes.get(&head).ok_or(LinkError::TargetGone)?, &stream, &head, offer)?;
        traffic.links_active += 1;
        *active.entry(generation).or_insert(0) += 1;
        let guard = LinkGuard {
            hub: self.clone(),
            from: DEMO_OPENER.to_string(),
            purpose: LinkPurpose::Api,
            slot: Some(generation),
            accepted: Some(accepted),
        };
        Ok((stream, head, guard, cluster))
    }

    /// Whether `node_id` has a live session.
    pub fn is_online(&self, node_id: &str) -> bool {
        self.inner.lock().unwrap().nodes.contains_key(node_id)
    }

    /// Whether the iroh endpoint `id` (hex) belongs to a node connected now.
    /// Our relay asks this for every endpoint that connects (POOL27), so it
    /// carries pool traffic and nothing else.
    pub fn relay_allowed(&self, id: &str) -> bool {
        let id = id.trim().to_ascii_lowercase();
        if id.is_empty() {
            return false;
        }
        let inner = self.inner.lock().unwrap();
        inner.relay_open_until.is_some_and(|t| Instant::now() < t)
            || inner.nodes.values().any(|n| n.p2p_id.as_deref() == Some(id.as_str()))
            || inner.relay_guests.get(&id).is_some_and(|until| *until > Instant::now())
    }

    /// A node that is in the pool now invites `endpoint_id` onto our relay
    /// for `ttl` (capped at 6 h; at most 16 guests at once).
    pub fn add_relay_guest(&self, by_node: &str, endpoint_id: &str, ttl: Duration) -> Result<(), String> {
        let id = endpoint_id.trim().to_ascii_lowercase();
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("endpoint_id must be 64 hex characters".into());
        }
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        if !inner.nodes.contains_key(by_node) {
            return Err("only a node in the pool can invite".into());
        }
        inner.relay_guests.retain(|_, until| *until > now);
        if inner.relay_guests.len() >= 16 && !inner.relay_guests.contains_key(&id) {
            return Err("too many relay guests".into());
        }
        let ttl = ttl.min(Duration::from_secs(6 * 3600));
        inner.relay_guests.insert(id.clone(), now + ttl);
        info!(by = %short(by_node), guest = %short(&id), ttl_secs = ttl.as_secs(), "Relay guest invited");
        Ok(())
    }

    pub fn status(&self) -> PoolStatus {
        let inner = self.inner.lock().unwrap();
        let lending: Vec<&NodeEntry> = inner.nodes.values().filter(|n| n.lending).collect();
        let g = primary(&inner.clusters);
        PoolStatus {
            state: pool_state(&inner.clusters),
            generation: g.map(|g| g.id),
            model_id: g.map(|g| g.model.id.clone()),
            model_name: g.map(|g| g.model.name.clone()),
            members: inner.clusters.iter().map(|g| g.plan.members.len()).sum(),
            nodes_online: inner.nodes.len(),
            nodes_lending: lending.len(),
            lent_bytes: { let ram = self.ram_counts(&*inner); lending.iter().map(|n| Self::counted_bytes(n, ram)).sum() },
            clusters: inner.clusters.len(),
            waiting: self.waiting(&inner),
        }
    }

    /// The model the pool would form and what is lent toward it, while no
    /// copy is running.
    fn waiting(&self, inner: &Inner) -> Option<Waiting> {
        if !inner.clusters.is_empty() {
            return None;
        }
        let p = &self.cfg.policy;
        let model = match &p.fixed_model {
            Some(id) => self.catalog.get(id),
            None => self.catalog.ranked().last(),
        }?;
        let lending: Vec<&NodeEntry> = inner.nodes.values().filter(|n| n.lending).collect();
        Some(Waiting {
            model_id: model.id.clone(),
            model_name: model.name.clone(),
            footprint_bytes: model.footprint_bytes(),
            min_members: p.floor(),
            lent_bytes: { let ram = self.ram_counts(&*inner); lending.iter().map(|n| Self::counted_bytes(n, ram)).sum() },
            nodes_lending: lending.len(),
        })
    }

    /// What `/metrics` shows (POOL38). `queue_length` is the front door's.
    pub fn metrics(&self, queue_length: usize) -> crate::metrics::Snapshot {
        let now = Instant::now();
        let inner = self.inner.lock().unwrap();
        let candidates = self.adoption_candidates_all(&inner);
        let clusters = inner
            .clusters
            .iter()
            .map(|g| crate::metrics::ClusterMetrics {
                generation: g.id,
                model: g.model.id.clone(),
                state: if g.draining {
                    "draining"
                } else if g.serving {
                    "serving"
                } else {
                    "forming"
                },
                members: g.plan.members.len(),
                slots: g.model.parallel.max(1),
                active: inner.active.get(&g.id).copied().unwrap_or(0),
                tokens_per_second: g.stats.as_ref().map_or(0.0, |s| s.predicted_tps),
                estimated_tps: placement::estimated_tps(&g.plan, &candidates),
                links: g
                    .stats
                    .as_ref()
                    .map(|s| {
                        s.links
                            .iter()
                            .map(|l| {
                                let per = if l.waits > 0 { l.wait_ms as f64 / l.waits as f64 } else { 0.0 };
                                (short(&l.node_id).to_string(), l.path.clone(), per, l.rtt_ms)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        let t = &inner.traffic;
        crate::metrics::Snapshot {
            queue_length,
            front_in_flight: inner.front_in_flight,
            nodes_online: inner.nodes.values().filter(|n| n.away_since.is_none()).count(),
            nodes_lending: inner.nodes.values().filter(|n| n.lending).count(),
            nodes_away: inner.nodes.values().filter(|n| n.away_since.is_some()).count(),
            nodes_benched: inner.benched_until.values().filter(|t| **t > now).count(),
            nodes_memory_paused: inner.nodes.values().filter(|n| n.paused == Some(hyverk_pool::protocol::PAUSE_MEMORY)).count(),
            clusters,
            requests_total: t.requests_total,
            tokens_total: t.tokens_total,
            prompt_tokens_total: t.prompt_tokens_total,
            relay_bytes_total: self.relay_bytes.load(Ordering::Relaxed),
            replans_total: self.replans.load(Ordering::Relaxed),
            tokens_per_second: t.tokens_per_sec,
        }
    }

    /// Every node as placement reads it, links included (metrics).
    fn adoption_candidates_all(&self, inner: &Inner) -> Vec<Candidate> {
        let sites = effective_sites(inner);
        inner
            .nodes
            .values()
            .map(|n| Candidate {
                node_id: n.hello.node_id.clone(),
                budget_bytes: n.lent_bytes(),
                accel_bytes: n.budget_bytes,
                link: inner.links.get(&n.hello.node_id).map(|(_, q)| q.clone()),
                site: sites.get(n.hello.node_id.as_str()).cloned(),
                head_ms: head_ms_of(&inner.heads, &n.hello.node_id),
                ..Candidate::default()
            })
            .collect()
    }

    /// A node's last minute report (POOL73) and its age in seconds.
    /// `public` leaves out the engine log, which only the admin view shows.
    pub fn telemetry_of(&self, node_id: &str, public: bool) -> Option<(hyverk_pool::protocol::Telemetry, u64)> {
        let inner = self.inner.lock().unwrap();
        let n = inner.nodes.get(node_id)?;
        let (t, at) = n.telemetry.clone()?;
        let mut t = t;
        if public {
            t.engine_log.clear();
        }
        Some((t, Instant::now().duration_since(at).as_secs()))
    }

    /// Every node with everything it reports, for the operator (POOL73).
    pub fn admin_nodes(&self) -> serde_json::Value {
        let stats = self.stats();
        let nodes: Vec<serde_json::Value> = {
            let inner = self.inner.lock().unwrap();
            stats
                .nodes
                .iter()
                .map(|v| {
                    let full = inner.nodes.keys().find(|k| short(k) == v.id).cloned();
                    let t = full.as_ref().and_then(|k| inner.nodes.get(k)).and_then(|n| n.telemetry.clone());
                    let staged = full.as_ref().and_then(|k| inner.staged.get(k)).map(|(m, d, t)| serde_json::json!({"model": m, "done_bytes": d, "total_bytes": t}));
                    let staged_done: Vec<String> = full.as_ref().and_then(|k| inner.staged_done.get(k)).map(|d| d.iter().cloned().collect()).unwrap_or_default();
                    let cached = full.as_ref().and_then(|k| inner.nodes.get(k)).map(|n| n.hello.cached_models.clone());
                    serde_json::json!({
                        "node": v,
                        "node_id": full,
                        "staged": staged,
                        "staged_done": staged_done,
                        "cached_models": cached,
                        "telemetry": t.as_ref().map(|(t, _)| t),
                        "telemetry_secs_ago": t.map(|(_, at)| Instant::now().duration_since(at).as_secs()),
                    })
                })
                .collect()
        };
        serde_json::json!({ "nodes": nodes, "clusters": stats.clusters })
    }

    /// Every connected machine with its full id, for the contributors view
    /// (POOL77). No host name: the public alias is made from the id.
    pub fn machines(&self) -> Vec<crate::profiles::Machine> {
        let inner = self.inner.lock().unwrap();
        let ram = self.ram_counts(&*inner);
        inner
            .nodes
            .values()
            .map(|n| {
                let id = &n.hello.node_id;
                let member = inner
                    .clusters
                    .iter()
                    .find_map(|g| g.plan.members.iter().position(|m| &m.node_id == id).map(|i| (g, i)));
                crate::profiles::Machine {
                    id: id.clone(),
                    os: n.hello.os.clone(),
                    hardware: n
                        .hello
                        .caps
                        .clone()
                        .and_then(|c| c.sanitized().gpu)
                        .unwrap_or_else(|| accelerator_label(&n.hello.host.accelerator).to_string()),
                    lending: n.lending,
                    role: member.map(|(_, i)| if i == 0 { "head" } else { "worker" }),
                    serving: member.is_some_and(|(g, _)| g.serving),
                    lent_bytes: Self::counted_bytes(n, ram),
                }
            })
            .collect()
    }

    pub fn stats(&self) -> PoolStats {
        let now = Instant::now();
        let inner = self.inner.lock().unwrap();
        let g = primary(&inner.clusters);
        let t = &inner.traffic;
        // One pass over the clusters, not one per node (audit ESC-5).
        let index: HashMap<&str, (&Generation, usize)> = inner
            .clusters
            .iter()
            .flat_map(|g| g.plan.members.iter().enumerate().map(move |(i, m)| (m.node_id.as_str(), (g, i))))
            .collect();
        let sites = effective_sites(&inner);
        let nets = network_labels(inner.nodes.values().map(|n| (n.hello.node_id.as_str(), sites.get(n.hello.node_id.as_str()).cloned())));
        let mut nodes: Vec<NodeInfo> = inner
            .nodes
            .values()
            .map(|n| {
                let id = &n.hello.node_id;
                let member = index.get(id.as_str()).copied();
                NodeInfo {
                    id: short(id).to_string(),
                    // A node's name is often its host name, which can
                    // identify its owner: the public feed only ever shows
                    // an alias made from the public key (ESC-5, monitor
                    // redesign 2026-11-25). The real name stays in the
                    // hub's logs and the authenticated /metrics.
                    name: public_alias(id),
                    os: n.hello.os.clone(),
                    accelerator: accelerator_label(&n.hello.host.accelerator),
                    ram_bytes: n.hello.host.total_ram_bytes,
                    budget_bytes: n.budget_bytes,
                    // What placement counts: no RAM when layers stay off it.
                    ram_budget_bytes: if self.ram_counts(&*inner) { n.ram_budget_bytes.unwrap_or(0) } else { 0 },
                    lending: n.lending,
                    paused: n.paused,
                    cluster: member.map(|(g, _)| g.id),
                    role: member.map(|(_, i)| if i == 0 { "head" } else { "worker" }),
                    share_bytes: member.map(|(g, i)| g.plan.members[i].share_bytes),
                    share_ram_bytes: member.map(|(g, i)| g.plan.members[i].ram_bytes).filter(|b| *b > 0),
                    link: member.and_then(|(g, _)| {
                        let l = g.stats.as_ref()?.links.iter().find(|l| &l.node_id == id)?;
                        Some(LinkInfo {
                            path: l.path.clone(),
                            net: l.net.clone(),
                            rtt_ms: l.rtt_ms,
                            waits: l.waits,
                            wait_ms: l.wait_ms,
                            ms_per_wait: if l.waits > 0 { l.wait_ms as f64 / l.waits as f64 } else { 0.0 },
                        })
                    }),
                    engine: member.and_then(|(g, _)| g.states.get(id)).map(engine_label),
                    vram_bytes: match n.hello.host.accelerator {
                        Accelerator::Cuda { vram_bytes } => Some(vram_bytes),
                        _ => None,
                    },
                    caps: n.hello.caps.clone().map(|c| c.sanitized()),
                    credits: {
                        let c = self.ledger.node(id);
                        let b = self.ledger.balance(id);
                        (c.tokens_served > 0 || c.credits > 0.0 || b.granted > 0 || b.spent > 0).then(|| NodeCreditInfo {
                            earned: b.earned,
                            granted: b.granted,
                            spent: b.spent,
                            balance: b.balance,
                            tokens_served: c.tokens_served,
                            tokens_as_head: c.tokens_as_head,
                        })
                    },
                    download: member.and_then(|(g, _)| match g.states.get(id) {
                        Some(EngineState::Downloading { done_bytes, total_bytes }) => {
                            let bps = n.dl_rate.map_or(0.0, |r| r.2);
                            Some(DownloadInfo {
                                done_bytes: *done_bytes,
                                total_bytes: *total_bytes,
                                bytes_per_sec: bps as u64,
                                eta_secs: (bps > 0.0).then(|| (total_bytes.saturating_sub(*done_bytes) as f64 / bps) as u64),
                            })
                        }
                        _ => None,
                    }),
                    online_secs: now.duration_since(n.joined).as_secs(),
                    network: nets.get(n.hello.node_id.as_str()).cloned(),
                    head_ms: head_ms_of(&inner.heads, &n.hello.node_id).into_iter().map(|(m, ms)| (m, ms.round() as u64)).collect(),
                    version: n.hello.version.clone(),
                    disk_short: n.disk_short.clone(),
                    disk: n.disk.clone(),
                    update: n.update_check.as_ref().map(|(c, at)| UpdateInfo {
                        mode: c.mode.clone(),
                        latest: c.latest.clone(),
                        checked_secs_ago: now.duration_since(*at).as_secs(),
                        state: c.state.chars().take(120).collect(),
                    }),
                    why: if member.is_some() {
                        None
                    } else {
                        outside_reason(
                            &NodeEntryView { lending: n.lending, paused: n.paused.is_some(), disk_short: n.disk_short.is_some() },
                            inner.clusters.iter().any(|g| g.serving),
                            inner.nodes.values().filter(|x| x.lending).count(),
                            struck_out_left(&inner.strikes, id, now),
                        )
                        .map(|why| match inner.staged.get(id) {
                            // POOL59: what it downloads ahead, for a failover.
                            _ if inner.staged_done.get(id).is_some_and(|d| !d.is_empty()) => {
                                let mut d: Vec<&String> = inner.staged_done.get(id).into_iter().flatten().collect();
                                d.sort();
                                format!("{why}; failover model {} ready", d.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", "))
                            }
                            Some((m, done, total)) if *total > 0 && done >= total => format!("{why}; failover model {m} ready"),
                            Some((m, done, total)) if *total > 0 => format!("{why}; staging {m} for a failover, {}%", done * 100 / total),
                            Some((m, _, _)) => format!("{why}; staging {m} for a failover"),
                            None => why,
                        })
                    },
                }
            })
            .collect();
        nodes.sort_by(|a, b| {
            a.cluster
                .is_none()
                .cmp(&b.cluster.is_none())
                .then(a.cluster.cmp(&b.cluster))
                .then(b.role.cmp(&a.role))
                .then(b.budget_bytes.cmp(&a.budget_bytes))
        });
        // The feed goes to every viewer every 2 s: members first, then the
        // largest lenders, and aggregates for the rest (ESC-5).
        let nodes_total = nodes.len();
        nodes.truncate(PUBLIC_NODES);
        let clusters: Vec<ClusterInfo> = inner
            .clusters
            .iter()
            .map(|g| {
                let members: Vec<&NodeEntry> = g.plan.members.iter().filter_map(|m| inner.nodes.get(&m.node_id)).collect();
                let single = g.stats.as_ref().map_or(0.0, |s| s.predicted_tps);
                ClusterInfo {
                    generation: g.id,
                    state: if g.serving { PoolState::Serving } else { PoolState::Forming },
                    model_id: g.model.id.clone(),
                    model_name: g.model.name.clone(),
                    head: short(g.plan.head()).to_string(),
                    machines: g.plan.members.len(),
                    lent_bytes: { let ram = self.ram_counts(&*inner); members.iter().map(|n| Self::counted_bytes(n, ram)).sum() },
                    footprint_bytes: g.model.footprint_bytes(),
                    requests_active: g.stats.as_ref().map_or(0, |s| s.requests_active),
                    slots: g.model.parallel,
                    single_stream_tps: single,
                    capacity_tps: single * g.model.parallel as f64,
                    tokens_per_sec: inner.traffic.cluster_tps.get(&g.id).copied().unwrap_or(0.0),
                    rpc_through_hub: g.stats.as_ref().map_or(0, |s| s.links.iter().filter(|l| l.path == "hub").count()),
                    local_network: {
                        let mut it = g.plan.members.iter().map(|m| nets.get(m.node_id.as_str()));
                        let first = it.next().flatten().cloned();
                        first.filter(|f| it.all(|x| x == Some(f)))
                    },
                }
            })
            .collect();
        let lending: Vec<&NodeEntry> = inner.nodes.values().filter(|n| n.lending).collect();
        let single = g.and_then(|g| g.stats.as_ref()).map_or(0.0, |s| s.predicted_tps);
        PoolStats {
            session_ends: inner.session_ends.clone(),
            state: pool_state(&inner.clusters),
            generation: g.map(|g| g.id),
            model: g.map(|g| ModelInfo {
                id: g.model.id.clone(),
                name: g.model.name.clone(),
                license: g.model.license.clone(),
                params_total_b: g.model.params_total_b,
                params_active_b: g.model.params_active_b,
                context: g.model.context,
                parallel: g.model.parallel,
                footprint_bytes: g.model.footprint_bytes(),
            }),
            nodes_online: inner.nodes.len(),
            nodes_lending: lending.len(),
            lent_bytes: { let ram = self.ram_counts(&*inner); lending.iter().map(|n| Self::counted_bytes(n, ram)).sum() },
            members: inner.clusters.iter().map(|g| g.plan.members.len()).sum(),
            nodes,
            nodes_total,
            traffic: TrafficInfo {
                requests_active: clusters.iter().map(|c| c.requests_active).sum(),
                requests_per_min: t.requests_per_min,
                tokens_per_sec: t.tokens_per_sec,
                prompt_tokens_per_sec: t.prompt_tokens_per_sec,
                single_stream_tps: single,
                capacity_tps: clusters.iter().map(|c| c.capacity_tps).sum(),
                requests_total: t.requests_total,
                tokens_total: t.tokens_total,
                prompt_tokens_total: t.prompt_tokens_total,
                links_active: t.links_active,
                relay_bytes: self.relay_bytes.load(Ordering::Relaxed),
            },
            clusters,
            waiting: self.waiting(&inner),
            history: t.history.iter().copied().collect(),
            hub: HubInfo {
                version: env!("CARGO_PKG_VERSION"),
                protocol: PROTOCOL_VERSION,
                uptime_secs: now.duration_since(self.started).as_secs(),
            },
        }
    }

    /// Record a signed-request nonce. False when it was already used inside
    /// the replay window, or when the cache is full of live entries: it
    /// holds at most [`MAX_REPLAY`] (audit ESC-7), and only nodes with a
    /// session reach it (see [`PoolHub::is_known`]).
    pub fn remember_nonce(&self, node_id: &str, nonce: &str) -> bool {
        let key = format!("{node_id}:{nonce}");
        let now = unix_now();
        let expires = now + 2 * MAX_SKEW_SECS;
        let mut replay = self.replay.lock().unwrap();
        if replay.contains_key(&key) {
            return false;
        }
        if replay.len() >= MAX_REPLAY {
            replay.retain(|_, e| *e > now);
            if replay.len() >= MAX_REPLAY {
                warn!(entries = replay.len(), "Replay cache full; refusing signed requests until it drains");
                return false;
            }
        }
        replay.insert(key, expires);
        true
    }

    /// Whether `node_id` has a session or is on its reconnect grace: the
    /// only signers whose requests the hub looks at (ESC-7).
    pub fn is_known(&self, node_id: &str) -> bool {
        self.inner.lock().unwrap().nodes.contains_key(node_id)
    }

    /// A node reports the engine it still runs from a cluster of an earlier
    /// hub (INT-2 phase 3). Once every member named by the head has
    /// reported, the cluster is adopted as it runs, if the reports agree;
    /// otherwise every reporter is released and placement starts afresh.
    fn report_running(&self, inner: &mut Inner, node_id: &str, r: hyverk_pool::protocol::Running, now: Instant) {
        let generation = r.assignment.generation;
        // Ids of this hub's own life that are not running were released
        // here; an engine that still holds one missed its release.
        let known = inner.clusters.iter().any(|g| g.id == generation);
        let member = inner.clusters.iter().any(|g| g.plan.contains(node_id));
        if known || member {
            return;
        }
        if generation >= inner.first_generation {
            if inner.frozen {
                return;
            }
            if let Some(n) = inner.nodes.get(node_id) {
                let _ = n.tx.send(ToNode::Release { generation });
            }
            return;
        }
        // A node reports one engine at a time: drop it from any other.
        let elsewhere: Vec<u64> = inner
            .adopting
            .iter()
            .filter(|(g, a)| **g != generation && a.reports.contains_key(node_id))
            .map(|(g, _)| *g)
            .collect();
        for g in elsewhere {
            abandon_adoption(inner, g);
        }
        inner
            .adopting
            .entry(generation)
            .or_insert_with(|| Adoption { since: now, reports: HashMap::new() })
            .reports
            .insert(node_id.to_string(), r);
        let a = &inner.adopting[&generation];
        let Some(plan) = adoptable(a, &self.catalog) else { return };
        let plan = match plan {
            Ok(p) => p,
            Err(why) => {
                warn!(generation, %why, "Members of a live cluster disagree; reforming it");
                abandon_adoption(inner, generation);
                return;
            }
        };
        let trusted: Vec<bool> = plan.members.iter().map(|m| self.is_trusted(&m.node_id)).collect();
        let fits = plan.members.iter().all(|m| {
            inner.nodes.get(&m.node_id).is_some_and(|n| {
                n.lending
                    && n.hello.host.accelerator != Accelerator::None
                    && !inner.benched_until.get(&m.node_id).is_some_and(|t| *t > now)
            })
        }) && placement::still_feasible(&plan, &self.adoption_candidates(inner, &plan));
        if trusted.iter().any(|t| *t != trusted[0]) || !fits {
            warn!(generation, "A live cluster no longer fits its members or mixes trust; reforming it");
            abandon_adoption(inner, generation);
            return;
        }
        let a = inner.adopting.remove(&generation).expect("checked above");
        let model = self.catalog.get(&plan.model_id).cloned().expect("checked in adoptable");
        for (id, r) in &a.reports {
            if let Some(n) = inner.nodes.get(id) {
                // The same assignment back: the node keeps its engine and
                // reports its state.
                let _ = n.tx.send(ToNode::Assign(r.assignment.clone()));
            }
        }
        info!(generation, model = %model.id, members = plan.members.len(), head = %short(plan.head()), "Adopted a live cluster after a restart");
        inner.next_generation = inner.next_generation.max(generation + 1);
        inner.clusters.push(Generation {
            id: generation,
            states: plan.members.iter().map(|m| (m.node_id.clone(), EngineState::Ready)).collect(),
            plan,
            model,
            head_sent: true,
            serving: true,
            served: true,
            last_progress: now,
            stats: None,
            activity: 0,
            idle_since: None,
            failed_answers: 0,
            hub_path_logged: false,
            draining: false,
        });
        inner.clusters.sort_by(|a, b| b.model.rank.cmp(&a.model.rank).then(a.id.cmp(&b.id)));
    }

    /// What the members of `plan` lend now, as placement reads it.
    fn adoption_candidates(&self, inner: &Inner, plan: &Plan) -> Vec<Candidate> {
        let sites = effective_sites(inner);
        plan.members
            .iter()
            .filter_map(|m| inner.nodes.get(&m.node_id))
            .map(|n| Candidate {
                node_id: n.hello.node_id.clone(),
                budget_bytes: n.budget_bytes + n.ram_budget_bytes.unwrap_or(0),
                accel_bytes: n.budget_bytes,
                // What it staged and finished counts as on its disk.
                cached_models: {
                    let mut c = n.hello.cached_models.clone();
                    for m in inner.staged_done.get(&n.hello.node_id).into_iter().flatten() {
                        if !c.contains(m) {
                            c.push(m.clone());
                        }
                    }
                    c
                },
                away: false,
                link: None,
                free_ram_bytes: None,
                // An adopted copy already runs: no head is being chosen.
                share_only_head: None,
                preferred_head: false,
                site: sites.get(n.hello.node_id.as_str()).cloned(),
                head_ms: head_ms_of(&inner.heads, &n.hello.node_id),
            })
            .collect()
    }

    /// Whether placement counts the RAM nodes lend next to their GPU: the
    /// hub allows it and every lending node with an accelerator reports it
    /// (the rule in [`Self::reconcile`], POOL28). What the public feed and
    /// the history call "lent" follows it, so they never show memory
    /// placement leaves out.
    fn ram_counts(&self, inner: &Inner) -> bool {
        self.ram_counts_in(&inner.nodes)
    }

    fn ram_counts_in(&self, nodes: &HashMap<String, NodeEntry>) -> bool {
        self.cfg.use_ram
            && nodes
                .values()
                .filter(|n| n.lending && n.hello.host.accelerator != Accelerator::None)
                .all(|n| n.ram_budget_bytes.is_some())
    }

    /// Memory of `n` that placement can use: its GPU budget, plus its RAM
    /// when RAM counts.
    fn counted_bytes(n: &NodeEntry, ram: bool) -> u64 {
        n.budget_bytes + if ram { n.ram_budget_bytes.unwrap_or(0) } else { 0 }
    }

    fn reconcile(&self, inner: &mut Inner, now: Instant) {
        if inner.frozen {
            return;
        }
        // Just started: the members of a serving copy are still coming
        // back to report it; a plan made now would be made without them.
        if now < inner.boot_until {
            return;
        }
        self.replans.fetch_add(1, Ordering::Relaxed);
        let eligible: Vec<&NodeEntry> = inner
            .nodes
            .values()
            .filter(|n| n.lending && n.hello.host.accelerator != Accelerator::None)
            .filter(|n| !inner.benched_until.get(&n.hello.node_id).is_some_and(|t| *t > now))
            .filter(|n| !inner.adopting.values().any(|a| a.reports.contains_key(&n.hello.node_id)))
            .collect();
        // RAM shares need a head that numbers two-device workers right, and
        // any lending node may become head: RAM counts only once every one
        // of them understands it (POOL28).
        let two_devices = eligible.iter().all(|n| n.ram_budget_bytes.is_some());
        let two_devices = two_devices && self.cfg.use_ram;
        // Slack (FILL_PCT) is for memory the owner's own work shares: an
        // Apple machine's unified memory. A discrete GPU's VRAM is lent
        // whole (2026-11-26: the PC up to its real VRAM).
        let fill = |n: &NodeEntry, b: u64| {
            if n.hello.host.accelerator == Accelerator::AppleUnified {
                (b as u128 * self.cfg.fill_pct as u128 / 100) as u64
            } else {
                b
            }
        };
        let sites = effective_sites(inner);
        let candidates: Vec<Candidate> = eligible
            .iter()
            .map(|n| Candidate {
                node_id: n.hello.node_id.clone(),
                budget_bytes: fill(n, n.budget_bytes + if two_devices { n.ram_budget_bytes.unwrap_or(0) } else { 0 }),
                accel_bytes: fill(n, n.budget_bytes),
                free_ram_bytes: n.hello.caps.as_ref().and_then(|c| c.free_ram_bytes),
                // A node without our patched engine
                // heads only a model complete on its disk.
                // Nodes before 0.1.37 do not say: they head as before until
                // they update, so a release never strands a forming copy.
                share_only_head: n.hello.caps.as_ref().and_then(|c| c.share_only_head),
                preferred_head: PREFERRED_HEADS.contains(&n.hello.node_id),
                site: sites.get(n.hello.node_id.as_str()).cloned(),
                head_ms: head_ms_of(&inner.heads, &n.hello.node_id),
                // What it staged and finished counts as on its disk.
                cached_models: {
                    let mut c = n.hello.cached_models.clone();
                    for m in inner.staged_done.get(&n.hello.node_id).into_iter().flatten() {
                        if !c.contains(m) {
                            c.push(m.clone());
                        }
                    }
                    c
                },
                away: n.away_since.is_some(),
                link: inner
                    .links
                    .get(&n.hello.node_id)
                    .filter(|(at, _)| now.duration_since(*at) < LINK_MEMORY)
                    .map(|(_, q)| q.clone()),
            })
            .collect();
        // Left out while the fixed model fits without them (POOL56):
        // - a node whose disk cannot hold its share: its weights are pushed
        //   over the link on every start (20-75 min over Wi-Fi), and that
        //   link is the one that drops and aborts the head (2026-11-30);
        // - a node that keeps breaking copies (see [`STRIKE_WINDOW`]).
        // - a node whose disk cap cannot hold its share of the fixed model
        //   and that does not hold it yet: it never reports `disk_short`
        //   (it never tries the download), yet the copy cannot form on it.
        //   Without this the fixed model "fits" in memory, the pool never
        //   steps down, and a head that drops for 30 s leaves it idle
        //   (2026-12-02 23:00, the PC with 0 GB of cap).
        let fixed = self.cfg.policy.fixed_model.as_deref().and_then(|id| self.catalog.get(id));
        let total: u128 = candidates.iter().map(|c| c.budget_bytes as u128).sum::<u128>().max(1);
        let no_room_for_share = |n: &NodeEntry| {
            let Some(m) = fixed else { return false };
            let Some(c) = candidates.iter().find(|c| c.node_id == n.hello.node_id) else { return false };
            if c.cached_models.iter().any(|x| *x == m.id) {
                return false;
            }
            // Already serving its share of this model in a live copy: its
            // share is loaded, and leaving it out would re-lay that copy
            // (production, 2026-12-03 11:09: an adopted copy of three was
            // released and re-formed on two, 90 s without service).
            let in_copy = inner.clusters.iter().any(|g| {
                g.model.id == m.id && (g.serving || g.served) && g.plan.members.iter().any(|x| x.node_id == n.hello.node_id)
            });
            if in_copy {
                return false;
            }
            let share = (m.weights_bytes() as u128 * c.budget_bytes as u128 / total) as u64;
            !disk_room(n, share)
        };
        let short: Vec<String> = eligible
            .iter()
            .filter(|n| {
                n.disk_short.is_some() || no_room_for_share(n) || struck_out(&inner.strikes, &n.hello.node_id, now)
            })
            .map(|n| n.hello.node_id.clone())
            .collect();
        // The fixed model fits in memory only with machines that cannot
        // take it (no disk for their share, or struck out): the pool steps
        // down at once instead of after `fallback_after`. That grace is for
        // machines that come back (a hub restart); a full disk does not.
        let mut blocked_by_short = false;
        let candidates = if short.is_empty() || self.cfg.policy.fixed_model.is_none() {
            candidates
        } else {
            let without: Vec<Candidate> = candidates.iter().filter(|c| !short.contains(&c.node_id)).cloned().collect();
            // With a fallback configured, a machine whose disk cannot hold
            // the model does not count toward it either, as long as the
            // others can serve a smaller one: the fixed model then reads as
            // not fitting and the pool steps down, instead of forming a copy
            // that pushes 80 GB over that machine's link and fails, again
            // and again (2026-12-02 10:06–10:30, launch day).
            let step_down_without = self.cfg.fallback_after.is_some() && {
                let policy = self.cfg.policy.clone().with_step_down(true);
                !placement::decide_clusters_with(&self.catalog, &without, &[], true, &policy, placement::Demand::default())
                    .start
                    .is_empty()
            };
            if step_down_without || self.cfg.policy.fixed_fits(&self.catalog, &without) {
                blocked_by_short = step_down_without
                    && self.cfg.policy.fixed_fits(&self.catalog, &candidates)
                    && !self.cfg.policy.fixed_fits(&self.catalog, &without);
                without
            } else {
                candidates
            }
        };

        let set = candidate_fingerprint(&candidates);
        if set != inner.candidate_set {
            inner.candidate_set = set;
            inner.pool_changed_at = now;
        }
        let upgrade_allowed = now.duration_since(inner.pool_changed_at) >= self.cfg.upgrade_after;
        let demand = placement::Demand {
            queued: inner.queued,
            sustained: inner.queued_since.is_some_and(|t| now.duration_since(t) >= DEMAND_SUSTAIN),
        };
        // Trusted and other nodes are planned apart, so a copy is never
        // mixed (SEC-1). With no trust list there is one group. Each group
        // also rolls its own changes out (ESC-3): the rolling step only
        // delays or drops what placement decided for that group, so it
        // cannot mix them either, and a copy of strangers that never forms
        // does not hold back a change among trusted nodes.
        let trusted = |id: &str| self.is_trusted(id);
        // Nodes on different llama.cpp builds are planned apart as well
        // (POOL15): RPC changes its wire format between builds (b12606
        // speaks protocol 10, b12977 protocol 11), so a mixed copy never
        // loads. Each group plans only the models its build loads.
        let builds: HashMap<String, u32> = inner
            .nodes
            .iter()
            .map(|(id, n)| (id.clone(), hyverk_pool::protocol::HostCaps::engine_build_or_legacy(n.hello.caps.as_ref())))
            .collect();
        let build_of = |id: &str| builds.get(id).copied().unwrap_or(hyverk_pool::protocol::LEGACY_ENGINE_BUILD);
        let cluster_key = |g: &Generation| {
            let first = g.plan.members.first().map(|m| build_of(&m.node_id)).unwrap_or(hyverk_pool::protocol::LEGACY_ENGINE_BUILD);
            (g.plan.members.iter().all(|m| trusted(&m.node_id)), first)
        };
        let mut groups: Vec<(bool, u32)> = candidates
            .iter()
            .map(|c| (trusted(&c.node_id), build_of(&c.node_id)))
            .chain(inner.clusters.iter().map(cluster_key))
            .collect();
        // Trusted first, then the newest build: the order only decides
        // which group's log lines come first.
        groups.sort_by(|a, b| b.cmp(a));
        groups.dedup();
        inner.fixed_unfit_since.retain(|k, _| groups.contains(k));
        let mut decision = placement::ClusterDecision::default();
        let mut drain: Vec<usize> = Vec::new();
        for group in groups {
            let (_, build) = group;
            let catalog = self.catalog.for_engine(build);
            let cands: Vec<Candidate> =
                candidates.iter().filter(|c| (trusted(&c.node_id), build_of(&c.node_id)) == group).cloned().collect();
            let idx: Vec<usize> = (0..inner.clusters.len()).filter(|&i| cluster_key(&inner.clusters[i]) == group).collect();
            let plans: Vec<&Plan> = idx.iter().map(|&i| &inner.clusters[i].plan).collect();
            // An engine too old for the fixed model will not load it however
            // long the pool waits: that group steps down at once.
            let fixed_loads = self.cfg.policy.fixed_model.as_deref().is_none_or(|id| catalog.get(id).is_some());
            let fits = fixed_loads && self.cfg.policy.fixed_fits(&catalog, &cands);
            if fits {
                inner.fixed_unfit_since.remove(&group);
            } else {
                inner.fixed_unfit_since.entry(group).or_insert(now);
            }
            let since = inner.fixed_unfit_since.get(&group).copied();
            let step_down = !fixed_loads
                || (blocked_by_short && since.is_some())
                || matches!((self.cfg.fallback_after, since), (Some(after), Some(t)) if now.duration_since(t) >= after);
            let policy = self.cfg.policy.clone().with_step_down(step_down);
            let d = placement::decide_clusters_with(&catalog, &cands, &plans, upgrade_allowed, &policy, demand);
            let d = placement::ClusterDecision { keep: d.keep.into_iter().map(|k| idx[k]).collect(), start: d.start };
            let (d, draining) = roll_out(inner, &idx, d, &cands);
            let d = self.make_before_break(inner, &idx, d, &cands);
            decision.keep.extend(d.keep);
            decision.start.extend(d.start);
            drain.extend(draining);
        }
        for (i, g) in inner.clusters.iter_mut().enumerate() {
            g.draining = drain.contains(&i);
        }

        let changed = decision.keep.len() < inner.clusters.len() || !decision.start.is_empty();
        if changed {
            let old = std::mem::take(&mut inner.clusters);
            let keep: std::collections::HashSet<usize> = decision.keep.iter().copied().collect();
            for (i, g) in old.into_iter().enumerate() {
                if keep.contains(&i) {
                    inner.clusters.push(g);
                } else {
                    release(inner, g);
                }
            }
            if inner.clusters.is_empty() && decision.start.is_empty() {
                info!("Nothing fits the lending nodes; pool idle");
            }
            for plan in decision.start {
                self.start_generation(inner, plan, now);
            }
            inner.clusters.sort_by(|a, b| b.model.rank.cmp(&a.model.rank).then(a.id.cmp(&b.id)));
        }

        if !changed {
            self.maybe_trial(inner, &candidates, upgrade_allowed, now);
        }
        for g in inner.clusters.iter_mut() {
            maybe_send_head(&inner.nodes, g);
        }
        let live: std::collections::HashSet<u64> = inner.clusters.iter().map(|g| g.id).collect();
        inner.active.retain(|g, n| live.contains(g) || *n > 0);
        self.stage_failovers(inner, &candidates);
        self.front_notify.notify_waiters();
    }

    /// POOL59 phase 1: for each member of each serving copy, what takes
    /// over if it leaves (`placement::failover`), and download its files
    /// there ahead. Only on nodes with room to spare (`STAGE_DISK_MARGIN`)
    /// and outside any copy that is still forming, once per session.
    /// Also marks the members whose reserve already holds the model
    /// (`warm`), for the short grace.
    /// POOL72: a change the planner chooses (not one a failure forces)
    /// never tears down a serving copy for a copy that would first have to
    /// download. A serving copy whose members are all still here is
    /// replaced only when the new copy's head holds the model and every
    /// worker holds it or fetches just its share (node 0.1.37 or later).
    /// Until then the serving copy stays and the head stages the model.
    fn make_before_break(
        &self,
        inner: &mut Inner,
        idx: &[usize],
        d: placement::ClusterDecision,
        cands: &[Candidate],
    ) -> placement::ClusterDecision {
        let here = |id: &str| cands.iter().any(|c| c.node_id == id);
        // A copy that serves is kept while a member is away within its
        // grace (INT-6), whatever placement now prefers: a head that drops
        // for 30 s must not cost the pool its copy (production,
        // 2026-12-02 23:00: released 4 s after the head left, with the
        // 125B fixed). A start that needs its members waits; when the
        // grace ends the node is dropped and the pool replans.
        let away = |id: &str| cands.iter().any(|c| c.node_id == id && c.away);
        let held: Vec<usize> = idx
            .iter()
            .copied()
            .filter(|i| !d.keep.contains(i))
            .filter(|&i| {
                let g = &inner.clusters[i];
                (g.serving || g.served)
                    && g.plan.members.iter().all(|m| here(&m.node_id))
                    && g.plan.members.iter().any(|m| away(&m.node_id))
            })
            .collect();
        let d = if held.is_empty() {
            d
        } else {
            let busy: std::collections::HashSet<&str> =
                held.iter().flat_map(|&i| inner.clusters[i].plan.members.iter().map(|m| m.node_id.as_str())).collect();
            let mut keep = d.keep;
            keep.extend(held.iter().copied());
            let start = d.start.into_iter().filter(|p| p.members.iter().all(|m| !busy.contains(m.node_id.as_str()))).collect();
            placement::ClusterDecision { keep, start }
        };
        // Only a switch to another model: a new layout of the same model
        // reads the same files.
        let by_choice = idx.iter().filter(|i| !d.keep.contains(i)).any(|&i| {
            let g = &inner.clusters[i];
            (g.serving || g.served)
                && g.plan.members.iter().all(|m| here(&m.node_id))
                && d.start.iter().any(|p| p.model_id != g.model.id)
        });
        if !by_choice || d.start.is_empty() {
            return d;
        }
        let holds = |inner: &Inner, node: &str, model: &str| {
            inner.nodes.get(node).is_some_and(|n| n.hello.cached_models.iter().any(|m| m == model))
                || inner.staged_done.get(node).is_some_and(|d| d.contains(model))
        };
        let shards = |inner: &Inner, node: &str| {
            inner.nodes.get(node).is_some_and(|n| !hyverk_pool::release::is_newer("0.1.37", &n.hello.version))
        };
        let mut ready = true;
        // Each member that does not hold the model stages its part first:
        // its share when it can hold only its share (0.1.37+), else the
        // whole file. The switch waits until all are on disk, so the
        // serving copy is never released for one that still downloads.
        let mut stage: Vec<(String, String, Option<hyverk_pool::protocol::WorkerLayers>)> = Vec::new();
        let head_bytes = |id: &str| self.catalog.get(id).map_or(0, |m| m.head_bytes);
        for plan in &d.start {
            let model = &plan.model_id;
            for (i, m) in plan.members.iter().enumerate() {
                if holds(inner, &m.node_id, model) {
                    continue;
                }
                ready = false;
                if inner.staged.get(&m.node_id).is_some_and(|(sm, _, _)| sm == model) {
                    continue;
                }
                let share_only = if i == 0 {
                    inner.nodes.get(&m.node_id).and_then(|n| n.hello.caps.as_ref()).and_then(|c| c.share_only_head) == Some(true)
                } else {
                    shards(inner, &m.node_id)
                };
                let layers = share_only.then(|| {
                    if i == 0 {
                        head_layers(plan, head_bytes(model))
                    } else {
                        worker_layers(plan, head_bytes(model), &m.node_id).expect("a member")
                    }
                });
                // Within the owner's disk cap, as for any staging: a node
                // without room never fetches, and the switch waits
                // (production, 2026-12-02: the PC with 21 GB free and a
                // cap of 0 was sent a 6 GB share).
                let need = if layers.is_some() { m.share_bytes } else { self.catalog.get(model).map_or(0, |s| s.weights_bytes()) };
                if !inner.nodes.get(&m.node_id).is_some_and(|n| disk_room(n, need)) {
                    if inner.switch_wait_logged.insert((m.node_id.clone(), model.clone())) {
                        info!(node = %short(&m.node_id), %model, need_gib = need / hyverk_pool::GIB, "Switch waits: no disk room on this member");
                    }
                    continue;
                }
                inner.switch_wait_logged.remove(&(m.node_id.clone(), model.clone()));
                stage.push((m.node_id.clone(), model.clone(), layers));
            }
        }
        if ready {
            return d;
        }
        for (node, model_id, layers) in stage {
            if let (Some(n), Some(model)) = (inner.nodes.get(&node), self.catalog.get(&model_id)) {
                info!(node = %short(&node), model = %model_id, share_only = layers.is_some(), "Keeping the serving copy; staging the next model first (POOL72)");
                let _ = n.tx.send(ToNode::Prefetch { generation: STAGE_GENERATION, model: model.clone(), layers });
                inner.staged.insert(node, (model_id.clone(), 0, 0));
            }
        }
        placement::ClusterDecision { keep: idx.to_vec(), start: Vec::new() }
    }

    fn stage_failovers(&self, inner: &mut Inner, candidates: &[Candidate]) {
        let mut warm = std::collections::HashSet::new();
        let mut want: Vec<(String, String)> = Vec::new();
        // POOL59 reserves (whole files for a stand-in member) come after the
        // POOL72 shares: a node stages one model at a time, and the shares of
        // both plans are what a switch loads from disk.
        let mut legacy: Vec<(String, String)> = Vec::new();
        for g in inner.clusters.iter().filter(|g| g.serving) {
            for f in placement::failover(&self.catalog, &self.cfg.policy, candidates, &g.plan) {
                let holds = |id: &str, model: &str| {
                    inner.nodes.get(id).is_some_and(|n| n.hello.cached_models.iter().any(|m| m == model))
                        || inner.staged_done.get(id).is_some_and(|d| d.contains(model))
                };
                if !f.rep.is_empty() && f.rep.iter().all(|r| holds(r, &g.plan.model_id)) {
                    warm.insert(f.member.clone());
                }
                for (node, model) in f.stage(&g.plan.model_id) {
                    if !holds(node, model) && !legacy.iter().any(|(n, _)| n == node) {
                        legacy.push((node.to_string(), model.to_string()));
                    }
                }
            }
        }
        inner.warm = warm;
        // Both models always ready: every machine of
        // the plan that would serve the main model, and of the plan that
        // would serve the fallback, holds its share of each on disk, so a
        // switch either way loads from disk. Each plan is the planner's own
        // for that model on the machines lending now. 0.1.37+ nodes stage
        // only their share; one model at a time per node.
        let mut shares: HashMap<(String, String), (hyverk_pool::protocol::WorkerLayers, u64)> = HashMap::new();
        let mut plans: Vec<(ModelSpec, Plan)> = Vec::new();
        if let Some(main_id) = self.cfg.policy.fixed_model.clone() {
            let plan_for = |m: &ModelSpec| {
                let policy = Policy { fixed_model: Some(m.id.clone()), step_down: false, plan_all: true, ..self.cfg.policy.clone() };
                placement::decide_clusters_with(&self.catalog, candidates, &[], true, &policy, placement::Demand::default()).start.into_iter().next()
            };
            if let Some(main) = self.catalog.get(&main_id).cloned() {
                if let Some(p) = plan_for(&main) {
                    plans.push((main.clone(), p));
                }
                let mut sorted: Vec<&Candidate> = candidates.iter().filter(|c| c.budget_bytes > 0 && !c.away).collect();
                sorted.sort_by(|a, b| b.budget_bytes.cmp(&a.budget_bytes).then_with(|| a.node_id.cmp(&b.node_id)));
                let floor = self.cfg.policy.floor().max(2);
                let fallback = self
                    .catalog
                    .ranked()
                    .iter()
                    .filter(|m| m.rank < main.rank)
                    .find(|m| placement::fit_model(m, &sorted, self.cfg.policy.max_members, floor).is_some())
                    .cloned();
                if let Some(f) = fallback {
                    if let Some(p) = plan_for(&f) {
                        plans.push((f, p));
                    }
                }
            }
        }
        let key = (!plans.is_empty()).then(|| {
            plans
                .iter()
                .map(|(m, p)| format!("{} on {}", m.id, p.members.iter().map(|x| short(&x.node_id)).collect::<Vec<_>>().join(",")))
                .collect::<Vec<_>>()
                .join(" | ")
        });
        if key != inner.stage_plan_logged {
            info!(plans = key.as_deref().unwrap_or("none fits"), "Plans kept ready on disk (POOL72)");
            inner.stage_plan_logged = key;
        }
        let serving_with = |id: &str, model: &str| inner.clusters.iter().any(|g| g.serving && g.model.id == model && g.plan.contains(id));
        for (model, plan) in &plans {
            for (i, m) in plan.members.iter().enumerate() {
                // A member of a copy serving this model already holds its part.
                if serving_with(&m.node_id, &model.id) {
                    continue;
                }
                let l = if i == 0 { head_layers(plan, model.head_bytes) } else { worker_layers(plan, model.head_bytes, &m.node_id).expect("a member") };
                shares.insert((m.node_id.clone(), model.id.clone()), (l, m.share_bytes));
                if !want.iter().any(|(n, mm)| n == &m.node_id && mm == &model.id) {
                    want.push((m.node_id.clone(), model.id.clone()));
                }
            }
        }
        for (node, model) in legacy {
            if !want.iter().any(|(n, _)| n == &node) {
                want.push((node, model));
            }
        }
        let forming: std::collections::HashSet<&str> = inner
            .clusters
            .iter()
            .filter(|g| !g.serving)
            .flat_map(|g| g.plan.members.iter().map(|m| m.node_id.as_str()))
            .collect();
        let mut send: Vec<(String, ModelSpec)> = Vec::new();
        let mut skips: Vec<(String, String)> = Vec::new();
        for (node, model_id) in want {
            let Some(model) = self.catalog.get(&model_id) else { continue };
            let Some(n) = inner.nodes.get(&node) else { continue };
            if n.away_since.is_some() || forming.contains(node.as_str()) {
                skips.push((node.clone(), format!("{model_id}: away or in a forming copy")));
                continue;
            }
            if inner.staged_done.get(&node).is_some_and(|d| d.contains(&model_id)) {
                continue;
            }
            // One staging in flight per node: the next model after it.
            if inner.staged.get(&node).is_some_and(|(m, done, total)| *m == model_id || !(*total > 0 && done >= total)) {
                continue;
            }
            if send.iter().any(|(n, _)| n == &node) {
                continue;
            }
            // The staged fallback counts toward the owner's disk cap
            // (POOL72): a node that reports its cap stages only within it,
            // and a node it does not fit is no reserve. Older nodes: free
            // space at join, with a margin.
            // A node that stages only its share needs room for that share.
            let share = shares.get(&(node.clone(), model_id.clone())).map(|(_, b)| *b).filter(|_| n.hello.caps.as_ref().and_then(|c| c.share_only_head).is_some());
            let need = share.unwrap_or_else(|| model.weights_bytes());
            let fits = match n.disk.as_ref().and_then(|d| d.limit_bytes) {
                Some(_) => disk_room(n, need),
                None => n.hello.caps.as_ref().and_then(|c| c.disk_free_bytes).unwrap_or(0) >= model.weights_bytes() + STAGE_DISK_MARGIN,
            };
            if !fits {
                skips.push((node.clone(), format!("{model_id}: no room for {} GiB within its disk", need / hyverk_pool::GIB)));
                continue;
            }
            send.push((node, model.clone()));
        }
        // One line per node and change: a node skipped for several models
        // logs them together, not one overwriting the other every tick.
        let mut by_node: Vec<(String, String)> = Vec::new();
        for (node, why) in skips {
            match by_node.iter_mut().find(|(n, _)| *n == node) {
                Some((_, w)) => {
                    w.push_str("; ");
                    w.push_str(&why);
                }
                None => by_node.push((node, why)),
            }
        }
        for (node, why) in by_node {
            if inner.stage_skip_logged.get(&node) != Some(&why) {
                info!(node = %short(&node), %why, "Not staging on this node");
                inner.stage_skip_logged.insert(node, why);
            }
        }
        for (node, model) in send {
            if let Some(n) = inner.nodes.get(&node) {
                info!(node = %short(&node), model = %model.id, "Staging a failover model ahead (POOL59)");
                let layers = shares.get(&(node.clone(), model.id.clone())).map(|(l, _)| l.clone()).filter(|_| n.hello.caps.as_ref().and_then(|c| c.share_only_head).is_some());
                let _ = n.tx.send(ToNode::Prefetch { generation: STAGE_GENERATION, model: model.clone(), layers });
                inner.staged.insert(node, (model.id.clone(), 0, 0));
            }
        }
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
        let head_peer = inner.nodes.get(plan.head()).and_then(|n| n.hello.peer.clone());
        // The head downloads alongside its workers, not after them.
        if let Some(n) = inner.nodes.get(plan.head()) {
            let _ = n.tx.send(ToNode::Prefetch { generation: id, model: model.clone(), layers: Some(head_layers(&plan, model.head_bytes)) });
        }
        for m in plan.members.iter().skip(1) {
            if let Some(n) = inner.nodes.get(&m.node_id) {
                let _ = n.tx.send(ToNode::Assign(Assignment {
                    generation: id,
                    model: model.clone(),
                    role: Role::Worker { mem_limit_bytes: m.share_bytes, ram_bytes: m.ram_bytes, head_peer: head_peer.clone(), layers: worker_layers(&plan, model.head_bytes, &m.node_id) },
                }));
            }
        }
        inner.clusters.push(Generation {
            id,
            plan,
            model,
            states: HashMap::new(),
            head_sent: false,
            serving: false,
            served: false,
            last_progress: now,
            stats: None,
            activity: 0,
            idle_since: None,
            failed_answers: 0,
            hub_path_logged: false,
            draining: false,
        });
    }
}

impl Traffic {
    /// Take a head's report. Returns the tokens (prompt and generated) it
    /// added since the last one, and whether it is the first of its
    /// generation (then the whole count so far).
    fn record(&mut self, now: Instant, s: &HeadStats) -> (u64, bool, (u64, u64, u64)) {
        let served;
        let first;
        let deltas;
        if let Some((at, prev)) = self.last.get(&s.generation) {
            let dt = now.duration_since(*at).as_secs_f64();
            // Counters only grow within a generation; a smaller value means
            // the engine restarted and the delta is the new value itself.
            let delta = |cur: u64, old: u64| if cur >= old { cur - old } else { cur };
            let tokens = delta(s.predicted_tokens_total, prev.predicted_tokens_total);
            let requests = delta(s.requests_total, prev.requests_total);
            served = tokens + delta(s.prompt_tokens_total, prev.prompt_tokens_total);
            first = false;
            self.tokens_total += tokens;
            self.requests_total += requests;
            self.prompt_tokens_total += delta(s.prompt_tokens_total, prev.prompt_tokens_total);
            deltas = (requests, delta(s.prompt_tokens_total, prev.prompt_tokens_total), tokens);
            // llama.cpp adds a request's tokens when it finishes, so a 5 s
            // delta is a burst. A minute-long window shows the real rate.
            let prompt_tokens = delta(s.prompt_tokens_total, prev.prompt_tokens_total);
            self.window.push_back(RateEntry { at: now, dt, generation: s.generation, tokens, prompt_tokens, requests });
            while self.window.front().is_some_and(|e| now.duration_since(e.at) > RATE_WINDOW) {
                self.window.pop_front();
            }
            // Several heads report into one window, so the span is wall
            // time, not the sum of report intervals.
            let span = self.window.front().map_or(0.0, |e| now.duration_since(e.at).as_secs_f64() + e.dt);
            if span > 0.5 {
                let tokens: u64 = self.window.iter().map(|e| e.tokens).sum();
                let prompt: u64 = self.window.iter().map(|e| e.prompt_tokens).sum();
                let requests: u64 = self.window.iter().map(|e| e.requests).sum();
                self.tokens_per_sec = tokens as f64 / span;
                self.prompt_tokens_per_sec = prompt as f64 / span;
                self.requests_per_min = requests as f64 * 60.0 / span;
                self.cluster_tps.clear();
                for e in &self.window {
                    *self.cluster_tps.entry(e.generation).or_default() += e.tokens as f64 / span;
                }
            }
        } else {
            self.tokens_total += s.predicted_tokens_total;
            self.requests_total += s.requests_total;
            self.prompt_tokens_total += s.prompt_tokens_total;
            served = s.predicted_tokens_total + s.prompt_tokens_total;
            first = true;
            deltas = (s.requests_total, s.prompt_tokens_total, s.predicted_tokens_total);
        }
        self.last.insert(s.generation, (now, s.clone()));
        if self.history.len() == HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(Sample {
            t: unix_now(),
            tokens_per_sec: self.tokens_per_sec,
            prompt_tokens_per_sec: self.prompt_tokens_per_sec,
            requests_per_min: self.requests_per_min,
            active: s.requests_active,
        });
        (served, first, deltas)
    }
}

/// What a head's engine has done so far: RPC round trips with its workers
/// plus tokens of finished requests. llama.cpp counts a request's tokens
/// only when it ends, so the round trips are what moves during one.
fn head_activity(s: &HeadStats) -> u64 {
    s.links.iter().map(|l| l.waits).sum::<u64>().wrapping_add(s.predicted_tokens_total)
}

fn validate_hello(h: &Hello) -> Result<(), String> {
    let printable = |s: &str| s.chars().all(|c| !c.is_control());
    if h.name.is_empty() || h.name.chars().count() > 48 || !printable(&h.name) {
        return Err("name must be 1 to 48 printable characters".into());
    }
    if h.version.len() > 32 || h.os.len() > 16 || !printable(&h.version) || !printable(&h.os) {
        return Err("version or os too long".into());
    }
    if h.cached_models.len() > 64 || h.cached_models.iter().any(|m| m.len() > 96) {
        return Err("cached_models too long".into());
    }
    if h.wallet.as_ref().is_some_and(|w| w.len() > 80 || !printable(w)) {
        return Err("wallet must be a public wallet id".into());
    }
    if h.peer.as_ref().is_some_and(|p| p.len() > 2048 || !printable(p)) {
        return Err("peer address too long".into());
    }
    if let Some(d) = &h.direct {
        if d.host.is_empty() || d.host.len() > 253 || d.port == 0 {
            return Err("direct.host must be a host name or IP".into());
        }
    }
    Ok(())
}

fn pool_state(clusters: &[Generation]) -> PoolState {
    if clusters.iter().any(|g| g.serving) {
        PoolState::Serving
    } else if clusters.is_empty() {
        PoolState::Idle
    } else {
        PoolState::Forming
    }
}

/// The cluster the short status describes: the first serving one in
/// strength order, else the first forming one.
fn primary(clusters: &[Generation]) -> Option<&Generation> {
    clusters.iter().find(|g| g.serving).or(clusters.first())
}

fn accelerator_label(a: &Accelerator) -> &'static str {
    match a {
        Accelerator::AppleUnified => "apple",
        Accelerator::Cuda { .. } => "cuda",
        Accelerator::None => "cpu",
    }
}

/// Engine slots of `g` not taken by any request the hub routed there.
fn free_slots(g: &Generation, active: &HashMap<u64, u32>) -> u32 {
    g.model.parallel.max(1).saturating_sub(active.get(&g.id).copied().unwrap_or(0))
}

/// Busy share of `g`'s slots by the hub's live count, or by its head's last
/// report when that says more (requests from before a restart).
fn live_load(g: &Generation, active: &HashMap<u64, u32>) -> f64 {
    let slots = g.model.parallel.max(1) as f64;
    let reported = g.stats.as_ref().map_or(0, |s| s.requests_active);
    active.get(&g.id).copied().unwrap_or(0).max(reported) as f64 / slots
}

fn engine_label(s: &EngineState) -> &'static str {
    match s {
        EngineState::Downloading { .. } => "downloading",
        EngineState::Starting => "starting",
        EngineState::Ready => "ready",
        EngineState::Failed { .. } => "failed",
        EngineState::Stopped => "stopped",
    }
}

/// A cluster that may take new requests: serving, with every member
/// connected. One whose member dropped waits out the reconnect grace
/// without new work; requests already accepted wait for it or its reform.
fn routable(g: &Generation, nodes: &HashMap<String, NodeEntry>) -> bool {
    g.serving
        && !g.draining
        && g.plan.members.iter().all(|m| nodes.get(&m.node_id).is_some_and(|n| n.away_since.is_none()))
}

/// Which nodes placement may use and what each lends, order aside.
fn candidate_fingerprint(candidates: &[Candidate]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut set: Vec<(&str, u64, u64)> =
        candidates.iter().map(|c| (c.node_id.as_str(), c.budget_bytes, c.accel_bytes)).collect();
    set.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    set.hash(&mut h);
    h.finish() | 1
}

/// Whether `node_id` may restart into an update now. Never while the hub
/// is stopping, and never while a machine it shares a cluster with is away,
/// came back or was let go itself in the last [`LEASE_SPACING`]: a cluster
/// loses one member at a time, and the others keep serving (operator rule).
/// What the update controller decided for a node asking its turn (POOL75).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseDecision {
    Grant,
    /// Held, with the reason the operator sees.
    Hold(String),
}

/// How long a granted turn counts as in progress: the node restarts and
/// rejoins within it, or the hub treats it as gone.
const LEASE_ACTIVE: Duration = Duration::from_secs(15 * 60);
/// An ask is "waiting" this long after it was last made.
const ASK_FRESH: Duration = Duration::from_secs(10 * 60);

/// The update controller (POOL75, phase 1 for 0.1.38):
/// - one disruptive turn at a time per trust group; the members of one
///   serving copy switching together count as one turn;
/// - order: a machine in no serving copy first, the head of a copy last,
///   the protected machine after everyone, then who asked first;
/// - a member of the only serving copy restarts only if another copy
///   serves, or the operator approved a gap for this release (gap_ok);
///   otherwise it waits, and the reason says so;
/// - never mid-request, unless it has asked for LEASE_MAX_WAIT.
fn decide_lease(inner: &Inner, cfg: &PoolConfig, trusted: &dyn Fn(&str) -> bool, node_id: &str, version: &str, now: Instant) -> LeaseDecision {
    let hold = |r: &str| LeaseDecision::Hold(r.to_string());
    if inner.frozen || !inner.nodes.contains_key(node_id) {
        return hold("the hub is stopping or does not know this machine");
    }
    let group = trusted(node_id);
    let protected = |id: &str| cfg.protected.iter().any(|p| id.starts_with(p.as_str()));
    let serving_copy = |id: &str| inner.clusters.iter().find(|g| g.serving && g.plan.contains(id));
    let mine = serving_copy(node_id);
    // The protected machine is never the first of a release (S5).
    if protected(node_id) && !inner.nodes.iter().any(|(id, n)| id != node_id && trusted(id) == group && n.hello.version == version) {
        return hold("the protected machine updates only after another machine runs this version");
    }
    // A turn in progress in this trust group: another machine restarting,
    // unless it is a mate of the same copy switching together.
    // A machine already back on this version has finished its turn.
    let back = |id: &str| inner.nodes.get(id).is_some_and(|n| n.hello.version == version);
    let in_progress = inner.leases.iter().any(|(id, t)| {
        id != node_id && now.duration_since(*t) < LEASE_ACTIVE && trusted(id) == group && !back(id) && {
            let same_copy = mine.is_some_and(|g| g.plan.contains(id));
            !(same_copy && cfg.update_gap_ok)
        }
    });
    if in_progress {
        return hold("another machine of this group is restarting into the update");
    }
    // The order: anyone waiting with a better key goes first.
    let key = |id: &str| {
        let copy = serving_copy(id);
        (protected(id), copy.is_some(), copy.is_some_and(|g| g.plan.head() == id), inner.lease_asks.get(id).copied())
    };
    let me = key(node_id);
    let ahead = inner.lease_asks.iter().any(|(id, at)| {
        id != node_id && now.duration_since(*at) < ASK_FRESH && trusted(id) == group && inner.nodes.contains_key(id) && {
            let k = key(id);
            (k.0, k.1, k.2) < (me.0, me.1, me.2)
        }
    });
    if ahead {
        return hold("a machine ahead in the order goes first");
    }
    if let Some(g) = mine {
        let another = inner.clusters.iter().any(|o| o.id != g.id && o.serving && !o.plan.contains(node_id) && trusted(o.plan.head()) == group);
        if !another && !cfg.update_gap_ok {
            return hold("it is in the only serving copy: waiting for another copy or the operator's approval of one reload (HYVERK_UPDATE_GAP_OK)");
        }
        let busy = inner.active.get(&g.id).copied().unwrap_or(0) > 0;
        let asked = inner.lease_asks.get(node_id).copied().unwrap_or(now);
        if busy && now.duration_since(asked) < LEASE_MAX_WAIT {
            return hold("its copy has requests in flight");
        }
    }
    LeaseDecision::Grant
}

fn update_lease(inner: &mut Inner, cfg: &PoolConfig, trusted: &dyn Fn(&str) -> bool, node_id: &str, version: &str, now: Instant) -> LeaseDecision {
    inner.lease_asks.entry(node_id.to_string()).or_insert(now);
    let d = decide_lease(inner, cfg, trusted, node_id, version, now);
    if d == LeaseDecision::Grant {
        inner.lease_asks.remove(node_id);
        inner.leases.retain(|_, t| now.duration_since(*t) < LEASE_ACTIVE);
        inner.leases.insert(node_id.to_string(), now);
    }
    d
}

/// Give up on adopting `generation`: every member that reported it stops
/// its engine, and placement may use them again.
fn abandon_adoption(inner: &mut Inner, generation: u64) {
    if inner.frozen {
        return;
    }
    let Some(a) = inner.adopting.remove(&generation) else { return };
    for id in a.reports.keys() {
        if let Some(n) = inner.nodes.get(id) {
            let _ = n.tx.send(ToNode::Release { generation });
        }
    }
}

/// The plan a set of reports describes. `None` while members named by the
/// head (or the head itself) have not reported yet; `Err` when they
/// disagree: another model, a member the head does not drive, a share that
/// is not the head's split, or an engine that is not ready.
fn adoptable(a: &Adoption, catalog: &Catalog) -> Option<Result<hyverk_pool::placement::Plan, String>> {
    use hyverk_pool::placement::Member;
    let (head_id, head) = a.reports.iter().find(|(_, r)| matches!(r.assignment.role, Role::Head { .. }))?;
    let Role::Head { peers, split_bytes } = &head.assignment.role else { unreachable!() };
    if !peers.iter().all(|p| a.reports.contains_key(&p.node_id)) {
        return None;
    }
    let check = || -> Result<Plan, String> {
        let model = &head.assignment.model;
        if !catalog.get(&model.id).is_some_and(|m| m.same_files(model)) {
            return Err(format!("model {} is not this hub's", model.id));
        }
        if a.reports.len() != peers.len() + 1 {
            return Err("a member reports a cluster its head does not drive".into());
        }
        let devices: usize = 1 + peers.iter().map(|p| p.devices.max(1) as usize).sum::<usize>();
        if split_bytes.len() != devices {
            return Err("split does not match the head's devices".into());
        }
        let mut members =
            vec![Member { node_id: head_id.clone(), share_bytes: split_bytes[0] + model.head_bytes, ram_bytes: 0 }];
        let mut at = 1;
        for p in peers {
            let r = &a.reports[&p.node_id];
            if r.assignment.model != *model {
                return Err("members run different models".into());
            }
            let Role::Worker { mem_limit_bytes, ram_bytes, .. } = r.assignment.role else {
                return Err("two heads".into());
            };
            let d = p.devices.max(1) as usize;
            let parts = &split_bytes[at..at + d];
            at += d;
            let want_ram = if d == 2 { parts[1] } else { 0 };
            if parts.iter().sum::<u64>() != mem_limit_bytes || ram_bytes != want_ram {
                return Err("a worker's share is not the head's split".into());
            }
            members.push(Member { node_id: p.node_id.clone(), share_bytes: mem_limit_bytes, ram_bytes });
        }
        if !a.reports.values().all(|r| r.ready) {
            return Err("an engine is not ready".into());
        }
        Ok(Plan { model_id: model.id.clone(), members })
    };
    Some(check())
}

fn release(inner: &mut Inner, g: Generation) {
    inner.traffic.last.remove(&g.id);
    if inner.frozen {
        // A stopping hub tells no one to stop: the next hub adopts or
        // releases what still runs.
        return;
    }
    for m in &g.plan.members {
        if let Some(n) = inner.nodes.get(&m.node_id) {
            let _ = n.tx.send(ToNode::Release { generation: g.id });
        }
    }
    info!(generation = g.id, model = %g.model.id, "Generation released");
}

/// Turn "replace these clusters" into one step of a rolling change (audit
/// ESC-3). Placement decides the layout it wants; taken literally, an
/// upgrade or a repack released every serving cluster in the same instant,
/// requests in flight included. A cluster that can no longer run (a member
/// left or lends less) is still released at once. For the ones replaced by
/// choice, this step:
///
/// - does nothing while another cluster is forming: one change at a time;
/// - releases as few serving clusters as it takes to start one new copy,
///   idle ones first;
/// - never cuts a request: a chosen cluster that still holds some stops
///   taking new ones when another cluster can serve them, and goes when
///   they end. If it is the only one serving, it keeps serving and the
///   change waits for a quiet moment.
///
/// `scope` is the group of clusters this decision is about (trusted nodes
/// or the others, SEC-1): nothing outside it is looked at or touched.
///
/// Returns the decision for this step and the clusters to drain.
fn roll_out(
    inner: &Inner,
    scope: &[usize],
    mut decision: placement::ClusterDecision,
    candidates: &[Candidate],
) -> (placement::ClusterDecision, Vec<usize>) {
    use std::collections::HashSet;
    // A new plan on the same machines for the same model is the cluster
    // that already runs: keep it instead of reloading it, while its own
    // shares still fit what each machine lends. Once one does not (its
    // owner lowered the slider), the new shares replace it (2026-11-26: with
    // spread every plan has the same machines, and the copy never moved).
    for &i in scope {
        let g = &inner.clusters[i];
        if g.serving && !decision.keep.contains(&i) && placement::still_feasible(&g.plan, candidates) {
            let same = |p: &Plan| {
                p.model_id == g.plan.model_id
                    && p.members.len() == g.plan.members.len()
                    && p.members.iter().all(|m| g.plan.contains(&m.node_id))
            };
            if let Some(at) = decision.start.iter().position(same) {
                decision.start.remove(at);
                decision.keep.push(i);
            }
        }
    }
    decision.keep.sort_unstable();
    let kept: HashSet<usize> = decision.keep.iter().copied().collect();
    // Serving clusters the decision drops although they could go on.
    let mut by_choice: Vec<usize> = scope
        .iter()
        .copied()
        .filter(|i| !kept.contains(i) && inner.clusters[*i].serving)
        .filter(|&i| placement::still_feasible(&inner.clusters[i].plan, candidates))
        .collect();
    if by_choice.is_empty() {
        return (decision, Vec::new());
    }
    let busy = |i: usize| {
        let g = &inner.clusters[i];
        inner.active.get(&g.id).copied().unwrap_or(0) > 0 || g.stats.as_ref().is_some_and(|s| s.requests_active > 0)
    };
    by_choice.sort_by_key(|&i| (busy(i), i));
    let nodes_of = |set: &[usize]| -> HashSet<&str> {
        set.iter().flat_map(|&i| inner.clusters[i].plan.members.iter().map(|m| m.node_id.as_str())).collect()
    };
    let held_by_kept = nodes_of(&decision.keep);
    let free_of = |blocked: &HashSet<&str>, plan: &Plan| plan.members.iter().all(|m| !blocked.contains(m.node_id.as_str()));

    let forming = decision.keep.iter().any(|&i| !inner.clusters[i].serving);
    // The fewest clusters whose release lets one new copy start. When no
    // subset does (nothing is planned to replace them), the decision stands.
    let mut victims: Vec<usize> = Vec::new();
    if !forming {
        victims = by_choice.clone();
        for k in 1..by_choice.len() {
            let mut blocked = held_by_kept.clone();
            blocked.extend(nodes_of(&by_choice[k..]));
            let freed = nodes_of(&by_choice[..k]);
            let enables = decision
                .start
                .iter()
                .any(|p| free_of(&blocked, p) && p.members.iter().any(|m| freed.contains(m.node_id.as_str())));
            if enables {
                victims.truncate(k);
                break;
            }
        }
    }
    let mut drain = Vec::new();
    if victims.iter().any(|&i| busy(i)) {
        // Someone else must be able to take new requests while these empty.
        let others_serve = scope.iter().any(|i| !victims.contains(i) && routable(&inner.clusters[*i], &inner.nodes));
        if others_serve {
            drain = victims.clone();
        }
        victims.clear();
    }

    let mut keep = decision.keep.clone();
    keep.extend(by_choice.iter().filter(|i| !victims.contains(i)));
    keep.sort_unstable();
    let blocked = nodes_of(&keep);
    let start = decision.start.into_iter().filter(|p| free_of(&blocked, p)).collect();
    (placement::ClusterDecision { keep, start }, drain)
}

/// The head connects to every worker at start-up, so it is only assigned
/// once all of them listen.
/// A cluster member came back on a new session: hand it the assignment it
/// holds again, so it keeps the engine it is running (POOL27).
/// Whether a node has room for `need` more bytes of models within its
/// owner's disk cap. A node that reports no cap (older nodes) is not held
/// back here.
fn disk_room(n: &NodeEntry, need: u64) -> bool {
    match n.disk.as_ref().and_then(|d| d.limit_bytes.map(|l| l.saturating_sub(d.models_bytes))) {
        Some(room) => room >= need,
        None => true,
    }
}

fn resend_assignment(inner: &mut Inner, node_id: &str) {
    let Inner { nodes, clusters, .. } = inner;
    let Some(g) = clusters.iter_mut().find(|g| g.plan.members.iter().any(|m| m.node_id == node_id)) else { return };
    if g.plan.head() == node_id {
        if g.head_sent {
            // The head may be a fresh process (an update, a crash) that
            // reloads its engine: no new requests until it reports ready
            // again. A head that kept its engine says so at once.
            g.serving = false;
            g.states.remove(node_id);
            g.head_sent = false;
            maybe_send_head(nodes, g);
        }
        // A head that came back before its role was sent fetches the model
        // again (it resumes from its .part).
        if !g.head_sent {
            if let Some(n) = nodes.get(node_id) {
                let _ = n.tx.send(ToNode::Prefetch { generation: g.id, model: g.model.clone(), layers: Some(head_layers(&g.plan, g.model.head_bytes)) });
            }
        }
        return;
    }
    let Some(m) = g.plan.members.iter().find(|m| m.node_id == node_id) else { return };
    let head_peer = nodes.get(g.plan.head()).and_then(|n| n.hello.peer.clone());
    if let Some(n) = nodes.get(node_id) {
        let _ = n.tx.send(ToNode::Assign(Assignment {
            generation: g.id,
            model: g.model.clone(),
            role: Role::Worker { mem_limit_bytes: m.share_bytes, ram_bytes: m.ram_bytes, head_peer, layers: worker_layers(&g.plan, g.model.head_bytes, node_id) },
        }));
    }
}

fn maybe_send_head(nodes: &HashMap<String, NodeEntry>, g: &mut Generation) {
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
    let Some(head) = nodes.get(g.plan.head()) else { return };
    let head_direct = head.hello.direct.is_some();
    let mut peers = Vec::with_capacity(g.plan.members.len() - 1);
    for m in g.plan.members.iter().skip(1) {
        let Some(n) = nodes.get(&m.node_id) else { return };
        peers.push(RpcPeer {
            node_id: m.node_id.clone(),
            direct: n
                .hello
                .direct
                .as_ref()
                .filter(|_| head_direct)
                .map(|d| format!("{}:{}", url_host(&d.host), d.port)),
            peer: n.hello.peer.clone(),
            devices: if m.ram_bytes > 0 { 2 } else { 1 },
            e2e: head.hello.e2e && n.hello.e2e,
        });
    }
    let _ = head.tx.send(ToNode::Assign(Assignment {
        generation: g.id,
        model: g.model.clone(),
        role: Role::Head { peers, split_bytes: split_per_device(&g.plan, g.model.head_bytes) },
    }));
    g.head_sent = true;
    info!(generation = g.id, head = %short(g.plan.head()), "Head assigned");
}

/// One entry per engine device: the head's GPU, then each worker's GPU
/// part and, when it lends RAM, its RAM part (POOL28).
/// The head's entry is its layers only: the `head_bytes` the model keeps
/// on the head's CPU are part of its share but not of the layer split.
/// The hub's order key from `HYVERK_HUB_ORDER_KEY` (POOL73). A hub
/// without it would send unsigned orders that every 0.1.37+ node refuses,
/// leaving the pool unable to place anything: it does not start, unless
/// `HYVERK_ALLOW_UNSIGNED_ORDERS=1` says so on purpose (a private pool).
fn order_key_from_env() -> Option<[u8; 32]> {
    let key = std::env::var("HYVERK_HUB_ORDER_KEY")
        .ok()
        .and_then(|h| hex::decode(h.trim()).ok())
        .and_then(|b| <[u8; 32]>::try_from(b).ok());
    if key.is_none() && !cfg!(test) && std::env::var("HYVERK_ALLOW_UNSIGNED_ORDERS").as_deref() != Ok("1") {
        panic!("HYVERK_HUB_ORDER_KEY is missing or malformed: nodes 0.1.37+ refuse unsigned orders (set HYVERK_ALLOW_UNSIGNED_ORDERS=1 only for a private pool)");
    }
    if let Some(k) = &key {
        let public = hyverk_pool::release::public_hex(k);
        if public != hyverk_pool::order::HUB_KEY_HEX {
            panic!("HYVERK_HUB_ORDER_KEY is not the key nodes trust ({})", hyverk_pool::order::HUB_KEY_HEX);
        }
    }
    key
}

/// Where `node` sits in its head's split (POOL71): the same split the head
/// gets, and the index of the worker's first device in it.
fn worker_layers(plan: &Plan, head_bytes: u64, node: &str) -> Option<hyverk_pool::protocol::WorkerLayers> {
    let mut device = 1u32;
    for m in plan.members.iter().skip(1) {
        let devices = if m.ram_bytes > 0 { 2 } else { 1 };
        if m.node_id == node {
            return Some(hyverk_pool::protocol::WorkerLayers {
                split_bytes: split_per_device(plan, head_bytes),
                first_device: device,
                devices,
            });
        }
        device += devices;
    }
    None
}

/// The head's place in its copy's split: device 0 (POOL71 phase 2).
fn head_layers(plan: &Plan, head_bytes: u64) -> hyverk_pool::protocol::WorkerLayers {
    hyverk_pool::protocol::WorkerLayers { split_bytes: split_per_device(plan, head_bytes), first_device: 0, devices: 1 }
}

fn split_per_device(plan: &Plan, head_bytes: u64) -> Vec<u64> {
    let mut split = Vec::with_capacity(plan.members.len() * 2);
    for (i, m) in plan.members.iter().enumerate() {
        if i == 0 {
            split.push(m.share_bytes.saturating_sub(head_bytes));
        } else if m.ram_bytes > 0 {
            split.push(m.share_bytes - m.ram_bytes);
            split.push(m.ram_bytes);
        } else {
            split.push(m.share_bytes);
        }
    }
    split
}

fn url_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// The address a per-address limit counts: IPv4 as is, IPv6 by its /64,
/// since one host or one home routes a whole /64 (audit ESC-7).
pub fn ip_group(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

/// A node's local network as placement compares it (POOL78): an opaque
/// label of its public address group, equal for machines behind one
/// router. Never the address itself: it shows in no page or log.
pub fn site_label(ip: IpAddr) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ip_group(ip).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// A node's measured ms per token as head, per model (POOL79).
fn head_ms_of(heads: &crate::linkbook::Heads, node_id: &str) -> Vec<(String, f64)> {
    heads.iter().filter(|((n, _), _)| n == node_id).map(|((_, m), h)| (m.clone(), h.ms_per_token)).collect()
}

/// Each online node's local network (POOL78): its address group's label,
/// with networks joined wherever a head measured a `lan` link between
/// them (one home on IPv4 and IPv6 is still one network).
fn effective_sites(inner: &Inner) -> HashMap<&str, String> {
    let mut parent: HashMap<String, String> = HashMap::new();
    fn root(parent: &HashMap<String, String>, mut s: String) -> String {
        while let Some(p) = parent.get(&s) {
            if *p == s {
                break;
            }
            s = p.clone();
        }
        s
    }
    for (worker, head) in &inner.lan_with {
        let (Some(w), Some(h)) = (inner.nodes.get(worker).and_then(|n| n.site()), inner.nodes.get(head).and_then(|n| n.site())) else { continue };
        let (a, b) = (root(&parent, w), root(&parent, h));
        if a != b {
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            parent.insert(hi, lo);
        }
    }
    inner.nodes.iter().filter_map(|(id, n)| n.site().map(|s| (id.as_str(), root(&parent, s)))).collect()
}

/// Public names of the local networks with two machines or more (POOL78):
/// node id -> "1", "2"..., networks numbered by their smallest node id so
/// the numbers hold while the same machines stay.
pub fn network_labels<'a>(nodes: impl Iterator<Item = (&'a str, Option<String>)>) -> HashMap<&'a str, String> {
    let mut by_site: std::collections::BTreeMap<String, Vec<&'a str>> = std::collections::BTreeMap::new();
    for (id, site) in nodes {
        if let Some(site) = site {
            by_site.entry(site).or_default().push(id);
        }
    }
    let mut groups: Vec<Vec<&'a str>> = by_site.into_values().filter(|g| g.len() >= 2).collect();
    for g in &mut groups {
        g.sort_unstable();
    }
    groups.sort_by(|a, b| a[0].cmp(b[0]));
    groups
        .into_iter()
        .enumerate()
        .flat_map(|(i, g)| g.into_iter().map(move |id| (id, (i + 1).to_string())))
        .collect()
}

/// The name a node shows in public: `node-` and the first six characters
/// of its key, never the name it sent.
pub fn public_alias(node_id: &str) -> String {
    format!("node-{}", &short(node_id)[..6.min(short(node_id).len())])
}

pub fn short(node_id: &str) -> &str {
    &node_id[..node_id.len().min(12)]
}

fn gib(bytes: u64) -> f64 {
    (bytes as f64 / hyverk_pool::GIB as f64 * 10.0).round() / 10.0
}

/// Machines earn the prompt tokens their cluster processed as well as the
/// ones it generated (POOL47). `HYVERK_EARN_PROMPT=0`
/// goes back to generated tokens only: see [`crate::credits::earned_tokens`].
fn earn_prompt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("HYVERK_EARN_PROMPT").is_ok_and(|v| matches!(v.trim(), "0" | "false" | "off")))
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A pause reason fit for the public dashboard: only the known ones, and
/// only while the node is not lending.
/// One more strike for `id` (POOL56); strikes older than the window go.
fn strike(inner: &mut Inner, id: &str, now: Instant, why: &str) {
    let s = inner.strikes.entry(id.to_string()).or_default();
    s.retain(|t| now.saturating_duration_since(*t) < STRIKE_WINDOW);
    s.push(now);
    let out = struck_out(&inner.strikes, id, now);
    warn!(node = %short(id), strikes = inner.strikes[id].len(), left_out = out, why, "Node struck");
}

/// Whether `id` broke copies often enough to stay out for now (POOL56).
fn struck_out(strikes: &HashMap<String, Vec<Instant>>, id: &str, now: Instant) -> bool {
    struck_out_left(strikes, id, now).is_some()
}

/// How long a struck-out node stays out from `now`, or None when it is in.
fn struck_out_left(strikes: &HashMap<String, Vec<Instant>>, id: &str, now: Instant) -> Option<Duration> {
    let s = strikes.get(id)?;
    let recent: Vec<&Instant> = s.iter().filter(|t| now.saturating_duration_since(**t) < STRIKE_WINDOW).collect();
    if recent.len() < 2 {
        return None;
    }
    let last = **recent.iter().max().unwrap();
    let doublings = (recent.len() - 2).min(8) as u32;
    let out = STRIKE_OUT_BASE.saturating_mul(1 << doublings).min(STRIKE_OUT_MAX);
    out.checked_sub(now.saturating_duration_since(last)).filter(|d| !d.is_zero())
}

/// The plain-words reason a machine is outside every copy (see `NodeInfo::why`).
fn outside_reason(n: &NodeEntryView, serving: bool, lenders: usize, left: Option<Duration>) -> Option<String> {
    if !n.lending {
        return Some(if n.paused { "paused by its owner's settings".into() } else { "collaboration is off on this machine".into() });
    }
    if let Some(d) = left {
        return Some(format!("left out after breaking copies; back in {} min", d.as_secs().div_ceil(60)));
    }
    if n.disk_short {
        return Some("needs free disk for the model".into());
    }
    if serving {
        return Some("reserve: the running copy does not need it".into());
    }
    if lenders < 2 {
        return Some("waiting for more machines".into());
    }
    Some("waiting for a place in the next copy".into())
}

struct NodeEntryView {
    lending: bool,
    paused: bool,
    disk_short: bool,
}

/// The worker of `g` whose link most likely dropped when its head aborted
/// (POOL56): one fed its share over the link because its disk is short,
/// else the one whose link waited longest per round trip in the head's
/// last report, else the only worker. None when nothing tells them apart.
fn likely_dropout(nodes: &HashMap<String, NodeEntry>, g: &Generation) -> Option<String> {
    let workers: Vec<&str> = g.plan.members.iter().skip(1).map(|m| m.node_id.as_str()).collect();
    if let [only] = workers.as_slice() {
        return Some(only.to_string());
    }
    if let Some(w) = workers.iter().find(|w| nodes.get(**w).is_some_and(|n| n.disk_short.is_some())) {
        return Some(w.to_string());
    }
    let links = &g.stats.as_ref()?.links;
    let per_wait = |w: &str| {
        links.iter().find(|l| l.node_id == w && l.waits > 0).map(|l| l.wait_ms as f64 / l.waits as f64)
    };
    let mut scored: Vec<(f64, &str)> = workers.iter().filter_map(|w| per_wait(w).map(|p| (p, *w))).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    match scored.as_slice() {
        // Only a clear outlier: half as slow again as the next one.
        [(worst, w), (next, _), ..] if *worst >= next * 1.5 => Some(w.to_string()),
        _ => None,
    }
}

fn pause_reason(lending: bool, reported: Option<&str>) -> Option<&'static str> {
    match reported {
        _ if lending => None,
        Some(PAUSE_ON_BATTERY) => Some(PAUSE_ON_BATTERY),
        Some(PAUSE_LOW_POWER) => Some(PAUSE_LOW_POWER),
        Some(hyverk_pool::protocol::PAUSE_MEMORY) => Some(hyverk_pool::protocol::PAUSE_MEMORY),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyverk_pool::budget::HostMemory;
    use hyverk_pool::catalog::ModelFile;
    use hyverk_pool::identity::NodeKey;
    use hyverk_pool::protocol::DirectRpc;
    use hyverk_pool::GIB;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    fn catalog() -> Catalog {
        Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40)]).unwrap()
    }

    fn spec(id: &str, rank: u32, weights: u64) -> ModelSpec {
        ModelSpec {
            id: id.into(),
            name: id.into(),
            rank,
            license: "MIT".into(),
            params_total_b: 1.0,
            params_active_b: 1.0,
            context: 4096,
            parallel: 2,
            overhead_pct: 0,
            head_bytes: 0,
            head_mapped_bytes: 0,
            min_engine_build: 0,
            files: vec![ModelFile {
                name: format!("{id}.gguf"),
                bytes: weights * GIB,
                sha256: "0".repeat(64),
                urls: vec![],
            }],
        }
    }

    fn hub_with(cfg: PoolConfig) -> Arc<PoolHub> {
        Arc::new(PoolHub::new(catalog(), cfg))
    }

    fn hub(upgrade_after: Duration) -> Arc<PoolHub> {
        hub_with(PoolConfig { upgrade_after, ..PoolConfig::default() })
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

    fn hello(key: &NodeKey, nonce: &str, name: &str, budget_gib: u64) -> Hello {
        Hello {
            // Test nodes run the patched engine: they may head any model
            // (a stock node is tested apart).
            caps: Some(hyverk_pool::protocol::HostCaps { share_only_head: Some(true), ..Default::default() }),
            lease: None,
            wallet: None,
            e2e: false,
            protocol: PROTOCOL_VERSION,
            node_id: key.node_id(),
            sig: key.sign_hello(nonce),
            name: name.into(),
            version: "test".into(),
            os: "macos".into(),
            host: HostMemory { total_ram_bytes: 48 * GIB, accelerator: Accelerator::AppleUnified },
            budget_bytes: budget_gib * GIB,
            lending: true,
            direct: None,
            cached_models: vec![],
            peer: None,
            paused: None,
            ram_budget_bytes: None,
            running: None,
        }
    }

    fn join_from(hub: &PoolHub, name: &str, budget_gib: u64, ip: Option<IpAddr>) -> Result<FakeNode, String> {
        let key = NodeKey::generate();
        let (tx, rx) = unbounded_channel();
        let session = hub.admit("nonce-1", hello(&key, "nonce-1", name, budget_gib), ip, tx)?;
        Ok(FakeNode { key, rx, session })
    }

    /// POOL78: machines behind one public address show as one local
    /// network on the dashboard (a number, never the address), and a copy
    /// made only of them says so. Negative controls: a machine alone on
    /// its address and one with no address get no network; a copy that
    /// spans addresses has no `local_network`.
    #[test]
    fn machines_behind_one_router_show_as_one_local_network() {
        let hub = hub_with(pair_cfg());
        let home: IpAddr = "192.0.2.10".parse().unwrap();
        let a = join_from(&hub, "a", 23, Some(home)).unwrap();
        let b = join_from(&hub, "b", 23, Some(home)).unwrap();
        let far = join_from(&hub, "far", 23, Some("198.51.100.7".parse().unwrap())).unwrap();
        let none = join(&hub, "none", 23);
        let st = hub.stats();
        let net = |n: &FakeNode| st.nodes.iter().find(|x| n.id().starts_with(&x.id)).and_then(|x| x.network.clone());
        assert_eq!(net(&a), Some("1".into()));
        assert_eq!(net(&b), Some("1".into()));
        assert_eq!(net(&far), None);
        assert_eq!(net(&none), None);
        let json = serde_json::to_string(&st).unwrap();
        assert!(!json.contains("192.0.2.10"), "the address never shows");
        let c = &st.clusters[0];
        assert_eq!(c.machines, 2);
        assert_eq!(c.local_network.as_deref(), Some("1"), "the first copy is the home pair");

        let mixed = hub_with(pair_cfg());
        join_from(&mixed, "p", 23, Some(home)).unwrap();
        join_from(&mixed, "q", 23, Some("198.51.100.7".parse().unwrap())).unwrap();
        assert_eq!(mixed.stats().clusters[0].local_network, None, "a copy across networks is not local");
    }

    fn join(hub: &PoolHub, name: &str, budget_gib: u64) -> FakeNode {
        join_from(hub, name, budget_gib, None).expect("admitted")
    }

    fn assignment(msgs: &[ToNode]) -> Option<&Assignment> {
        msgs.iter().find_map(|m| match m {
            ToNode::Assign(a) => Some(a),
            _ => None,
        })
    }

    /// Assignment for generation `gen`, ignoring earlier generations.
    fn in_gen(msgs: &[ToNode], gen: u64) -> Option<&Assignment> {
        msgs.iter().rev().find_map(|m| match m {
            ToNode::Assign(a) if a.generation == gen => Some(a),
            _ => None,
        })
    }

    /// Two nodes, `mid` model split across them, worker ready, head ready.
    fn serving_pair(hub: &Arc<PoolHub>) -> (FakeNode, FakeNode, u64) {
        let mut x = join(hub, "x", 23);
        let mut y = join(hub, "y", 23);
        let gen = hub.status().generation.unwrap();
        let x_is_worker = in_gen(&x.drain(), gen).is_some();
        y.drain();
        let (mut head, worker) = if x_is_worker { (y, x) } else { (x, y) };
        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        head.drain();
        hub.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        (head, worker, gen)
    }

    /// POOL46, standard §27: the agent answers whenever
    /// two machines can run the model. A probe with no credentials always
    /// gets 401 (the route exists; never 503 for it). With no machines a
    /// signed caller gets 503 at once and is granted nothing. While a copy
    /// forms, a signed call waits and is let in when it serves (wake, not
    /// fail). Negative controls: one machine short of the model is 503
    /// without waiting; a copy that never comes back times out to 503.
    #[tokio::test]
    async fn the_agent_answers_whenever_two_machines_can_run_the_model() {
        use crate::agent::{admit_within, ASK_PATH, SIG_HEADER};
        use axum::body::Body;
        use axum::http::{HeaderMap, StatusCode};
        let hub = hub_with(pair_cfg());
        let (_tx, feed) = tokio::sync::watch::channel::<Arc<str>>("{}".into());
        let s = crate::AppState { hub: hub.clone(), relay: hub.relay.clone(), feed };
        let caller = NodeKey::generate();
        let ip = Some("192.0.2.77".parse().unwrap());
        let signed = || {
            let mut h = HeaderMap::new();
            h.insert(SIG_HEADER, caller.meshkore_sig("POST", ASK_PATH, b"{}", unix_now()).parse().unwrap());
            h
        };
        let short = Duration::from_millis(300);
        let status = |r: Result<_, axum::response::Response>| r.map(|_: (String, crate::credits::KeyPlan, axum::body::Bytes)| ()).map_err(|r| r.status());

        // No machines.
        assert!(!hub.is_available());
        assert_eq!(status(admit_within(&s, &HeaderMap::new(), ip, ASK_PATH, Body::from("{}"), short).await), Err(StatusCode::UNAUTHORIZED), "the probe sees the route");
        let t = std::time::Instant::now();
        assert_eq!(status(admit_within(&s, &signed(), ip, ASK_PATH, Body::from("{}"), Duration::from_secs(30)).await), Err(StatusCode::SERVICE_UNAVAILABLE));
        assert!(t.elapsed() < Duration::from_secs(2), "no wait when the machines are not there");
        assert!(!hub.ledger.has_account(&caller.node_id()), "nothing is granted while no machines can serve");

        // One machine: still short of a pair.
        let mut x = join(&hub, "x", 23);
        assert!(!hub.is_available(), "one machine cannot hold the copy (negative control)");

        // Two machines: the copy forms; a call waits for it and gets in.
        let mut y = join(&hub, "y", 23);
        assert!(hub.is_available() && !hub.is_serving());
        let gen = hub.status().generation.unwrap();
        let (hx, hy) = (x.id(), y.id());
        x.drain();
        y.drain();
        let h2 = hub.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            for id in [hx, hy] {
                h2.on_message(&id, ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
            }
        });
        assert_eq!(status(admit_within(&s, &signed(), ip, ASK_PATH, Body::from("{}"), Duration::from_secs(10)).await), Ok(()));
        assert!(hub.is_serving());
        assert_eq!(hub.ledger.balance(&caller.node_id()).balance, crate::agent::POLICY.credits as i64);
        assert_eq!(status(admit_within(&s, &HeaderMap::new(), ip, ASK_PATH, Body::from("{}"), short).await), Err(StatusCode::UNAUTHORIZED));
    }

    /// A copy that is available but never serves within the wait gives 503
    /// (negative control for the wake: the wait is bounded).
    #[tokio::test]
    async fn a_wake_that_never_comes_ends_in_503() {
        use crate::agent::{admit_within, ASK_PATH, SIG_HEADER};
        use axum::body::Body;
        use axum::http::{HeaderMap, StatusCode};
        let hub = hub_with(pair_cfg());
        let (_tx, feed) = tokio::sync::watch::channel::<Arc<str>>("{}".into());
        let s = crate::AppState { hub: hub.clone(), relay: hub.relay.clone(), feed };
        let _x = join(&hub, "x", 23);
        let _y = join(&hub, "y", 23);
        assert!(hub.is_available() && !hub.is_serving());
        let caller = NodeKey::generate();
        let mut h = HeaderMap::new();
        h.insert(SIG_HEADER, caller.meshkore_sig("POST", ASK_PATH, b"{}", unix_now()).parse().unwrap());
        let r = admit_within(&s, &h, Some("192.0.2.78".parse().unwrap()), ASK_PATH, Body::from("{}"), Duration::from_millis(400)).await;
        assert_eq!(r.map(|_| ()).map_err(|r| r.status()), Err(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[test]
    fn rejects_bad_signature_wrong_protocol_and_bad_fields() {
        let hub = hub(Duration::ZERO);
        let key = NodeKey::generate();
        let (tx, _rx) = unbounded_channel();
        let mut h = hello(&key, "a", "x", 1);
        assert!(hub.admit("b", h.clone(), None, tx.clone()).is_err());
        h.protocol = 99;
        assert!(hub.admit("a", h, None, tx.clone()).is_err());
        let mut h = hello(&key, "a", "x", 1);
        h.name = "\u{7}bell".into();
        assert!(hub.admit("a", h, None, tx.clone()).is_err());
        let mut h = hello(&key, "a", "x", 1);
        h.cached_models = vec!["m".into(); 65];
        assert!(hub.admit("a", h, None, tx).is_err());
    }

    #[test]
    fn caps_nodes_per_address() {
        let hub = hub_with(PoolConfig { max_nodes_per_ip: 2, ..PoolConfig::default() });
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        assert!(join_from(&hub, "a", 1, Some(ip)).is_ok());
        assert!(join_from(&hub, "b", 1, Some(ip)).is_ok());
        assert!(join_from(&hub, "c", 1, Some(ip)).is_err());
        assert!(join_from(&hub, "d", 1, Some("203.0.113.8".parse().unwrap())).is_ok());
    }

    #[test]
    fn single_node_becomes_head_and_serves() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let msgs = a.drain();
        assert!(matches!(msgs[0], ToNode::Welcome { .. }));
        let asg = assignment(&msgs).expect("head assignment");
        let Role::Head { peers, split_bytes } = &asg.role else { panic!("expected head") };
        assert!(peers.is_empty());
        assert_eq!(split_bytes, &vec![20 * GIB]);
        assert_eq!(hub.route(&a.id()), Err(RouteError::NotServing));

        hub.on_message(&a.id(), ToCoordinator::Engine { generation: asg.generation, state: EngineState::Ready });
        let route = hub.route(&a.id()).unwrap();
        assert_eq!(route.head, a.id());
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

    /// POOL27: a member whose session drops keeps its cluster for the grace
    /// period and gets its assignment again when it reconnects. Negative
    /// control: with no grace the cluster is released at once.
    #[test]
    fn a_member_that_reconnects_keeps_its_cluster() {
        for grace in [Duration::from_secs(90), Duration::ZERO] {
            let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, reconnect_grace: grace, ..PoolConfig::default() });
            let (_head, worker, gen) = serving_pair(&hub);
            hub.disconnect(&worker.id(), worker.session);
            let kept = hub.status().generation == Some(gen);
            assert_eq!(kept, !grace.is_zero());
            if grace.is_zero() {
                continue;
            }
            let (tx, mut rx) = unbounded_channel();
            hub.admit("nonce-2", hello(&worker.key, "nonce-2", "w", 23), None, tx).unwrap();
            let mut msgs = vec![];
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
            assert!(in_gen(&msgs, gen).is_some(), "the same generation is handed back");
            assert_eq!(hub.status().generation, Some(gen));
        }
    }

    /// POOL27: our relay serves pool members only, and only while connected.
    #[test]
    fn relay_serves_connected_members_only() {
        let hub = hub_with(PoolConfig { p2p_links: false, ..PoolConfig::default() });
        let key = NodeKey::generate();
        let (tx, _rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-1", "x", 23);
        let id = "ab".repeat(32);
        h.peer = Some(format!("{{\"id\":\"{id}\",\"addrs\":[]}}"));
        let session = hub.admit("nonce-1", h, None, tx).unwrap();
        assert!(hub.relay_allowed(&id), "even with p2p addresses withheld");
        assert!(hub.relay_allowed(&id.to_uppercase()));
        // Negative controls: a stranger, an empty header, a node that left.
        assert!(!hub.relay_allowed(&"cd".repeat(32)));
        assert!(!hub.relay_allowed(""));
        hub.disconnect(&key.node_id(), session);
        assert!(!hub.relay_allowed(&id));
    }

    /// POOL54: a restarted hub keeps the relay open to the nodes the last
    /// one had, before they say hello again, so a copy whose RPC link rides
    /// the relay survives a deploy. Negative controls: a hub without the
    /// history refuses them (what took the pool down), a stranger stays out,
    /// and a reconnect does not rewrite the file.
    #[test]
    fn the_relay_stays_open_to_known_nodes_through_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("links.json");
        let id = "ab".repeat(32);
        let first = hub_with(PoolConfig { links_file: Some(file.clone()), ..PoolConfig::default() });
        let key = NodeKey::generate();
        let (tx, _rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-1", "x", 23);
        h.peer = Some(format!("{{\"id\":\"{id}\",\"addrs\":[]}}"));
        first.admit("nonce-1", h, None, tx).unwrap();
        first.flush_links();
        assert!(file.is_file(), "the relay id is saved");
        let (tx, _rx2) = unbounded_channel();
        let mut h = hello(&key, "nonce-2", "x", 23);
        h.peer = Some(format!("{{\"id\":\"{id}\",\"addrs\":[]}}"));
        first.admit("nonce-2", h, None, tx).unwrap();
        assert!(!first.inner.lock().unwrap().links_dirty, "a reconnect saves nothing new");

        let restarted = hub_with(PoolConfig { links_file: Some(file.clone()), ..PoolConfig::default() });
        assert!(restarted.relay_allowed(&id), "known node admitted before its hello");
        assert!(!restarted.relay_allowed(&"cd".repeat(32)));
        let blind = hub_with(PoolConfig::default());
        assert!(!blind.relay_allowed(&id), "without the history the relay refuses it");
        // The first hub to keep a history starts with none: it stays open
        // for a short while so that deploy does not cut live links.
        let first_time = hub_with(PoolConfig { links_file: Some(dir.path().join("none.json")), ..PoolConfig::default() });
        assert!(first_time.relay_allowed(&"cd".repeat(32)));
        first_time.inner.lock().unwrap().relay_open_until = Some(Instant::now());
        assert!(!first_time.relay_allowed(&"cd".repeat(32)), "and only for that while");
    }

    /// POOL27: a node whose network refused the model source is left out for
    /// hours, not five minutes. Negative control: any other failure with the
    /// same short cooldown lets it straight back in.
    #[test]
    fn a_blocked_source_benches_the_node_for_long() {
        for (detail, back) in [("x.gguf: model source blocked by this network (HTTP 403)", false), ("engine crashed", true)] {
            let hub = hub_with(PoolConfig {
                upgrade_after: Duration::ZERO,
                failure_cooldown: Duration::ZERO,
                blocked_cooldown: Duration::from_secs(3600),
                ..PoolConfig::default()
            });
            let mut x = join(&hub, "x", 23);
            let mut y = join(&hub, "y", 23);
            let gen = hub.status().generation.unwrap();
            let worker = if in_gen(&x.drain(), gen).is_some() { x.id() } else { y.drain(); y.id() };
            hub.on_message(&worker, ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: detail.into() } });
            // The failed node is back in the next plan only after a short pause.
            assert_eq!(hub.status().members == 2, back, "{detail}");
        }
    }

    /// POOL27: with p2p links off the hub hands out no iroh address, so
    /// RPC goes through its own relay. Negative control: on, it does.
    #[test]
    fn p2p_off_keeps_rpc_on_the_hub_relay() {
        for p2p_links in [true, false] {
            let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, p2p_links, ..PoolConfig::default() });
            let mut nodes: Vec<FakeNode> = ["x", "y"]
                .iter()
                .map(|n| {
                    let key = NodeKey::generate();
                    let (tx, rx) = unbounded_channel();
                    let mut h = hello(&key, "nonce-1", n, 23);
                    h.peer = Some(format!("{{\"id\":\"{n}\"}}"));
                    let session = hub.admit("nonce-1", h, None, tx).unwrap();
                    FakeNode { key, rx, session }
                })
                .collect();
            let gen = hub.status().generation.unwrap();
            let worker = nodes.iter_mut().find_map(|n| in_gen(&n.drain(), gen).cloned()).expect("a worker");
            let Role::Worker { head_peer, .. } = worker.role else { panic!("expected worker") };
            assert_eq!(head_peer.is_some(), p2p_links);
        }
    }

    /// POOL28: a PC lends RAM next to its GPU. Its worker share gets a RAM
    /// part only for what the GPUs cannot hold, and the head numbers both of
    /// its devices. Negative controls: the same PC without RAM, or a head
    /// that predates two-device workers, and the bigger model does not fit.
    #[test]
    fn ram_next_to_the_gpu_fits_a_bigger_model() {
        // (mac knows two devices, pc lends RAM) -> model served
        for (mac_new, pc_ram, model) in [(true, Some(12), "mid"), (true, Some(0), "small"), (false, Some(12), "small")] {
            let hub = hub(Duration::ZERO);
            let join_with = |name: &str, budget_gib: u64, edit: &dyn Fn(&mut Hello)| {
                let key = NodeKey::generate();
                let (tx, rx) = unbounded_channel();
                let mut h = hello(&key, "nonce-1", name, budget_gib);
                edit(&mut h);
                let session = hub.admit("nonce-1", h, None, tx).unwrap();
                FakeNode { key, rx, session }
            };
            let mut mac = join_with("mac", 30, &|h| h.ram_budget_bytes = mac_new.then_some(0));
            let mut pc = join_with("pc", 7, &|h| {
                h.host = HostMemory { total_ram_bytes: 32 * GIB, accelerator: Accelerator::Cuda { vram_bytes: 8 * GIB } };
                h.ram_budget_bytes = pc_ram.map(|g| g * GIB);
            });

            let status = hub.status();
            assert_eq!(status.model_id.as_deref(), Some(model), "mac_new={mac_new} pc_ram={pc_ram:?}");
            if model != "mid" {
                continue;
            }
            let gen = status.generation.unwrap();
            let worker = in_gen(&pc.drain(), gen).cloned().expect("the PC is the worker");
            let Role::Worker { mem_limit_bytes, ram_bytes, .. } = worker.role else { panic!("expected worker") };
            assert_eq!((mem_limit_bytes, ram_bytes), (10 * GIB, 3 * GIB));
            assert_eq!(hub.stats().lent_bytes, 49 * GIB);

            mac.drain();
            hub.on_message(&pc.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
            let head = in_gen(&mac.drain(), gen).cloned().expect("the Mac is the head");
            let Role::Head { peers, split_bytes } = head.role else { panic!("expected head") };
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0].devices, 2);
            assert_eq!(split_bytes, vec![30 * GIB, 7 * GIB, 3 * GIB]);
        }
    }

    /// A worker's node crashed and came back: its engine starts again while
    /// the head still holds the old RPC session. The copy is reformed.
    /// Negative control: a worker that comes back with its engine still
    /// ready (POOL27 grace) keeps the copy.
    #[test]
    fn a_worker_engine_restart_reforms_the_copy() {
        for (state, reformed) in [(EngineState::Starting, true), (EngineState::Ready, false)] {
            let hub = hub(Duration::ZERO);
            let (_head, worker, gen) = serving_pair(&hub);
            assert_eq!(hub.status().generation, Some(gen));
            hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: state.clone() });
            let now = hub.status().generation;
            assert_eq!(now != Some(gen), reformed, "{state:?}");
            if reformed {
                assert!(now.is_some(), "a new copy forms right away");
            }
        }
    }

    /// Bring every generation that is forming to serving: workers report
    /// ready, then the head. Returns the serving generation.
    fn bring_up(hub: &Arc<PoolHub>, nodes: &mut [FakeNode]) -> Option<u64> {
        let gen = hub.status().generation?;
        let mut head = None;
        for n in nodes.iter_mut() {
            match n.drain().iter().rev().find_map(|m| match m {
                ToNode::Assign(a) if a.generation == gen => Some(a.role.clone()),
                _ => None,
            }) {
                Some(Role::Worker { .. }) => {
                    hub.on_message(&n.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready })
                }
                Some(Role::Head { .. }) => head = Some(n.id()),
                None => {}
            }
        }
        let head = head.or_else(|| {
            // The head is assigned only once its workers are ready.
            nodes.iter_mut().find_map(|n| in_gen(&n.drain(), gen).filter(|a| matches!(a.role, Role::Head { .. })).map(|_| n.id()))
        })?;
        hub.on_message(&head, ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        hub.is_serving().then_some(gen)
    }

    /// Every forming copy to serving: workers ready, then each head once
    /// it is assigned. A few rounds cover copies formed by the first ones.
    fn bring_up_all(hub: &Arc<PoolHub>, nodes: &mut [FakeNode]) {
        for _ in 0..4 {
            let mut heads = Vec::new();
            for n in nodes.iter_mut() {
                for m in n.drain() {
                    if let ToNode::Assign(a) = m {
                        match a.role {
                            Role::Worker { .. } => hub.on_message(&n.id(), ToCoordinator::Engine { generation: a.generation, state: EngineState::Ready }),
                            Role::Head { .. } => heads.push((n.id(), a.generation)),
                        }
                    }
                }
            }
            for (h, g) in heads {
                hub.on_message(&h, ToCoordinator::Engine { generation: g, state: EngineState::Ready });
            }
        }
    }

    /// A serving pair on one hub: each node's key and the assignment its
    /// engine runs, as it would report them to the next hub.
    fn pair_cfg() -> PoolConfig {
        PoolConfig {
            upgrade_after: Duration::from_secs(3600),
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            ..PoolConfig::default()
        }
    }

    fn live_pair() -> (NodeKey, Assignment, NodeKey, Assignment) {
        let hub = hub_with(pair_cfg());
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        let gen = hub.status().generation.unwrap();
        let (xm, ym) = (x.drain(), y.drain());
        let (mut head, worker, wa) = match in_gen(&xm, gen) {
            Some(a) => (y, x, a.clone()),
            None => (x, y, in_gen(&ym, gen).unwrap().clone()),
        };
        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        let ha = in_gen(&head.drain(), gen).unwrap().clone();
        assert!(matches!(ha.role, Role::Head { .. }));
        (head.key, ha, worker.key, wa)
    }

    /// A hub restarted after the one that handed `generation` out.
    fn restarted_hub(cfg: PoolConfig, generation: u64) -> Arc<PoolHub> {
        let hub = hub_with(cfg);
        {
            let mut inner = hub.inner.lock().unwrap();
            inner.first_generation = generation + 1;
            inner.next_generation = generation + 1;
        }
        hub
    }

    fn rejoin(hub: &PoolHub, key: NodeKey, name: &str, running: Option<Assignment>) -> FakeNode {
        let (tx, rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-r", name, 23);
        h.running = running.map(|assignment| hyverk_pool::protocol::Running { assignment, ready: true });
        let session = hub.admit("nonce-r", h, None, tx).expect("admitted");
        FakeNode { key, rx, session }
    }

    fn released(msgs: &[ToNode], gen: u64) -> bool {
        msgs.iter().any(|m| matches!(m, ToNode::Release { generation } if *generation == gen))
    }

    /// A model that keeps part of itself on the head (Qwen3.8's n-gram
    /// table): the head's split entry is its layers only, and adopting the
    /// cluster after a restart gives the head its whole share back.
    /// Negative control: a split that counts the table as layers is a plan
    /// that does not match, so it is not adopted.
    #[test]
    fn head_bytes_stay_out_of_the_split_and_come_back_on_adoption() {
        use hyverk_pool::placement::Member;
        use hyverk_pool::protocol::{Running, RpcPeer};
        let mut model = catalog().get("mid").unwrap().clone();
        model.head_bytes = 25 * GIB;
        let catalog = Catalog::from_models(vec![model.clone()]).unwrap();
        let plan = Plan {
            model_id: "mid".into(),
            members: vec![
                Member { node_id: "h".into(), share_bytes: 30 * GIB, ram_bytes: 0 },
                Member { node_id: "w".into(), share_bytes: 15 * GIB, ram_bytes: 5 * GIB },
            ],
        };
        let split = split_per_device(&plan, model.head_bytes);
        assert_eq!(split, vec![5 * GIB, 10 * GIB, 5 * GIB]);

        let adopt = |split: Vec<u64>| {
            let head = Assignment {
                generation: 7,
                model: model.clone(),
                role: Role::Head {
                    peers: vec![RpcPeer { node_id: "w".into(), direct: None, peer: None, devices: 2, e2e: false }],
                    split_bytes: split,
                },
            };
            let worker = Assignment {
                generation: 7,
                model: model.clone(),
                role: Role::Worker { mem_limit_bytes: 15 * GIB, ram_bytes: 5 * GIB, head_peer: None, layers: None },
            };
            let a = Adoption {
                since: Instant::now(),
                reports: [
                    ("h".to_string(), Running { assignment: head, ready: true }),
                    ("w".to_string(), Running { assignment: worker, ready: true }),
                ]
                .into(),
            };
            adoptable(&a, &catalog).unwrap()
        };
        assert_eq!(adopt(split).unwrap(), plan);
        let blind = split_per_device(&plan, 0);
        assert_ne!(adopt(blind).ok(), Some(plan));
    }

    /// INT-2 phase 3: after a restart the hub adopts the cluster its members
    /// still run, as it runs: same generation, same assignment back (the
    /// nodes keep their engines), serving at once, and new ids above it.
    #[test]
    fn a_restarted_hub_adopts_a_live_cluster() {
        let (hk, ha, wk, wa) = live_pair();
        let gen = ha.generation;
        let hub = restarted_hub(pair_cfg(), gen);
        let mut w = rejoin(&hub, wk, "w", Some(wa.clone()));
        assert!(!hub.has_clusters(), "the worker alone is not a cluster, and it waits out of placement");
        assert!(assignment(&w.drain()).is_none_or(|a| *a == wa));
        let mut h = rejoin(&hub, hk, "h", Some(ha.clone()));
        assert!(hub.is_serving(), "adopted: serving without a reload");
        assert_eq!(hub.status().generation, Some(gen));
        assert_eq!(assignment(&h.drain()), Some(&ha), "the head gets its own assignment back");
        assert_eq!(assignment(&w.drain()), Some(&wa));
        // New copies get ids above the adopted one.
        let mut more = vec![join(&hub, "c", 23), join(&hub, "d", 23)];
        bring_up_all(&hub, &mut more);
        let ids: Vec<u64> = hub.inner.lock().unwrap().clusters.iter().map(|g| g.id).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(|&g| g >= gen) && ids.iter().any(|&g| g > gen), "{ids:?}");
    }

    /// Negative controls: reports that disagree (a worker share that is not
    /// the head's split, an engine not ready), or an id this hub handed out
    /// itself, are not adopted: the reporters are released and the pool
    /// forms a new generation.
    #[test]
    fn inconsistent_reports_are_not_adopted() {
        for case in ["share", "not_ready", "own_id"] {
            let (hk, ha, wk, mut wa) = live_pair();
            let gen = ha.generation;
            let cfg = pair_cfg();
            let hub = if case == "own_id" { hub_with(cfg) } else { restarted_hub(cfg, gen) };
            if case == "own_id" {
                let mut inner = hub.inner.lock().unwrap();
                inner.first_generation = gen;
                inner.next_generation = gen + 1;
            }
            if case == "share" {
                if let Role::Worker { mem_limit_bytes, .. } = &mut wa.role {
                    *mem_limit_bytes += 1;
                }
            }
            let (tx, rx) = unbounded_channel();
            let mut hw = hello(&wk, "n", "w", 23);
            hw.running = Some(hyverk_pool::protocol::Running { assignment: wa.clone(), ready: case != "not_ready" });
            let s = hub.admit("n", hw, None, tx).unwrap();
            let mut w = FakeNode { key: wk, rx, session: s };
            let mut h = rejoin(&hub, hk, "h", Some(ha.clone()));
            let (hm, wm) = (h.drain(), w.drain());
            assert!(released(&hm, gen) && released(&wm, gen), "{case}: both stop the old engine");
            let now = hub.status().generation;
            assert!(now.is_some() && now != Some(gen), "{case}: a new generation forms instead");
        }
    }

    /// While a live cluster waits for its members, they stay out of
    /// placement; once the window runs out they are released and placed
    /// again. Negative control: before the window, no new copy takes them.
    #[test]
    fn an_adoption_that_never_completes_gives_its_members_back() {
        let (hk, ha, _wk, _wa) = live_pair();
        let gen = ha.generation;
        let hub = restarted_hub(
            PoolConfig { adopt_window: Duration::from_secs(3600), ..pair_cfg() },
            gen,
        );
        let mut h = rejoin(&hub, hk, "h", Some(ha.clone()));
        let _z = join(&hub, "z", 23);
        hub.tick();
        assert!(!hub.has_clusters(), "the head waits for its worker and is not placed");
        assert!(!released(&h.drain(), gen));
        hub.inner.lock().unwrap().adopting.get_mut(&gen).unwrap().since = Instant::now() - Duration::from_secs(3601);
        hub.tick();
        assert!(released(&h.drain(), gen), "window over: the old engine stops");
        assert!(hub.has_clusters(), "and the head is placed again");
    }

    /// POOL75 S4: two machines outside any copy ask at once: one turn at a
    /// time. S11: a turn that never completes expires and frees the next.
    /// Negative control: without the expiry the second waits.
    #[test]
    fn one_update_turn_at_a_time_and_a_stuck_one_expires() {
        let hub = hub_with(pair_cfg());
        let _pair = serving_pair(&hub);
        let mut a = join(&hub, "a", 1);
        let mut b = join(&hub, "b", 1);
        let ask = |n: &mut FakeNode| {
            hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
            lease(n)
        };
        assert_eq!(ask(&mut a), Some(true));
        assert_eq!(ask(&mut b), Some(false), "a is restarting");
        hub.inner.lock().unwrap().leases.insert(a.id(), Instant::now() - LEASE_ACTIVE + Duration::from_secs(5));
        assert_eq!(ask(&mut b), Some(false), "negative control: not expired yet");
        hub.inner.lock().unwrap().leases.insert(a.id(), Instant::now() - LEASE_ACTIVE - Duration::from_secs(1));
        assert_eq!(ask(&mut b), Some(true), "a's turn expired");
    }

    /// Production, 2026-12-02: a machine already back on the release held
    /// its turn for the full 15 minutes, and the next machine waited. A
    /// machine running the version asked for has finished its turn, also
    /// when it says so in a Hello after a restart. Negative control: while
    /// it still runs the old version, the next one waits.
    #[test]
    fn a_machine_back_on_the_release_frees_the_turn() {
        let hub = hub_with(pair_cfg());
        let _pair = serving_pair(&hub);
        let mut a = join(&hub, "a", 1);
        let mut b = join(&hub, "b", 1);
        let ask = |n: &mut FakeNode| {
            hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
            lease(n)
        };
        assert_eq!(ask(&mut a), Some(true));
        assert_eq!(ask(&mut b), Some(false), "negative control: a still runs the old version");
        hub.inner.lock().unwrap().nodes.get_mut(&a.id()).unwrap().hello.version = "0.1.38".into();
        assert_eq!(ask(&mut b), Some(true), "a is back on 0.1.38: b's turn");
    }

    /// POOL75 S5: the protected machine is never the first of a release and
    /// never in the canary list; once another machine runs the version, it
    /// may go. Negative control: an unprotected machine may go first.
    #[test]
    fn the_protected_machine_updates_last() {
        let key = NodeKey::generate();
        let id = key.node_id();
        let hub = hub_with(PoolConfig { protected: vec![id[..12].to_string()], ..pair_cfg() });
        let (tx, rx) = unbounded_channel();
        let session = hub.admit("n", hello(&key, "n", "work-mac", 23), None, tx).unwrap();
        let mut work = FakeNode { key, rx, session };
        let mut other = join(&hub, "other", 23);
        hub.inner.lock().unwrap().clusters.clear();
        let ask = |n: &mut FakeNode| {
            hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
            let g = lease(n);
            hub.inner.lock().unwrap().leases.clear();
            g
        };
        assert_eq!(ask(&mut work), Some(false), "never first");
        assert_eq!(ask(&mut other), Some(true), "negative control: another goes first");
        hub.inner.lock().unwrap().nodes.get_mut(&other.id()).unwrap().hello.version = "0.1.38".into();
        assert_eq!(ask(&mut work), Some(true), "after another runs it");
        // The canary list drops a protected prefix (from_env).
        std::env::set_var("HYVERK_POOL_PROTECTED", &id[..12]);
        std::env::set_var("HYVERK_UPDATE_ONLY", format!("{},{}", &id[..12], &other.id()[..12]));
        std::env::set_var("HYVERK_ALLOW_UNSIGNED_ORDERS", "1");
        let cfg = PoolConfig::from_env();
        std::env::remove_var("HYVERK_POOL_PROTECTED");
        std::env::remove_var("HYVERK_UPDATE_ONLY");
        assert_eq!(cfg.update_only, Some(vec![other.id()[..12].to_string()]));
    }

    /// POOL75 S9: a hub that restarts mid-rollout learns the outstanding
    /// turn back from the node's Hello and grants no second one. Negative
    /// control: a Hello without it leaves the hub free to grant.
    #[test]
    fn a_turn_survives_a_hub_restart() {
        for held in [true, false] {
            let hub = hub_with(pair_cfg());
            let key = NodeKey::generate();
            let (tx, _rx) = unbounded_channel();
            let mut h = hello(&key, "n", "restarting", 23);
            if held {
                h.lease = Some(hyverk_pool::protocol::HeldLease { version: "0.1.38".into(), age_secs: 30 });
            }
            hub.admit("n", h, None, tx).unwrap();
            let mut b = join(&hub, "b", 23);
            hub.inner.lock().unwrap().clusters.clear();
            hub.on_message(&b.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
            assert_eq!(lease(&mut b), Some(!held), "held {held}");
        }
    }

    /// A canary release: only the listed machine gets its update turn.
    /// Negative control: without the list, the other one gets it too.
    #[test]
    fn a_canary_list_holds_every_other_update() {
        for listed in [true, false] {
            let key = NodeKey::generate();
            let only = listed.then(|| vec![key.node_id()[..12].to_string()]);
            let hub = hub_with(PoolConfig { update_only: only, ..pair_cfg() });
            let (tx, rx) = unbounded_channel();
            let session = hub.admit("n", hello(&key, "n", "canary", 23), None, tx).unwrap();
            let mut canary = FakeNode { key, rx, session };
            let mut other = join(&hub, "other", 23);
            // Out of any copy: only the list decides.
            hub.inner.lock().unwrap().clusters.clear();
            let lease = |n: &mut FakeNode| {
                n.drain();
                hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "9.9.9".into() });
                let granted = n.drain().iter().any(|m| matches!(m, ToNode::UpdateLease { granted: true, .. }));
                hub.inner.lock().unwrap().leases.clear();
                granted
            };
            assert!(lease(&mut canary), "listed {listed}");
            assert_eq!(lease(&mut other), !listed, "listed {listed}");
        }
    }

    /// A node without the patched engine never heads
    /// a model it does not hold whole; with the file on disk it may.
    /// Negative control: two stock nodes without the file form nothing.
    #[test]
    fn a_stock_node_heads_only_a_model_on_its_disk() {
        let hub = hub_with(pair_cfg());
        let mut a = join(&hub, "a", 23);
        let mut b = join(&hub, "b", 23);
        {
            let mut inner = hub.inner.lock().unwrap();
            for n in inner.nodes.values_mut() {
                n.hello.caps = Some(hyverk_pool::protocol::HostCaps { share_only_head: Some(false), ..Default::default() });
            }
            inner.clusters.clear();
        }
        hub.tick();
        let _ = (a.drain(), b.drain());
        assert!(!hub.has_clusters(), "negative control: nobody may head");
        hub.inner.lock().unwrap().nodes.get_mut(&a.id()).unwrap().hello.cached_models.push("mid".into());
        hub.tick();
        let plan_head = hub.inner.lock().unwrap().clusters.first().map(|g| g.plan.head().to_string());
        assert_eq!(plan_head, Some(a.id()), "the node that holds the file heads");
    }

    /// The small model is always ready. While a copy
    /// serves the larger model, every member of the plan that would serve
    /// the smaller one is asked to stage its share (with its place in the
    /// split, for 0.1.37+ nodes). Negative control: a copy that already
    /// serves the smallest model stages nothing.
    #[test]
    fn the_small_model_is_staged_while_the_large_one_serves() {
        for (fixed, staged) in [("mid", true), ("small", false)] {
            let hub = hub_with(PoolConfig { policy: Policy::new(DEFAULT_MAX_MEMBERS, Some(fixed.into())).with_min_members(2), ..Default::default() });
            let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23)];
            bring_up_all(&hub, &mut nodes);
            assert_eq!(hub.status().model_id.as_deref(), Some(fixed));
            for n in hub.inner.lock().unwrap().nodes.values_mut() {
                n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(500 * GIB), limit_bytes: Some(500 * GIB) });
            }
            let _poke = join(&hub, "poke", 1);
            let asked: Vec<(String, bool)> = nodes
                .iter_mut()
                .flat_map(|n| {
                    n.drain().into_iter().filter_map(|m| match m {
                        ToNode::Prefetch { generation, model, layers } if generation == STAGE_GENERATION => Some((model.id, layers.is_some())),
                        _ => None,
                    })
                })
                .collect();
            if staged {
                assert!(asked.len() == 2 && asked.iter().all(|(m, _)| m == "small") && asked.iter().any(|(_, l)| *l), "{asked:?}");
            } else {
                assert!(asked.iter().all(|(m, _)| m != "small"), "negative control: {asked:?}");
            }
        }
    }

    /// POOL72 make-before-break: with the fixed model fitting again, a
    /// serving fallback stays until the new head holds the model, then
    /// the switch happens. Negative control: a serving copy that lost a
    /// member is replaced at once.
    #[test]
    fn a_serving_copy_waits_for_the_next_model_on_disk() {
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            fallback_after: Some(Duration::ZERO),
            upgrade_after: Duration::ZERO,
            ..Default::default()
        };
        let hub = hub_with(cfg);
        let mut nodes = vec![join(&hub, "a", 12), join(&hub, "b", 12)];
        bring_up_all(&hub, &mut nodes);
        let small = hub.status();
        assert_eq!((small.state, small.model_id.as_deref()), (PoolState::Serving, Some("small")));
        // A big machine joins: "mid" fits now, but nobody holds it.
        nodes.push(join(&hub, "c", 40));
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        let st = hub.status();
        assert_eq!((st.state, st.model_id.as_deref(), st.generation), (PoolState::Serving, Some("small"), small.generation), "kept");
        let c = nodes[2].id();
        let staged = hub.inner.lock().unwrap().staged.get(&c).map(|(m, _, _)| m.clone());
        assert_eq!(staged.as_deref(), Some("mid"), "the next head stages the model");
        // Staged: done == total. Workers are old nodes holding nothing, so
        // they too must hold it; mark them as holding.
        for n in &nodes {
            hub.inner.lock().unwrap().nodes.get_mut(&n.id()).unwrap().hello.cached_models.push("mid".into());
        }
        hub.on_message(&c, ToCoordinator::Engine { generation: STAGE_GENERATION, state: EngineState::Downloading { done_bytes: 9, total_bytes: 9 } });
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"), "switched once on disk");
        // Negative control: a copy that lost a member is not held.
        let b = nodes.remove(1);
        hub.disconnect(&b.id(), b.session);
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        assert_eq!(hub.status().state, PoolState::Serving, "replaced at once");
    }

    /// POOL72 make-before-break with shares: every member of the next copy
    /// stages its share (with its place in the split) and the switch waits
    /// until all are on disk; then it happens. Negative control: with one
    /// member still staging, the serving copy stays.
    #[test]
    fn the_switch_waits_for_every_members_share() {
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            fallback_after: Some(Duration::ZERO),
            upgrade_after: Duration::ZERO,
            ..Default::default()
        };
        let hub = hub_with(cfg);
        let mut nodes = vec![join(&hub, "a", 12), join(&hub, "b", 12)];
        bring_up_all(&hub, &mut nodes);
        let small = hub.status();
        assert_eq!(small.model_id.as_deref(), Some("small"));
        nodes.push(join(&hub, "c", 40));
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        let staged = hub.inner.lock().unwrap().staged.clone();
        let mid_members: Vec<String> = staged.iter().filter(|(_, (m, _, _))| m == "mid").map(|(n, _)| n.clone()).collect();
        assert!(mid_members.len() >= 2, "every member of the next copy stages: {staged:?}");
        let done = |hub: &PoolHub, id: &str| hub.on_message(id, ToCoordinator::Engine { generation: STAGE_GENERATION, state: EngineState::Downloading { done_bytes: 9, total_bytes: 9 } });
        for id in &mid_members[..mid_members.len() - 1] {
            done(&hub, id);
        }
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        assert_eq!(hub.status().generation, small.generation, "negative control: one share missing, the copy stays");
        done(&hub, &mid_members[mid_members.len() - 1]);
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"), "all shares on disk: switched");
    }

    /// Production, 2026-12-02: the step-down reserve of the serving copy
    /// (POOL59, a whole file) went out before the shares of the two plans
    /// (POOL72), and a node stages one model at a time, so the main model's
    /// share waited behind a model no plan uses. The plans' shares go first.
    /// Negative control (run by hand, 2026-12-02): with the reserve listed
    /// first again, this test fails.
    #[test]
    fn the_plans_shares_stage_before_the_step_down_reserve() {
        let cat = Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40), spec("big", 30, 60)]).unwrap();
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2),
            fallback_after: Some(Duration::ZERO),
            ..Default::default()
        };
        let hub = Arc::new(PoolHub::new(cat, cfg));
        let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24), join(&hub, "c", 14)];
        for n in hub.inner.lock().unwrap().nodes.values_mut() {
            n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(900 * GIB) });
            n.hello.cached_models = vec!["mid".into()];
        }
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"), "big is on no disk yet");
        let _poke = join(&hub, "poke", 1);
        let first: Vec<String> = hub.inner.lock().unwrap().staged.values().map(|(m, _, _)| m.clone()).collect();
        assert!(!first.is_empty() && first.iter().all(|m| m == "big"), "{first:?}");
    }

    /// The production setup of 2026-12-02 23:00: "big" fixed, the copy
    /// serving "mid" while "big" is staged (make-before-break), the default
    /// three-minute fallback and ten-minute grace.
    fn mid_copy_with_big_fixed() -> (Arc<PoolHub>, Vec<FakeNode>, u64) {
        let cat = Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40), spec("big", 30, 60)]).unwrap();
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2),
            fallback_after: Some(Duration::from_secs(180)),
            reconnect_grace: Duration::from_secs(600),
            upgrade_after: Duration::ZERO,
            ..Default::default()
        };
        let hub = Arc::new(PoolHub::new(cat, cfg));
        {
            let mut inner = hub.inner.lock().unwrap();
            let t = Instant::now() - Duration::from_secs(400);
            for trusted in [true, false] {
                inner.fixed_unfit_since.insert((trusted, hyverk_pool::protocol::LEGACY_ENGINE_BUILD), t);
            }
        }
        let disk = |hub: &PoolHub| {
            for n in hub.inner.lock().unwrap().nodes.values_mut() {
                n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(900 * GIB) });
                n.hello.cached_models = vec!["mid".into()];
            }
        };
        let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24)];
        disk(&hub);
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        nodes.push(join(&hub, "c", 16));
        disk(&hub);
        hub.tick();
        bring_up_all(&hub, &mut nodes);
        let st = hub.status();
        assert_eq!((st.state, st.model_id.as_deref()), (PoolState::Serving, Some("mid")));
        let gen = st.generation.unwrap();
        (hub, nodes, gen)
    }

    fn reconnect(hub: &Arc<PoolHub>, nodes: &mut Vec<FakeNode>, id: &str) {
        let i = nodes.iter().position(|n| n.id() == id).unwrap();
        let old = nodes.remove(i);
        nodes.insert(i, rejoin(hub, old.key, "again", None));
        hub.inner.lock().unwrap().nodes.get_mut(id).unwrap().hello.cached_models = vec!["mid".into()];
        hub.tick();
        bring_up_all(hub, nodes);
    }

    /// Production, 2026-12-02 23:00: the head dropped for 30 s and the hub
    /// released the serving copy 4 s later (the fixed model did not fit
    /// without it, and the copy was not the fixed model), leaving the pool
    /// idle. A copy is kept while a member is away within its grace, and
    /// serves again when it returns. Negative control: once the grace is
    /// over the member is dropped and the copy goes.
    #[test]
    fn a_head_away_for_seconds_keeps_the_serving_copy() {
        let (hub, mut nodes, gen) = mid_copy_with_big_fixed();
        let head = hub.inner.lock().unwrap().clusters[0].plan.head().to_string();
        let session = nodes.iter().find(|n| n.id() == head).unwrap().session;
        hub.disconnect(&head, session);
        for _ in 0..5 {
            hub.tick();
        }
        assert!(hub.inner.lock().unwrap().clusters.iter().any(|g| g.id == gen), "kept while the head is away");
        reconnect(&hub, &mut nodes, &head);
        let st = hub.status();
        assert_eq!((st.state, st.generation), (PoolState::Serving, Some(gen)), "the same copy serves again");
        // Negative control: the grace runs out.
        let session = nodes.iter().find(|n| n.id() == head).unwrap().session;
        hub.disconnect(&head, session);
        hub.inner.lock().unwrap().nodes.get_mut(&head).unwrap().away_since = Some(Instant::now() - Duration::from_secs(601));
        hub.tick();
        hub.tick();
        assert!(!hub.inner.lock().unwrap().clusters.iter().any(|g| g.id == gen), "dropped after the grace");
    }

    /// Property: whatever sequence of short absences the members go
    /// through (head or worker, one or several ticks, back to back), the
    /// serving copy is never released, and it serves again each time
    /// everyone is back.
    #[test]
    fn short_disconnects_never_release_the_serving_copy() {
        for seed in 0..64u64 {
            let (hub, mut nodes, gen) = mid_copy_with_big_fixed();
            let members: Vec<String> =
                hub.inner.lock().unwrap().clusters[0].plan.members.iter().map(|m| m.node_id.clone()).collect();
            let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = |n: u64| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (x >> 33) % n
            };
            for step in 0..12 {
                // The head half the time: it is the one that matters.
                let who = if next(2) == 0 { members[0].clone() } else { members[next(members.len() as u64) as usize].clone() };
                let session = nodes.iter().find(|n| n.id() == who).unwrap().session;
                hub.disconnect(&who, session);
                for _ in 0..=next(4) {
                    hub.tick();
                    assert!(
                        hub.inner.lock().unwrap().clusters.iter().any(|g| g.id == gen),
                        "seed {seed} step {step}: released while {} was away",
                        short(&who)
                    );
                }
                reconnect(&hub, &mut nodes, &who);
                let st = hub.status();
                assert_eq!((st.state, st.generation), (PoolState::Serving, Some(gen)), "seed {seed} step {step}");
            }
        }
    }

    /// Production, 2026-12-03 11:09: a copy of the fixed model, adopted
    /// after a hub restart, had the PC (disk cap 0, model not on its disk)
    /// as a member. The disk rule left the PC out and the copy was
    /// re-formed on two machines. A member that serves its share keeps its
    /// place. Negative control: a PC outside the copy is still left out.
    #[test]
    fn a_member_serving_its_share_is_not_left_out_for_disk() {
        for inside in [true, false] {
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2).with_spread(true),
                fallback_after: Some(Duration::from_secs(180)),
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let hub = hub_with(cfg);
            let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24), join(&hub, "pc", 8)];
            let pc = nodes[2].id();
            let set_disk = |hub: &PoolHub| {
                for (id, n) in hub.inner.lock().unwrap().nodes.iter_mut() {
                    let limit = if *id == pc { 0 } else { 900 * GIB };
                    n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(limit) });
                    n.hello.cached_models = if *id == pc { vec![] } else { vec!["mid".into()] };
                }
            };
            if !inside {
                set_disk(&hub);
            }
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            set_disk(&hub);
            let st = hub.status();
            assert_eq!(st.state, PoolState::Serving, "inside={inside}");
            let gen = st.generation.unwrap();
            let pc_in = |hub: &PoolHub| hub.inner.lock().unwrap().clusters.iter().any(|g| g.plan.members.iter().any(|m| m.node_id == pc));
            assert_eq!(pc_in(&hub), inside, "starting layout, inside={inside}");
            for _ in 0..3 {
                hub.tick();
                bring_up_all(&hub, &mut nodes);
            }
            assert_eq!(pc_in(&hub), inside, "inside={inside}");
            if inside {
                assert_eq!(hub.status().generation, Some(gen), "the copy is not re-laid");
            }
        }
    }

    #[test]
    fn a_member_without_disk_for_its_share_lets_the_pool_step_down() {
        // 2026-12-02 23:00: the 125B fit in memory only with the PC, whose
        // disk cap is 0. The hub held the fixed model as "fitting", never
        // stepped down, and the pool sat idle. It steps down at once, not
        // after the three-minute fallback: a full disk does not come back.
        // Negative control: with room on the PC, the fixed model is placed.
        for (room, fallback) in [(false, 0), (false, 180), (true, 0), (true, 180)] {
            let cat = Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40), spec("big", 30, 60)]).unwrap();
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2),
                fallback_after: Some(Duration::from_secs(fallback)),
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let hub = Arc::new(PoolHub::new(cat, cfg));
            let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24), join(&hub, "pc", 16)];
            let pc = nodes[2].id();
            for (id, n) in hub.inner.lock().unwrap().nodes.iter_mut() {
                let limit = if *id == pc && !room { 0 } else { 900 * GIB };
                n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(limit) });
            }
            hub.tick();
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            let want = if room { "big" } else { "mid" };
            assert_eq!(hub.status().model_id.as_deref(), Some(want), "room={room} fallback={fallback}");
        }
    }

    /// Production, 2026-12-02: make-before-break sent the PC a 6 GB share
    /// although its disk cap left no room. A member without room is never
    /// asked; the switch waits and the serving copy stays. Negative
    /// control: with room, it is asked to stage.
    #[test]
    fn the_switch_never_stages_past_a_members_disk_cap() {
        for room in [false, true] {
            let cat = Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40), spec("big", 30, 60)]).unwrap();
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2),
                fallback_after: Some(Duration::ZERO),
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let hub = Arc::new(PoolHub::new(cat, cfg));
            let disk = |hub: &PoolHub, pc: &str| {
                for (id, n) in hub.inner.lock().unwrap().nodes.iter_mut() {
                    let limit = if id == pc && !room { 0 } else { 900 * GIB };
                    n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(limit) });
                    n.hello.cached_models = vec!["mid".into()];
                }
            };
            let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24)];
            disk(&hub, "");
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            nodes.push(join(&hub, "pc", 16));
            let pc = nodes[2].id();
            disk(&hub, &pc);
            // What it was asked at admission, before its disk was known, is
            // dropped: the test reads the decision with the cap in hand.
            hub.inner.lock().unwrap().staged.remove(&pc);
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            assert_eq!(hub.status().model_id.as_deref(), Some("mid"), "the serving copy stays");
            let asked = hub.inner.lock().unwrap().staged.get(&pc).is_some_and(|(m, _, _)| m == "big");
            assert_eq!(asked, room, "staged on the PC only with room");
        }
    }

    /// Production, 2026-12-02: the head of the serving copy restarted into
    /// an update; while it reloaded, its copy was not "serving", and the hub
    /// switched to the fixed model, which no member held. A copy that has
    /// served and whose members are all here keeps make-before-break while
    /// its head reloads. Negative control: the same copy before it ever
    /// served may be replaced at once.
    #[test]
    fn a_head_reloading_for_an_update_keeps_its_copy() {
        for served in [true, false] {
            let cat = Catalog::from_models(vec![spec("small", 10, 20), spec("mid", 20, 40), spec("big", 30, 60)]).unwrap();
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("big".into())).with_min_members(2),
                fallback_after: Some(Duration::ZERO),
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let hub = Arc::new(PoolHub::new(cat, cfg));
            let disk = |hub: &PoolHub| {
                for n in hub.inner.lock().unwrap().nodes.values_mut() {
                    n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(900 * GIB), limit_bytes: Some(900 * GIB) });
                    n.hello.cached_models = vec!["mid".into()];
                }
            };
            let mut nodes = vec![join(&hub, "a", 24), join(&hub, "b", 24)];
            disk(&hub);
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            // A third machine joins: "big" fits now, on no disk; the copy
            // stays and big is staged (make-before-break).
            nodes.push(join(&hub, "c", 16));
            disk(&hub);
            hub.tick();
            bring_up_all(&hub, &mut nodes);
            let before = hub.status();
            assert_eq!((before.state, before.model_id.as_deref()), (PoolState::Serving, Some("mid")));
            let (gen, head) = {
                let mut inner = hub.inner.lock().unwrap();
                let g = &mut inner.clusters[0];
                if !served {
                    g.served = false;
                }
                (g.id, g.plan.head().to_string())
            };
            // The head's app restarts into the update: same key, a new
            // session replaces the old one (as in production).
            let i = nodes.iter().position(|n| n.id() == head).unwrap();
            let old = nodes.remove(i);
            nodes.insert(i, rejoin(&hub, old.key, "head-again", None));
            hub.inner.lock().unwrap().nodes.get_mut(&head).unwrap().hello.cached_models = vec!["mid".into()];
            hub.tick();
            let inner = hub.inner.lock().unwrap();
            let kept = inner.clusters.iter().any(|g| g.id == gen);
            let big = inner.clusters.iter().any(|g| g.model.id == "big");
            if served {
                assert!(kept && !big, "kept while its head reloads; big is on no disk");
            } else {
                assert!(!kept && big, "negative control: a copy that never served is replaced");
            }
        }
    }

    /// Nodes that answer every staging at once, as if their share were
    /// already fetched, and every assignment (POOL75 simulations).
    fn settle_with_staging(hub: &Arc<PoolHub>, nodes: &mut [FakeNode]) {
        for _ in 0..4 {
            let mut heads = Vec::new();
            for n in nodes.iter_mut() {
                for m in n.drain() {
                    match m {
                        ToNode::Prefetch { generation, .. } if generation == STAGE_GENERATION => hub.on_message(
                            &n.id(),
                            ToCoordinator::Engine { generation, state: EngineState::Downloading { done_bytes: 9, total_bytes: 9 } },
                        ),
                        ToNode::Assign(a) => match a.role {
                            Role::Worker { .. } => hub.on_message(&n.id(), ToCoordinator::Engine { generation: a.generation, state: EngineState::Ready }),
                            Role::Head { .. } => heads.push((n.id(), a.generation)),
                        },
                        _ => {}
                    }
                }
            }
            for (h, g) in heads {
                hub.on_message(&h, ToCoordinator::Engine { generation: g, state: EngineState::Ready });
            }
            hub.tick();
        }
    }

    /// A switch between models loads only from disk.
    /// Three machines serve the main model; both models are staged by
    /// shares. One machine lends less: the pool steps down to the fallback,
    /// every member of which already holds it. It lends again: the pool
    /// climbs back, make before break, every member holding the main model.
    /// Negative control: without the staging answered, the climb back holds
    /// the fallback (it never switches to a model not on disk).
    #[test]
    fn a_switch_between_models_loads_only_from_disk() {
        for staged in [true, false] {
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
                fallback_after: Some(Duration::ZERO),
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let hub = hub_with(cfg);
            let mut nodes = vec![join(&hub, "a", 16), join(&hub, "b", 16), join(&hub, "c", 16)];
            for n in hub.inner.lock().unwrap().nodes.values_mut() {
                n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(500 * GIB), limit_bytes: Some(500 * GIB) });
                n.hello.cached_models = vec!["mid".into()];
            }
            hub.tick();
            settle_with_staging(&hub, &mut nodes);
            assert_eq!(hub.status().model_id.as_deref(), Some("mid"));
            let holds = |hub: &PoolHub, model: &str| {
                let inner = hub.inner.lock().unwrap();
                inner.clusters.iter().filter(|g| g.model.id == model).all(|g| {
                    g.plan.members.iter().all(|m| {
                        inner.staged_done.get(&m.node_id).is_some_and(|d| d.contains(model))
                            || inner.nodes.get(&m.node_id).is_some_and(|n| n.hello.cached_models.iter().any(|c| c == model))
                    })
                })
            };
            // One machine lends less: mid no longer fits.
            let c = nodes[2].id();
            hub.on_message(&c, ToCoordinator::Lending { lending: true, budget_bytes: 2 * GIB, paused: None, ram_budget_bytes: None });
            if staged {
                settle_with_staging(&hub, &mut nodes);
            } else {
                hub.tick();
                bring_up_all(&hub, &mut nodes);
                hub.tick();
                bring_up_all(&hub, &mut nodes);
            }
            let down = hub.status();
            assert_eq!(down.state, PoolState::Serving, "it keeps serving");
            assert_eq!(down.model_id.as_deref(), Some("small"));
            if staged {
                assert!(holds(&hub, "small"), "stepped down from disk");
            }
            // It lends again: back to mid, only once every member holds it.
            for n in hub.inner.lock().unwrap().nodes.values_mut() {
                n.hello.cached_models.clear();
            }
            hub.on_message(&c, ToCoordinator::Lending { lending: true, budget_bytes: 16 * GIB, paused: None, ram_budget_bytes: None });
            if staged {
                settle_with_staging(&hub, &mut nodes);
                assert_eq!(hub.status().model_id.as_deref(), Some("mid"), "climbed back");
                assert!(holds(&hub, "mid"), "from disk");
            } else {
                hub.tick();
                bring_up_all(&hub, &mut nodes);
                assert_eq!(hub.status().model_id.as_deref(), Some("small"), "negative control: not on disk, the fallback stays");
            }
        }
    }

    /// Acceptance for 0.1.38: autonomous with 2–4 machines. Random
    /// joins, departures, crashes and memory changes; nodes answer their
    /// staging. After the pool settles at each step, a copy serves whenever
    /// one fits. Negative control: without the fallback, some step leaves a
    /// fitting copy unserved.
    #[test]
    fn autonomous_with_two_to_four_machines() {
        let run = |fallback: Option<Duration>, seed: u64| -> usize {
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
                fallback_after: fallback,
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let policy = cfg.policy.clone();
            let hub = hub_with(cfg);
            let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = |m: u64| {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (rng >> 33) % m
            };
            let mut nodes: Vec<FakeNode> = Vec::new();
            let mut violations = 0;
            for step in 0..60 {
                match next(4) {
                    0 if nodes.len() < 4 => {
                        let gib = [8, 12, 16, 20, 24][next(5) as usize];
                        nodes.push(join(&hub, &format!("n{step}"), gib));
                        if let Some(n) = hub.inner.lock().unwrap().nodes.get_mut(&nodes.last().unwrap().id()) {
                            n.disk = Some(hyverk_pool::protocol::DiskUse { models_bytes: 0, free_bytes: Some(500 * GIB), limit_bytes: Some(500 * GIB) });
                        }
                    }
                    1 if nodes.len() > 2 => {
                        let n = nodes.remove(next(nodes.len() as u64) as usize);
                        hub.disconnect(&n.id(), n.session);
                    }
                    2 => {
                        if let Some(gen) = hub.status().generation {
                            let members: Vec<String> =
                                hub.inner.lock().unwrap().clusters.iter().flat_map(|g| g.plan.members.iter().map(|m| m.node_id.clone())).collect();
                            if let Some(id) = members.get(next(members.len().max(1) as u64) as usize) {
                                hub.on_message(id, ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "crash".into() } });
                            }
                        }
                    }
                    3 if !nodes.is_empty() => {
                        let i = next(nodes.len() as u64) as usize;
                        let gib = [4, 8, 12, 16, 24][next(5) as usize];
                        hub.on_message(&nodes[i].id(), ToCoordinator::Lending { lending: true, budget_bytes: gib * GIB, paused: None, ram_budget_bytes: None });
                    }
                    _ => {}
                }
                settle_with_staging(&hub, &mut nodes);
                let fits = {
                    let inner = hub.inner.lock().unwrap();
                    let now = Instant::now();
                    let cands: Vec<Candidate> = inner
                        .nodes
                        .values()
                        .filter(|n| n.lending && n.away_since.is_none())
                        .filter(|n| !inner.benched_until.get(&n.hello.node_id).is_some_and(|t| *t > now))
                        .map(|n| Candidate { node_id: n.hello.node_id.clone(), budget_bytes: n.budget_bytes, accel_bytes: n.budget_bytes, ..Default::default() })
                        .collect();
                    !placement::decide_clusters_with(&hub.catalog, &cands, &[], true, &policy.clone().with_step_down(true), placement::Demand::default())
                        .start
                        .is_empty()
                };
                if fits && hub.status().state != PoolState::Serving {
                    violations += 1;
                }
            }
            violations
        };
        for seed in 0..30 {
            assert_eq!(run(Some(Duration::ZERO), seed), 0, "seed {seed}");
        }
        let without: usize = (0..30).map(|seed| run(None, seed)).sum();
        assert!(without > 0, "negative control: without the fallback some step leaves a fitting copy unserved");
    }

    /// POOL72 invariant, as a property: over random joins, departures and
    /// crashes, after the pool settles, whenever the lending machines can
    /// hold any copy the pool serves one. Negative control: without the
    /// fallback (the 2026-11-28 behaviour) some sequence leaves machines
    /// that could serve a smaller model idle.
    #[test]
    fn whenever_a_copy_fits_one_serves() {
        let run = |fallback: Option<Duration>, seed: u64| -> usize {
            let cfg = PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
                fallback_after: fallback,
                upgrade_after: Duration::ZERO,
                ..Default::default()
            };
            let policy = cfg.policy.clone();
            let hub = hub_with(cfg);
            let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = |m: u64| {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (rng >> 33) % m
            };
            let mut nodes: Vec<FakeNode> = Vec::new();
            let mut violations = 0;
            for step in 0..40 {
                match next(3) {
                    0 if nodes.len() < 6 => {
                        let gib = [8, 12, 16, 20, 24, 30][next(6) as usize];
                        nodes.push(join(&hub, &format!("n{step}"), gib));
                    }
                    1 if !nodes.is_empty() => {
                        let n = nodes.remove(next(nodes.len() as u64) as usize);
                        hub.disconnect(&n.id(), n.session);
                    }
                    2 => {
                        if let Some(gen) = hub.status().generation {
                            let members: Vec<String> =
                                hub.inner.lock().unwrap().clusters.iter().flat_map(|g| g.plan.members.iter().map(|m| m.node_id.clone())).collect();
                            if let Some(id) = members.get(next(members.len().max(1) as u64) as usize) {
                                hub.on_message(id, ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "crash".into() } });
                            }
                        }
                    }
                    _ => {}
                }
                for _ in 0..3 {
                    hub.tick();
                    bring_up_all(&hub, &mut nodes);
                }
                let fits = {
                    let inner = hub.inner.lock().unwrap();
                    let now = Instant::now();
                    let cands: Vec<Candidate> = inner
                        .nodes
                        .values()
                        .filter(|n| n.lending && n.away_since.is_none())
                        .filter(|n| !inner.benched_until.get(&n.hello.node_id).is_some_and(|t| *t > now))
                        .map(|n| Candidate { node_id: n.hello.node_id.clone(), budget_bytes: n.budget_bytes, accel_bytes: n.budget_bytes, ..Default::default() })
                        .collect();
                    !placement::decide_clusters_with(&hub.catalog, &cands, &[], true, &policy.clone().with_step_down(true), placement::Demand::default())
                        .start
                        .is_empty()
                };
                if fits && hub.status().state != PoolState::Serving {
                    violations += 1;
                }
            }
            violations
        };
        for seed in 0..25 {
            assert_eq!(run(Some(Duration::ZERO), seed), 0, "seed {seed}");
        }
        let without: usize = (0..25).map(|seed| run(None, seed)).sum();
        assert!(without > 0, "negative control: without the fallback some step leaves a fitting copy unserved");
    }

    /// POOL72: a hub deploy must not replace a serving copy. During the
    /// boot grace the head that reports its copy back waits for its worker
    /// even with another machine free, and the copy is adopted, not
    /// re-planned. Negative control: with no grace, the lone head and the
    /// free machine form a new copy at once.
    #[test]
    fn a_hub_restart_keeps_the_serving_copy() {
        for wait in [true, false] {
            let (hk, ha, wk, wa) = live_pair();
            let gen = ha.generation;
            let hold = if wait { Duration::from_secs(3600) } else { Duration::ZERO };
            let hub = restarted_hub(PoolConfig { adopt_window: hold, boot_grace: hold, ..pair_cfg() }, gen);
            let _h = rejoin(&hub, hk, "h", Some(ha.clone()));
            let _z = join(&hub, "z", 23);
            hub.tick();
            if !wait {
                let st = hub.status();
                assert!(hub.has_clusters() && st.generation != Some(gen), "negative control: re-planned without the worker");
                continue;
            }
            assert!(!hub.has_clusters(), "the late worker's copy is not replaced");
            let _w = rejoin(&hub, wk, "w", Some(wa.clone()));
            let st = hub.status();
            assert_eq!(st.generation, Some(gen), "the same generation, adopted");
            assert_eq!(st.state, PoolState::Serving);
        }
    }

    /// INT-6: a replaced session no longer speaks for its node. Negative
    /// control: the current session does.
    #[test]
    fn a_replaced_session_is_not_heard() {
        let hub = hub_with(pair_cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let (tx, _rx) = unbounded_channel();
        let new = hub.admit("n2", hello(&worker.key, "n2", "w", 23), None, tx).unwrap();
        hub.on_session_message(&worker.id(), worker.session, ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "old".into() } });
        assert!(hub.has_clusters(), "the old session's failure report is ignored");
        hub.on_session_message(&worker.id(), new, ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "new".into() } });
        assert!(hub.inner.lock().unwrap().benched_until.contains_key(&worker.id()), "the current session is heard");
        drop(head);
    }

    /// INT-6: a node away on its reconnect grace is not placed in a new
    /// copy when its cluster goes for another reason. Negative control: back
    /// on a session, it is.
    #[test]
    fn an_away_node_is_not_placed_anew() {
        let hub = hub_with(PoolConfig { reconnect_grace: Duration::from_secs(90), ..pair_cfg() });
        let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
        let gen = bring_up(&hub, &mut nodes).expect("serving");
        let members: Vec<String> = hub.inner.lock().unwrap().clusters[0].plan.members.iter().map(|m| m.node_id.clone()).collect();
        let w = nodes.iter().position(|n| n.id() == members[1]).unwrap();
        hub.disconnect(&nodes[w].id(), nodes[w].session);
        hub.on_message(&members[0], ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "x".into() } });
        // The head failed because its worker left, so it is not benched:
        // head and reserve may form a copy, never with the away worker.
        let away = nodes[w].id();
        let placed = |hub: &PoolHub| hub.inner.lock().unwrap().clusters.iter().any(|g| g.plan.contains(&away));
        assert!(!placed(&hub), "the away worker is in no new copy while it is away");
        let key = nodes.remove(w).key;
        let _back = rejoin(&hub, key, "w", None);
        assert!(hub.has_clusters(), "back: the pool has a copy");
    }

    /// ESC-4: nodes that do not lend, or that reconnect lending the same,
    /// leave the stability clock alone. Negative control: a node that
    /// starts lending, or lends more, moves it.
    #[test]
    fn churn_that_changes_no_candidate_keeps_the_pool_stable() {
        let hub = hub_with(pair_cfg());
        let (head, worker, _gen) = serving_pair(&hub);
        let at = || hub.inner.lock().unwrap().pool_changed_at;
        let t0 = at();
        for i in 0..3 {
            let key = NodeKey::generate();
            let (tx, _rx) = unbounded_channel();
            let mut h = hello(&key, "n", &format!("viewer{i}"), 0);
            h.lending = false;
            hub.admit("n", h, None, tx).unwrap();
        }
        let (tx, _rx) = unbounded_channel();
        hub.admit("n3", hello(&worker.key, "n3", "w", 23), None, tx).unwrap();
        hub.tick();
        assert_eq!(at(), t0, "non-lending joins and a same-budget reconnect change nothing");
        std::thread::sleep(Duration::from_millis(5));
        let _c = join(&hub, "c", 23);
        assert!(at() > t0, "a new lender does");
        let t1 = at();
        std::thread::sleep(Duration::from_millis(5));
        hub.on_message(&head.id(), ToCoordinator::Lending { lending: true, budget_bytes: 30 * GIB, paused: None, ram_budget_bytes: None });
        assert!(at() > t1, "so does a lender that lends more");
    }

    /// A dropped session never re-forms the copy while
    /// the member can come back. With the shipped defaults a member silent
    /// for five minutes still holds its place (the same generation when it
    /// returns); only past ten minutes does the copy re-form without it
    /// (negative control).
    #[test]
    fn the_shipped_grace_keeps_a_copy_through_a_long_silence() {
        let shipped = PoolConfig::from_env();
        assert!(shipped.silent_grace >= Duration::from_secs(600) && shipped.reconnect_grace >= Duration::from_secs(600));
        for (away, replaced) in [(300u64, false), (660, true)] {
            let hub = hub_with(PoolConfig {
                reconnect_grace: shipped.reconnect_grace,
                silent_grace: shipped.silent_grace,
                ..pair_cfg()
            });
            let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
            let g1 = bring_up(&hub, &mut nodes).expect("serving");
            let worker = hub.inner.lock().unwrap().clusters[0].plan.members[1].node_id.clone();
            let w = nodes.iter().position(|n| n.id() == worker).unwrap();
            hub.disconnect_as(&worker, nodes[w].session, Departure::Silent);
            hub.inner.lock().unwrap().nodes.get_mut(&worker).unwrap().away_since = Some(Instant::now() - Duration::from_secs(away));
            hub.tick();
            assert_eq!(hub.status().generation != Some(g1), replaced, "away {away} s");
        }
    }

    /// POOL30: a member whose session went silent is gone for good once its
    /// short grace runs out, and the reserve takes its place; one whose
    /// socket closed still has the longer grace to dial back. Negative
    /// control: the closed one is still waited for at the same moment.
    #[test]
    fn a_silent_member_is_replaced_sooner_than_a_reset_one() {
        for (how, replaced) in [(Departure::Silent, true), (Departure::Closed, false)] {
            let hub = hub_with(PoolConfig {
                reconnect_grace: Duration::from_secs(30),
                silent_grace: Duration::from_secs(10),
                ..pair_cfg()
            });
            let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
            let g1 = bring_up(&hub, &mut nodes).expect("serving");
            let worker = hub.inner.lock().unwrap().clusters[0].plan.members[1].node_id.clone();
            let w = nodes.iter().position(|n| n.id() == worker).unwrap();
            hub.disconnect_as(&worker, nodes[w].session, how);
            assert!(hub.has_clusters(), "{how:?}: the cluster waits at first");
            // 15 s later: past the silent grace, inside the closed one.
            hub.inner.lock().unwrap().nodes.get_mut(&worker).unwrap().away_since = Some(Instant::now() - Duration::from_secs(15));
            hub.tick();
            nodes.remove(w);
            let gen = hub.status().generation;
            assert_eq!(gen != Some(g1), replaced, "{how:?}");
            if replaced {
                assert!(bring_up(&hub, &mut nodes).is_some(), "the other two serve again");
            }
        }
    }

    /// ESC-2 end to end: the hub keeps the link its head measured for each
    /// worker, and a stable pool moves the copy off a worker that is far
    /// slower than the reserve. Negative control: a fast worker stays.
    #[test]
    fn a_worker_on_a_slow_link_is_swapped_for_the_reserve() {
        for (worker_ms, swapped) in [(200u64, true), (9, false)] {
            let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, ..pair_cfg() });
            let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
            let gen = bring_up(&hub, &mut nodes).expect("serving");
            let (head, worker) = {
                let inner = hub.inner.lock().unwrap();
                let p = &inner.clusters[0].plan;
                (p.members[0].node_id.clone(), p.members[1].node_id.clone())
            };
            let reserve = nodes.iter().map(|n| n.id()).find(|id| *id != head && *id != worker).unwrap();
            // The reserve was a worker once, on a fast link.
            hub.inner.lock().unwrap().links.insert(
                reserve.clone(),
                (Instant::now(), placement::LinkQuality { path: "direct".into(), rtt_ms: 5, ms_per_wait: 8.0 }),
            );
            let stats = HeadStats {
                generation: gen,
                requests_total: 10,
                predicted_tokens_total: 100,
                links: vec![hyverk_pool::protocol::LinkStats { net: String::new(),
                    node_id: worker.clone(),
                    path: "relay".into(),
                    rtt_ms: worker_ms,
                    waits: 100,
                    wait_ms: 100 * worker_ms,
                }],
                ..HeadStats::default()
            };
            hub.on_message(&head, ToCoordinator::Stats(stats));
            hub.tick();
            let members: Vec<String> = hub.inner.lock().unwrap().clusters.iter().flat_map(|g| g.plan.members.iter().map(|m| m.node_id.clone())).collect();
            assert_eq!(!members.contains(&worker), swapped, "{worker_ms} ms: {members:?}");
        }
    }

    /// POOL35: a queue that stays full for the sustain window counts as
    /// demand; one that empties resets it.
    #[test]
    fn demand_needs_a_sustained_queue() {
        let hub = hub_with(pair_cfg());
        hub.set_demand(3);
        let sustained = |hub: &PoolHub| hub.inner.lock().unwrap().queued_since.is_some_and(|t| t.elapsed() >= DEMAND_SUSTAIN);
        assert!(!sustained(&hub));
        hub.inner.lock().unwrap().queued_since = Some(Instant::now() - DEMAND_SUSTAIN);
        hub.set_demand(4);
        assert!(sustained(&hub), "still queued: the clock keeps running");
        hub.set_demand(0);
        assert!(!sustained(&hub));
    }

    /// POOL30, the churn rules with three machines (two hold a
    /// copy): one down keeps serving on the other two, two down stands by
    /// (no queue, 503), all back serves again; no step needs a human.
    #[test]
    fn churn_one_down_serves_two_down_stands_by_all_back_serves() {
        let hub = hub_with(PoolConfig {
            upgrade_after: Duration::from_secs(3600),
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            ..PoolConfig::default()
        });
        let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
        let g1 = bring_up(&hub, &mut nodes).expect("three machines serve");
        let members: Vec<String> = hub.inner.lock().unwrap().clusters[0].plan.members.iter().map(|m| m.node_id.clone()).collect();
        assert_eq!(members.len(), 2, "two machines hold the copy, one is reserve");

        // One member goes: the reserve takes its place at once, no stability wait.
        let gone = nodes.iter().position(|n| n.id() == members[1]).unwrap();
        let g = nodes.remove(gone);
        hub.disconnect(&g.id(), g.session);
        assert!(!hub.is_serving(), "the broken copy stops serving at once");
        let g2 = bring_up(&hub, &mut nodes).expect("the other two serve again");
        assert_ne!(g2, g1);

        // A second machine goes: one left, the pool stands by.
        let g = nodes.remove(0);
        hub.disconnect(&g.id(), g.session);
        assert!(!hub.is_serving());
        assert!(!hub.has_clusters(), "nothing forming either: new requests get 503, nothing queues");
        assert!(hub.status().waiting.is_some(), "status says what is missing");
        assert!(hub.reserve_front_slot().is_none());

        // Machines come back: serving again without any manual step.
        nodes.push(join(&hub, "a2", 23));
        nodes.push(join(&hub, "b2", 23));
        assert!(bring_up(&hub, &mut nodes).is_some(), "back to serving");
    }

    /// POOL30: during the reconnect grace a cluster with a member away
    /// takes no new requests (negative control: back, it takes them again).
    #[test]
    fn a_cluster_with_a_member_away_takes_no_new_requests() {
        let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, reconnect_grace: Duration::from_secs(90), ..PoolConfig::default() });
        let (head, worker, _gen) = serving_pair(&hub);
        assert!(hub.is_serving());
        hub.disconnect(&worker.id(), worker.session);
        assert!(hub.has_clusters(), "the cluster waits for its member");
        assert!(!hub.is_serving(), "but takes no new requests meanwhile");
        assert!(hub.reserve_front_slot().is_none());
        // The member reconnects with its engine still up.
        let (tx, _rx) = unbounded_channel();
        hub.admit("nonce-2", hello(&worker.key, "nonce-2", "w", 23), None, tx).unwrap();
        assert!(hub.is_serving(), "back: routable again");
        drop(head);
    }

    /// A head that comes back on a new session (an app update, a crash)
    /// takes no requests until it reports ready again: in the field the hub
    /// kept routing to a head that was reloading its 25 GB and every request
    /// failed with "the head did not accept the link". Negative control: a
    /// head that kept its engine reports ready and serves at once.
    #[test]
    fn a_returning_head_serves_only_after_it_reports_ready() {
        let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, reconnect_grace: Duration::from_secs(90), ..PoolConfig::default() });
        let (head, _worker, gen) = serving_pair(&hub);
        hub.disconnect(&head.id(), head.session);
        let (tx, _rx) = unbounded_channel();
        hub.admit("nonce-2", hello(&head.key, "nonce-2", "h", 23), None, tx).unwrap();
        assert!(!hub.is_serving(), "a returning head is not routable before it reports");
        hub.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Starting });
        assert!(!hub.is_serving(), "reloading");
        hub.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        assert!(hub.is_serving(), "ready again: serving");
    }

    /// The field case of 2026-11-25: the head restarted (self-update) and
    /// its new session replaced the old one before the hub saw it drop. It
    /// must get its head role back and the copy must wait for it.
    /// Negative control: without the resend, no assignment reaches it.
    #[test]
    fn a_fast_restart_gets_its_role_back() {
        let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, reconnect_grace: Duration::from_secs(90), ..PoolConfig::default() });
        let (mut head, _worker, gen) = serving_pair(&hub);
        head.drain();
        // No disconnect first: the new session simply replaces the old one.
        let (tx, mut rx) = unbounded_channel();
        hub.admit("nonce-3", hello(&head.key, "nonce-3", "h", 23), None, tx).unwrap();
        let mut got = Vec::new();
        while let Ok(m) = rx.try_recv() {
            got.push(m);
        }
        let a = in_gen(&got, gen).expect("the head role comes back on the new session");
        assert!(matches!(a.role, Role::Head { .. }));
        assert!(!hub.is_serving(), "until the head reports ready");
        hub.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        assert!(hub.is_serving());
    }

    /// SEC-1 (audit 2026-11-25): a stranger with a fresh key and an invented
    /// budget forms its own copy at most; it never joins a trusted copy and
    /// never receives front-door requests. Negative control: with no trust
    /// list (open pool), the stranger's copy does take them.
    #[test]
    fn strangers_never_head_front_door_traffic() {
        for (trust_list, stranger_gets_traffic) in [(true, false), (false, true)] {
            let a = NodeKey::generate();
            let b = NodeKey::generate();
            let trusted = trust_list.then(|| [a.node_id(), b.node_id()].into_iter().collect());
            let hub = hub_with(PoolConfig {
                upgrade_after: Duration::ZERO,
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
                trusted,
                ..PoolConfig::default()
            });
            let admit = |key: &NodeKey, name: &str, gib: u64, cached: bool| {
                let (tx, rx) = unbounded_channel();
                let mut h = hello(key, "nonce-1", name, gib);
                if cached {
                    h.cached_models = vec!["mid".into()];
                }
                let session = hub.admit("nonce-1", h, None, tx).unwrap();
                FakeNode { key: NodeKey::from_secret(&key.secret_bytes()).unwrap(), rx, session }
            };
            let mut nodes = vec![admit(&a, "a", 23, false), admit(&b, "b", 23, false)];
            bring_up(&hub, &mut nodes).expect("honest copy serves");
            // A stranger and its friend, claiming a huge budget and the model on disk.
            let s1 = NodeKey::generate();
            let s2 = NodeKey::generate();
            nodes.push(admit(&s1, "s1", 1000, true));
            nodes.push(admit(&s2, "s2", 23, false));
            bring_up_all(&hub, &mut nodes);
            let inner = hub.inner.lock().unwrap();
            let mixed = inner.clusters.iter().any(|g| {
                let t = g.plan.members.iter().filter(|m| m.node_id == a.node_id() || m.node_id == b.node_id()).count();
                t > 0 && t < g.plan.members.len()
            });
            drop(inner);
            if trust_list {
                assert!(!mixed, "a trusted copy never takes a stranger");
            }
            let mut heads = Vec::new();
            while let Some(slot) = hub.reserve_front_slot() {
                heads.push(slot.head.clone());
                std::mem::forget(slot);
            }
            let stranger_head = heads.iter().any(|h| *h == s1.node_id() || *h == s2.node_id());
            assert_eq!(stranger_head, stranger_gets_traffic, "trust list: {trust_list}");
        }
    }

    /// POOL29: a cluster takes as many front-door requests as its engine has
    /// slots; a freed slot is taken by the oldest waiting request; nothing
    /// is reserved while no cluster serves.
    #[tokio::test]
    async fn front_door_slots_follow_engine_slots_in_fifo_order() {
        use crate::front::{wait_turn, Queue};
        let hub = hub(Duration::ZERO);
        assert!(!hub.is_serving());
        assert!(hub.reserve_front_slot().is_none(), "nothing serves: no slot");
        let (_h, _w, gen) = serving_pair(&hub);
        assert!(hub.is_serving());
        // The test model has 2 slots.
        let a = hub.reserve_front_slot().unwrap();
        let b = hub.reserve_front_slot().unwrap();
        assert_eq!((a.generation, b.generation), (gen, gen));
        assert!(hub.reserve_front_slot().is_none(), "full cluster");

        let q = Queue::default();
        let t1 = q.join("k").unwrap();
        let t2 = q.join("k").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let hub2 = hub.clone();
        let second = async { wait_turn(&hub2, &q, &t2, deadline).await };
        let first = async { wait_turn(&hub, &q, &t1, deadline).await };
        // Both slots free; batch work leaves one of them for a try, so the
        // first ticket gets a slot and the second waits.
        drop(a);
        drop(b);
        let (s1, s2) = tokio::join!(first, async {
            tokio::time::timeout(Duration::from_millis(800), second).await
        });
        assert!(s1.is_some(), "oldest request gets the freed slot");
        assert!(s2.is_err(), "the second waits: the last slot is kept for a try");
    }

    /// A try starts in seconds even when batch work
    /// fills the queue, because batch never takes the last slot. Negative
    /// control: with nothing kept free, batch takes both.
    #[tokio::test]
    async fn batch_leaves_a_slot_for_a_try() {
        use crate::front::{wait_turn, Queue, DEMO_HOLDER};
        let hub = hub(Duration::ZERO);
        let (_h, _w, _gen) = serving_pair(&hub);
        let q = Queue::default();
        q.set_priority(DEMO_HOLDER);
        let soon = || Instant::now() + Duration::from_millis(300);
        let b1 = q.join("batch").unwrap();
        let (_s1, _r1) = wait_turn(&hub, &q, &b1, soon()).await.expect("batch runs on one slot");
        let b2 = q.join("batch").unwrap();
        assert!(wait_turn(&hub, &q, &b2, soon()).await.is_none(), "batch never takes the last slot");
        drop(b2);
        let t = q.join(DEMO_HOLDER).unwrap();
        assert!(wait_turn(&hub, &q, &t, soon()).await.is_some(), "the try starts at once");
        // Control: a reservation that keeps nothing free lets batch fill it.
        let hub2 = hub_with_pair();
        let x = hub2.reserve_front_slot_keeping(0);
        let y = hub2.reserve_front_slot_keeping(0);
        assert!(x.is_some() && y.is_some());
    }

    fn hub_with_pair() -> Arc<PoolHub> {
        let h = hub(Duration::ZERO);
        let _ = serving_pair(&h);
        h
    }

    /// ESC-6: one slot counter per cluster. A member's API link and a demo
    /// request take engine slots the front door then does not hand out;
    /// route() picks the cluster with live room. Negative control: when the
    /// member's link closes, the slot is the front door's again.
    #[test]
    fn members_demo_and_front_door_share_one_slot_count() {
        let hub = hub_with(pair_cfg());
        let (head, _worker, gen) = serving_pair(&hub);
        let mut member = join(&hub, "m", 0);
        member.drain();
        let (_s, link) = hub.open_link(&member.id(), &head.id(), LinkPurpose::Api, gen).unwrap();
        let front = hub.reserve_front_slot().expect("one of two slots left");
        assert!(hub.reserve_front_slot().is_none(), "the member's request holds the other");
        assert!(matches!(hub.open_demo_link(), Err(LinkError::Busy)), "the demo waits its turn too");
        drop(link);
        let again = hub.reserve_front_slot().expect("the member is done: its slot is free");
        drop((front, again));
        let (_s, _demo, demo_guard, _) = hub.open_demo_link().unwrap();
        let _a = hub.reserve_front_slot().unwrap();
        assert!(hub.reserve_front_slot().is_none(), "the demo holds a slot");
        drop(demo_guard);
        assert!(hub.reserve_front_slot().is_some());
    }

    /// INT-5: the relay knows a stream before its offer reaches the target,
    /// so a target that accepts at once finds it. Negative control: another
    /// node cannot claim it.
    #[test]
    fn a_link_is_registered_before_it_is_offered() {
        let hub = hub_with(pair_cfg());
        let (mut head, _worker, gen) = serving_pair(&hub);
        head.drain();
        let mut member = join(&hub, "m", 0);
        let (stream, _guard) = hub.open_link(&member.id(), &head.id(), LinkPurpose::Api, gen).unwrap();
        let offered = head.drain().into_iter().find_map(|m| match m {
            ToNode::Link(o) => Some(o.stream),
            _ => None,
        });
        assert_eq!(offered.as_deref(), Some(stream.as_str()));
        member.drain();
        assert!(matches!(hub.relay.claim(&stream, &member.id()), Err(crate::relay::AcceptError::WrongNode)));
        assert!(hub.relay.claim(&stream, &head.id()).is_ok(), "already registered when the offer arrived");
    }

    /// POOL37: lenders earn what their head reports, in proportion to the
    /// bytes they hold. Negative controls: a node not in the copy earns
    /// nothing, and a cluster adopted after a restart is not credited
    /// again for what it served before.
    #[test]
    fn lenders_earn_from_their_heads_reports() {
        let hub = hub_with(pair_cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let reserve = join(&hub, "r", 23);
        let report = |predicted: u64| {
            ToCoordinator::Stats(HeadStats { generation: gen, predicted_tokens_total: predicted, ..HeadStats::default() })
        };
        hub.on_message(&head.id(), report(100));
        hub.on_message(&head.id(), report(300));
        let (h, w) = (hub.ledger.node(&head.id()), hub.ledger.node(&worker.id()));
        assert_eq!((h.tokens_served, w.tokens_served), (300, 300));
        assert!((h.credits + w.credits - 300.0).abs() < 1e-6 && h.credits > 0.0 && w.credits > 0.0);
        assert_eq!(h.tokens_as_head, 300);
        assert_eq!(hub.ledger.node(&reserve.id()).credits, 0.0);

        let (hk, ha, wk, wa) = live_pair();
        let gen = ha.generation;
        let hub = restarted_hub(pair_cfg(), gen);
        let _w = rejoin(&hub, wk, "w", Some(wa));
        let h = rejoin(&hub, hk, "h", Some(ha));
        let stats = |p: u64| ToCoordinator::Stats(HeadStats { generation: gen, predicted_tokens_total: p, ..HeadStats::default() });
        hub.on_message(&h.id(), stats(5000));
        assert_eq!(hub.ledger.node(&h.id()).tokens_served, 0, "served before the restart");
        hub.on_message(&h.id(), stats(5040));
        assert_eq!(hub.ledger.node(&h.id()).tokens_served, 40, "what it serves now counts");
    }

    /// POOL38: /metrics carries slots, live counts, speed and links per
    /// cluster, and nodes by state.
    #[test]
    fn metrics_follow_the_pool() {
        let hub = hub_with(pair_cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let _slot = hub.reserve_front_slot().unwrap();
        let link = hyverk_pool::protocol::LinkStats { net: String::new(), node_id: worker.id(), path: "relay".into(), rtt_ms: 30, waits: 100, wait_ms: 4000 };
        hub.on_message(&head.id(), ToCoordinator::Stats(HeadStats { generation: gen, predicted_tps: 6.5, links: vec![link], ..Default::default() }));
        let text = crate::metrics::render(&hub.metrics(2));
        for line in [
            "hyverk_queue_length 2".to_string(),
            "hyverk_front_in_flight 1".to_string(),
            "hyverk_nodes{state=\"online\"} 2".to_string(),
            format!("hyverk_cluster_active{{generation=\"{gen}\"}} 1"),
            format!("hyverk_cluster_tokens_per_second{{generation=\"{gen}\"}} 6.5"),
            format!("hyverk_link_ms_per_wait{{generation=\"{gen}\",worker=\"{}\",path=\"relay\"}} 40.000", short(&worker.id())),
        ] {
            assert!(text.lines().any(|l| l == line), "missing {line:?}");
        }
    }

    /// ESC-5: the public feed lists at most PUBLIC_NODES nodes, members
    /// first, counts the rest, and shows every node by alias, trusted or
    /// not: no host name is published (monitor redesign). Negative
    /// control: the alias is the key's, so it is stable and distinct.
    #[test]
    fn the_public_feed_is_capped_and_hides_strangers_names() {
        let a = NodeKey::generate();
        let trusted: std::collections::HashSet<String> = [a.node_id()].into_iter().collect();
        let hub = hub_with(PoolConfig { trusted: Some(trusted), max_nodes_per_ip: 1000, ..pair_cfg() });
        let (tx, _rx) = unbounded_channel();
        hub.admit("n", hello(&a, "n", "studio-mac", 23), None, tx).unwrap();
        let others: Vec<FakeNode> = (0..PUBLIC_NODES + 5).map(|i| join(&hub, &format!("jdoe-laptop-{i}"), 1)).collect();
        let st = hub.stats();
        assert_eq!(st.nodes.len(), PUBLIC_NODES);
        assert_eq!(st.nodes_total, PUBLIC_NODES + 6);
        assert!(st.nodes.iter().all(|n| n.name != "studio-mac"), "a trusted node's host name is not published either");
        assert!(st.nodes.iter().all(|n| !n.name.starts_with("jdoe")), "no stranger's host name is published");
        assert!(st.nodes.iter().any(|n| n.name == public_alias(&a.node_id())), "the trusted node shows by its alias");
        let json = serde_json::to_string(&st).unwrap();
        assert!(!json.contains("studio-mac") && !json.contains("jdoe-laptop"), "no host name anywhere in the feed");
        let aliases: std::collections::HashSet<&str> = st.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(aliases.len(), st.nodes.len(), "aliases are distinct");
        drop(others);
    }

    /// SEC-4: a worker offering plain RPC on a public address is driven
    /// over links instead. Negative control: a private address is used.
    #[test]
    fn direct_rpc_needs_a_private_address() {
        for (host, used) in [("203.0.113.7", false), ("192.168.1.7", true)] {
            let hub = hub_with(pair_cfg());
            let mut nodes = Vec::new();
            for name in ["a", "b"] {
                let key = NodeKey::generate();
                let (tx, rx) = unbounded_channel();
                let mut h = hello(&key, "n", name, 23);
                h.direct = Some(DirectRpc { host: host.into(), port: 50052 });
                let session = hub.admit("n", h, None, tx).unwrap();
                nodes.push(FakeNode { key, rx, session });
            }
            let gen = hub.status().generation.unwrap();
            let mut head_role = None;
            for _ in 0..2 {
                for n in nodes.iter_mut() {
                    for m in n.drain() {
                        if let ToNode::Assign(a) = m {
                            match a.role {
                                Role::Worker { .. } => hub.on_message(&n.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready }),
                                r @ Role::Head { .. } => head_role = Some(r),
                            }
                        }
                    }
                }
            }
            let Some(Role::Head { peers, .. }) = head_role else { panic!("no head") };
            assert_eq!(peers[0].direct.is_some(), used, "{host}");
        }
    }

    /// ESC-7: the per-address cap counts IPv6 by /64. Negative control: a
    /// different /64 is another address.
    #[test]
    fn ipv6_addresses_count_by_their_64() {
        let hub = hub_with(PoolConfig { max_nodes_per_ip: 2, ..PoolConfig::default() });
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        join_from(&hub, "a", 0, ip("2001:db8:5:6::1")).unwrap();
        join_from(&hub, "b", 0, ip("2001:db8:5:6::ffff")).unwrap();
        assert!(join_from(&hub, "c", 0, ip("2001:db8:5:6:1::9")).is_err(), "same /64");
        assert!(join_from(&hub, "d", 0, ip("2001:db8:5:7::1")).is_ok(), "another /64");
        assert_eq!(ip_group("::ffff:1.2.3.4".parse().unwrap()), "1.2.3.4".parse::<IpAddr>().unwrap());
    }

    /// ESC-7: the replay cache has a cap. Negative control: below it,
    /// fresh nonces pass and a repeat is still refused.
    #[test]
    fn the_replay_cache_is_capped() {
        let hub = hub(Duration::ZERO);
        assert!(hub.remember_nonce("n", "a"));
        assert!(!hub.remember_nonce("n", "a"));
        {
            let far = unix_now() + 1000;
            let mut r = hub.replay.lock().unwrap();
            for i in 0..MAX_REPLAY {
                r.insert(format!("x:{i}"), far);
            }
        }
        assert!(!hub.remember_nonce("n", "b"), "full of live entries");
        hub.replay.lock().unwrap().retain(|k, _| !k.starts_with("x:1"));
        assert!(hub.remember_nonce("n", "c"), "room again");
    }

    /// ESC-6: route() follows the live count, not the head's 5 s old report.
    #[test]
    fn route_uses_live_slot_counts() {
        let hub = hub_with(pair_cfg());
        let mut nodes: Vec<FakeNode> = ["a", "b", "c", "d"].iter().map(|n| join(&hub, n, 23)).collect();
        bring_up_all(&hub, &mut nodes);
        let gens: Vec<u64> = hub.inner.lock().unwrap().clusters.iter().map(|g| g.id).collect();
        assert_eq!(gens.len(), 2);
        let viewer = join(&hub, "v", 0);
        let first = hub.route(&viewer.id()).unwrap().generation;
        let _held = hub.reserve_front_slot_on(first);
        let second = hub.route(&viewer.id()).unwrap().generation;
        assert_ne!(first, second, "the busy cluster is passed over at once");
    }

    /// POOL21: the head's link measurements show up on the worker's row.
    #[test]
    fn head_link_measurements_reach_the_worker_row() {
        let hub = hub(Duration::ZERO);
        let (head, worker, gen) = serving_pair(&hub);
        let link = hyverk_pool::protocol::LinkStats { net: String::new(),
            node_id: worker.id(),
            path: "direct".into(),
            rtt_ms: 9,
            waits: 100,
            wait_ms: 2500,
        };
        hub.on_message(&head.id(), ToCoordinator::Stats(HeadStats { generation: gen, links: vec![link], ..Default::default() }));
        let stats = hub.stats();
        let row = stats.nodes.iter().find(|n| worker.id().starts_with(&n.id)).unwrap();
        let l = row.link.as_ref().expect("worker row carries the link");
        assert_eq!((l.path.as_str(), l.rtt_ms, l.ms_per_wait), ("direct", 9, 25.0));
        // Negative control: the head's own row has no link.
        let head_row = stats.nodes.iter().find(|n| head.id().starts_with(&n.id)).unwrap();
        assert!(head_row.link.is_none());
    }

    /// A node in the pool invites another engine's endpoint onto our relay
    /// for a while. Negative controls: a stranger cannot invite, a bad id is
    /// refused, an expired invite no longer passes, and an uninvited id never did.
    #[test]
    fn relay_guests_are_invited_by_pool_nodes_and_expire() {
        let hub = hub(Duration::ZERO);
        let a = join(&hub, "a", 23);
        let guest = "ab".repeat(32);
        assert!(!hub.relay_allowed(&guest));
        assert!(hub.add_relay_guest(&"cd".repeat(32), &guest, Duration::from_secs(60)).is_err(), "stranger");
        assert!(hub.add_relay_guest(&a.id(), "xyz", Duration::from_secs(60)).is_err(), "bad id");
        hub.add_relay_guest(&a.id(), &guest.to_uppercase(), Duration::from_secs(60)).unwrap();
        assert!(hub.relay_allowed(&guest));
        assert!(!hub.relay_allowed(&"ef".repeat(32)));
        hub.add_relay_guest(&a.id(), &guest, Duration::ZERO).unwrap();
        assert!(!hub.relay_allowed(&guest), "expired");
    }

    #[test]
    fn head_waits_for_workers_and_gets_links_by_default() {
        let hub = hub(Duration::ZERO);
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"));
        let gen = hub.status().generation.unwrap();
        let x_is_worker = in_gen(&x.drain(), gen).is_some();
        let y_is_worker = in_gen(&y.drain(), gen).is_some();
        assert!(x_is_worker != y_is_worker, "exactly one worker; the head waits");
        let (worker, head) = if x_is_worker { (&x, &mut y) } else { (&y, &mut x) };

        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        let msgs = head.drain();
        let asg = in_gen(&msgs, gen).expect("head assigned after worker ready");
        let Role::Head { peers, split_bytes } = &asg.role else { panic!("expected head") };
        assert_eq!(peers, &vec![RpcPeer { node_id: worker.id(), direct: None, peer: None, devices: 1, e2e: false }]);
        assert_eq!(split_bytes.iter().sum::<u64>(), 40 * GIB);
    }

    #[test]
    fn direct_rpc_only_when_both_ends_opt_in() {
        let hub = hub(Duration::ZERO);
        let mut nodes = vec![];
        for (i, (name, direct)) in [("x", true), ("y", true)].into_iter().enumerate() {
            let key = NodeKey::generate();
            let (tx, rx) = unbounded_channel();
            let mut h = hello(&key, "n", name, 23);
            if direct {
                h.direct = Some(DirectRpc { host: format!("192.168.7.{}", 10 + i), port: 50052 });
            }
            let session = hub.admit("n", h, None, tx).unwrap();
            nodes.push(FakeNode { key, rx, session });
        }
        let gen = hub.status().generation.unwrap();
        let workers: Vec<bool> = nodes.iter_mut().map(|n| in_gen(&n.drain(), gen).is_some()).collect();
        let worker_idx = workers.iter().position(|w| *w).unwrap();
        let worker_id = nodes[worker_idx].id();
        hub.on_message(&worker_id, ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        let head = &mut nodes[1 - worker_idx];
        let msgs = head.drain();
        let Role::Head { peers, .. } = &in_gen(&msgs, gen).unwrap().role else { panic!() };
        assert!(peers[0].direct.as_deref().unwrap().starts_with("192.168.7."));
    }

    /// POOL65: a pair of nodes that both speak end-to-end links. Returns the
    /// hub's view of the head's peers and the two nodes (head first).
    fn e2e_pair(hub: &Arc<PoolHub>, speaks: [bool; 2]) -> (Vec<RpcPeer>, FakeNode, FakeNode, u64) {
        let mut nodes = vec![];
        for (name, e2e) in ["x", "y"].into_iter().zip(speaks) {
            let key = NodeKey::generate();
            let (tx, rx) = unbounded_channel();
            let mut h = hello(&key, "n", name, 23);
            h.e2e = e2e;
            let session = hub.admit("n", h, None, tx).unwrap();
            nodes.push(FakeNode { key, rx, session });
        }
        let gen = hub.status().generation.unwrap();
        let workers: Vec<bool> = nodes.iter_mut().map(|n| in_gen(&n.drain(), gen).is_some()).collect();
        let worker_idx = workers.iter().position(|w| *w).unwrap();
        hub.on_message(&nodes[worker_idx].id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        let worker = nodes.remove(worker_idx);
        let mut head = nodes.remove(0);
        let msgs = head.drain();
        let Role::Head { peers, .. } = &in_gen(&msgs, gen).unwrap().role else { panic!() };
        (peers.clone(), head, worker, gen)
    }

    #[test]
    fn e2e_links_only_when_both_ends_speak_it() {
        let both = hub(Duration::ZERO);
        let (peers, mut head, worker, gen) = e2e_pair(&both, [true, true]);
        assert!(peers[0].e2e, "both speak it: the head is told to encrypt");
        let (_, _g) = both.open_link_with(&head.id(), &worker.id(), LinkPurpose::Rpc, gen, true).unwrap();
        // The worker is told the link opens with a handshake.
        let mut worker = worker;
        let offer = worker.drain().into_iter().find_map(|m| match m {
            ToNode::Link(o) => Some(o),
            _ => None,
        });
        assert!(offer.expect("offer").e2e);
        head.drain();

        // Negative control: one end is an older node.
        let mixed = hub(Duration::ZERO);
        let (peers, head, worker, gen) = e2e_pair(&mixed, [true, false]);
        assert!(!peers[0].e2e);
        assert_eq!(
            mixed.open_link_with(&head.id(), &worker.id(), LinkPurpose::Rpc, gen, true).err(),
            Some(LinkError::NotAllowed),
            "a handshake must never reach an engine that does not expect it"
        );
        assert!(mixed.open_link_with(&head.id(), &worker.id(), LinkPurpose::Rpc, gen, false).is_ok(), "plain still works");
    }

    #[test]
    fn rpc_links_only_from_head_to_members() {
        let hub = hub(Duration::ZERO);
        let (head, worker, gen) = serving_pair(&hub);
        let outsider = join(&hub, "o", 0);

        assert!(hub.open_link(&head.id(), &worker.id(), LinkPurpose::Rpc, gen).is_ok());
        assert_eq!(
            hub.open_link(&worker.id(), &head.id(), LinkPurpose::Rpc, gen).err(),
            Some(LinkError::NotAllowed)
        );
        assert_eq!(
            hub.open_link(&outsider.id(), &worker.id(), LinkPurpose::Rpc, gen).err(),
            Some(LinkError::NotAllowed)
        );
        assert_eq!(
            hub.open_link(&head.id(), &worker.id(), LinkPurpose::Rpc, gen + 1).err(),
            Some(LinkError::NotAllowed)
        );
        assert_eq!(hub.open_link("ghost", &worker.id(), LinkPurpose::Rpc, gen).err(), Some(LinkError::UnknownNode));
    }

    #[test]
    fn api_links_go_to_the_head_with_a_per_node_cap() {
        let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, max_api_links_per_node: 2, ..Default::default() });
        let (mut head, worker, gen) = serving_pair(&hub);
        let mut consumer = join(&hub, "c", 0);
        consumer.drain();
        head.drain();

        let (stream, g1) = hub.open_link(&consumer.id(), &head.id(), LinkPurpose::Api, gen).unwrap();
        let offer = head.drain().into_iter().find_map(|m| match m {
            ToNode::Link(o) => Some(o),
            _ => None,
        });
        assert_eq!(
            offer,
            Some(LinkOffer { stream, from: consumer.id(), purpose: LinkPurpose::Api, generation: gen, e2e: false })
        );
        // The second slot stays free for a Try it visitor (POOL55).
        assert_eq!(hub.open_link(&consumer.id(), &head.id(), LinkPurpose::Api, gen).err(), Some(LinkError::Busy));
        drop(g1);
        let _g3 = hub.open_link(&consumer.id(), &head.id(), LinkPurpose::Api, gen).unwrap();

        assert_eq!(
            hub.open_link(&consumer.id(), &worker.id(), LinkPurpose::Api, gen).err(),
            Some(LinkError::NotAllowed)
        );
        assert_eq!(hub.stats().traffic.links_active, 1);
    }

    #[test]
    fn member_requests_leave_a_slot_for_a_try() {
        let hub = hub_with(PoolConfig { upgrade_after: Duration::ZERO, max_api_links_per_node: 4, ..Default::default() });
        let (mut head, _worker, gen) = serving_pair(&hub);
        let mut a = join(&hub, "a", 0);
        let mut b = join(&hub, "b", 0);
        a.drain();
        b.drain();
        head.drain();

        let _job = hub.open_link(&a.id(), &head.id(), LinkPurpose::Api, gen).unwrap();
        assert_eq!(
            hub.open_link(&b.id(), &head.id(), LinkPurpose::Api, gen).err(),
            Some(LinkError::Busy),
            "a second member job would take the last slot"
        );
        let _try = hub.open_demo_link().expect("the visitor gets the slot left free");
    }

    #[test]
    fn link_opens_are_rate_limited() {
        let hub = hub_with(PoolConfig {
            upgrade_after: Duration::ZERO,
            link_burst: 3.0,
            link_rate_per_sec: 0.0,
            ..Default::default()
        });
        let (head, worker, gen) = serving_pair(&hub);
        for _ in 0..3 {
            assert!(hub.open_link(&head.id(), &worker.id(), LinkPurpose::Rpc, gen).is_ok());
        }
        assert_eq!(
            hub.open_link(&head.id(), &worker.id(), LinkPurpose::Rpc, gen).err(),
            Some(LinkError::RateLimited)
        );
    }

    #[test]
    fn head_stats_feed_traffic_and_only_the_head_counts() {
        let hub = hub(Duration::ZERO);
        let (head, worker, gen) = serving_pair(&hub);
        let s = |req, tok| HeadStats {
            generation: gen,
            requests_total: req,
            requests_active: 1,
            prompt_tokens_total: 10,
            predicted_tokens_total: tok,
            predicted_tps: 25.0,
            links: vec![],
        };
        hub.on_message(&head.id(), ToCoordinator::Stats(s(1, 100)));
        hub.on_message(&worker.id(), ToCoordinator::Stats(s(999, 999_999)));
        let st = hub.stats();
        assert_eq!(st.traffic.tokens_total, 100);
        assert_eq!(st.traffic.requests_total, 1);
        assert_eq!(st.traffic.single_stream_tps, 25.0);
        assert_eq!(st.traffic.capacity_tps, 50.0);
        assert_eq!(st.history.len(), 1);
        assert_eq!(st.nodes.iter().filter(|n| n.role == Some("head")).count(), 1);
        assert!(st.nodes.iter().all(|n| n.id.len() == 12));
    }

    /// The rate window splits generated tokens by cluster and keeps the
    /// prompt tokens apart: the clusters' rates add up to the network's,
    /// and input never counts as output. Negative control: a cluster that
    /// reported nothing new has no rate.
    #[test]
    fn rates_split_by_cluster_and_by_direction() {
        let mut t = Traffic::default();
        let t0 = Instant::now();
        let s = |generation, prompt, tok| HeadStats {
            generation,
            prompt_tokens_total: prompt,
            predicted_tokens_total: tok,
            ..HeadStats::default()
        };
        t.record(t0, &s(7, 0, 0));
        t.record(t0, &s(9, 0, 0));
        t.record(t0, &s(11, 0, 0));
        t.record(t0 + Duration::from_secs(5), &s(7, 400, 100));
        t.record(t0 + Duration::from_secs(5), &s(9, 0, 50));
        t.record(t0 + Duration::from_secs(5), &s(11, 0, 0));
        assert!((t.tokens_per_sec - 30.0).abs() < 1e-9, "150 tokens over 5 s: {}", t.tokens_per_sec);
        assert!((t.prompt_tokens_per_sec - 80.0).abs() < 1e-9, "400 prompt tokens over 5 s");
        assert!((t.cluster_tps[&7] - 20.0).abs() < 1e-9);
        assert!((t.cluster_tps[&9] - 10.0).abs() < 1e-9);
        assert_eq!(t.cluster_tps.get(&11).copied().unwrap_or(0.0), 0.0);
        let sum: f64 = t.cluster_tps.values().sum();
        assert!((sum - t.tokens_per_sec).abs() < 1e-9);
        assert!((t.history.back().unwrap().prompt_tokens_per_sec - 80.0).abs() < 1e-9);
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
    fn floor_of_two_waits_instead_of_serving_on_one_machine() {
        let cfg = PoolConfig {
            upgrade_after: Duration::ZERO,
            policy: Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2),
            ..PoolConfig::default()
        };
        let hub = hub_with(cfg);
        let mut a = join(&hub, "a", 23);
        assert!(assignment(&a.drain()).is_none(), "one machine alone never serves");
        let s = hub.status();
        assert_eq!(s.state, PoolState::Idle);
        let w = s.waiting.expect("says what it waits for");
        assert_eq!((w.min_members, w.nodes_lending), (2, 1));
        assert!(hub.stats().waiting.is_some());

        let mut b = join(&hub, "b", 23);
        // The worker is assigned first; the head follows once it is up.
        let (ma, mb) = (a.drain(), b.drain());
        assert!(assignment(&ma).is_some() || assignment(&mb).is_some(), "the second machine completes a copy");
        assert_eq!((hub.status().state, hub.status().members), (PoolState::Forming, 2));
        assert!(hub.status().waiting.is_none());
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
        hub.tick();
        assert_eq!(hub.status().state, PoolState::Idle);
    }

    /// A head that fails while its worker is away is not benched: the pool
    /// forms again as soon as the worker is back. Negative control: the
    /// same failure with every member present benches the head.
    #[test]
    fn a_head_that_fails_because_its_worker_left_is_not_benched() {
        let run = |worker_away: bool| -> bool {
            let hub = hub_with(pair_cfg());
            let (head, worker, gen) = serving_pair(&hub);
            {
                let mut inner = hub.inner.lock().unwrap();
                let long_ago = Instant::now() - Duration::from_secs(600);
                for n in inner.nodes.values_mut() {
                    n.joined = long_ago;
                }
                if worker_away {
                    inner.nodes.get_mut(&worker.id()).unwrap().away_since = Some(Instant::now());
                }
            }
            hub.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Failed { detail: "engine crashed".into() } });
            let benched = hub.inner.lock().unwrap().benched_until.contains_key(&head.id());
            benched
        };
        assert!(!run(true), "worker away: the head is not benched");
        assert!(run(false), "negative control: all members present, the head is benched");
    }

    /// POOL54: llama.cpp aborts the head when an RPC peer's link drops, with
    /// every member still connected to the hub. The first abort reforms the
    /// copy at once; a second within the window is the head's own fault and
    /// benches it, so a head that keeps aborting does not reload forever.
    #[test]
    fn head_aborts_strike_the_worker_and_a_repeat_offender_is_left_out() {
        // The worker that broke two copies stays out while a third machine
        // can take its place, and stays in when none can (negative control).
        for (b_budget, left_out) in [(22, true), (10, false)] {
            let hub = hub_with(PoolConfig {
                policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
                ..Default::default()
            });
            let mut nodes = vec![join(&hub, "a", 22), join(&hub, "c", 21)];
            serve_all(&hub, &mut nodes);
            {
                let mut inner = hub.inner.lock().unwrap();
                let long_ago = Instant::now() - Duration::from_secs(600);
                for n in inner.nodes.values_mut() {
                    n.joined = long_ago;
                }
            }
            let abort = EngineState::Failed { detail: "head exited: signal: 6 (SIGABRT)".into() };
            let mut worker = String::new();
            for round in 0..2 {
                let (gen, head, w) = {
                    let inner = hub.inner.lock().unwrap();
                    let g = &inner.clusters[0];
                    (g.id, g.plan.head().to_string(), g.plan.members[1].node_id.clone())
                };
                assert!(round == 0 || w == worker, "the same pair forms again");
                worker = w;
                hub.on_message(&head, ToCoordinator::Engine { generation: gen, state: abort.clone() });
                assert!(!hub.inner.lock().unwrap().benched_until.contains_key(&head), "a peer abort never benches the head");
                serve_all(&hub, &mut nodes);
                assert_eq!(hub.status().state, PoolState::Serving, "a copy forms again at once");
            }
            assert!(struck_out(&hub.inner.lock().unwrap().strikes, &worker, Instant::now()));
            nodes.push(join(&hub, "b", b_budget));
            serve_all(&hub, &mut nodes);
            let in_copy = hub.stats().nodes.iter().any(|n| n.id == short(&worker) && n.cluster.is_some());
            assert_eq!(!in_copy, left_out, "b lends {b_budget}");
            assert_eq!(hub.status().state, PoolState::Serving);
        }
    }

    /// Strikes leave a node out for a while that doubles, and age out.
    #[test]
    fn strikes_back_off_and_age_out() {
        let t0 = Instant::now();
        let mut m: HashMap<String, Vec<Instant>> = HashMap::new();
        m.insert("n".into(), vec![t0]);
        assert!(!struck_out(&m, "n", t0), "one strike is not enough");
        m.get_mut("n").unwrap().push(t0);
        assert!(struck_out(&m, "n", t0 + STRIKE_OUT_BASE - Duration::from_secs(1)));
        assert!(!struck_out(&m, "n", t0 + STRIKE_OUT_BASE), "back on probation");
        m.get_mut("n").unwrap().push(t0);
        assert!(struck_out(&m, "n", t0 + STRIKE_OUT_BASE), "a third strike doubles the time out");
        assert!(!struck_out(&m, "n", t0 + STRIKE_WINDOW), "old strikes age out");
    }

    #[test]
    fn pausing_lending_keeps_route_access_but_leaves_plan() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let mut b = join(&hub, "b", 23);
        a.drain();
        b.drain();
        hub.on_message(&b.id(), ToCoordinator::Lending { lending: false, budget_bytes: 23 * GIB, paused: None, ram_budget_bytes: None });
        let st = hub.status();
        assert_eq!(st.model_id.as_deref(), Some("small"));
        assert_eq!(st.nodes_lending, 1);
        assert_eq!(st.nodes_online, 2);
        assert_ne!(hub.route(&b.id()), Err(RouteError::UnknownNode));
    }

    #[test]
    fn power_pause_shows_on_the_dashboard_and_leaves_the_plan() {
        let hub = hub(Duration::ZERO);
        let mut a = join(&hub, "a", 23);
        let mut b = join(&hub, "b", 23);
        a.drain();
        b.drain();
        let pause = |reason: &str| ToCoordinator::Lending { lending: false, budget_bytes: 0, paused: Some(reason.into()), ram_budget_bytes: None };
        hub.on_message(&b.id(), pause("on_battery"));
        let node = |hub: &PoolHub| hub.stats().nodes.into_iter().find(|n| b.id().starts_with(&n.id)).unwrap();
        assert_eq!(node(&hub).paused, Some("on_battery"));
        assert_eq!(hub.status().nodes_lending, 1);
        // Only known reasons reach the public page.
        hub.on_message(&b.id(), pause("<script>"));
        assert_eq!(node(&hub).paused, None);
        hub.on_message(&b.id(), pause("low_power"));
        assert_eq!(node(&hub).paused, Some("low_power"));
        hub.on_message(&b.id(), ToCoordinator::Lending { lending: true, budget_bytes: 23 * GIB, paused: Some("on_battery".into()), ram_budget_bytes: None });
        assert_eq!(node(&hub).paused, None, "a lending node is never shown as paused");
        assert_eq!(hub.status().nodes_lending, 2);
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

    /// Bring every cluster to serving: workers first, then heads.
    fn serve_all(hub: &Arc<PoolHub>, nodes: &mut [FakeNode]) {
        for _ in 0..2 {
            let msgs: Vec<(String, Vec<ToNode>)> = nodes.iter_mut().map(|n| (n.id(), n.drain())).collect();
            for (id, ms) in msgs {
                for m in ms {
                    if let ToNode::Assign(a) = m {
                        hub.on_message(&id, ToCoordinator::Engine { generation: a.generation, state: EngineState::Ready });
                    }
                }
            }
        }
    }

    /// The fixed model needed three machines, one
    /// left, the other two served nothing. With a fallback delay the two
    /// step down to what they can hold; without one (negative control) the
    /// pool stays idle.
    #[test]
    fn two_machines_serve_a_smaller_model_when_the_fixed_one_no_longer_fits() {
        let cfg = |fallback| PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            fallback_after: fallback,
            ..Default::default()
        };
        let hub = hub_with(cfg(Some(Duration::ZERO)));
        let mut nodes = vec![join(&hub, "a", 12), join(&hub, "b", 12)];
        serve_all(&hub, &mut nodes);
        let st = hub.status();
        assert_eq!(st.state, PoolState::Serving);
        assert_ne!(st.model_id.as_deref(), Some("mid"));

        let idle = hub_with(cfg(None));
        let mut nodes = vec![join(&idle, "a", 12), join(&idle, "b", 12)];
        serve_all(&idle, &mut nodes);
        assert_eq!(idle.status().clusters, 0);
    }

    #[test]
    fn fixed_model_forms_a_second_cluster_and_routes_to_the_free_one() {
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())),
            ..Default::default()
        };
        let hub = hub_with(cfg);
        let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
        serve_all(&hub, &mut nodes);
        assert_eq!(hub.status().clusters, 1);
        assert_eq!(hub.status().state, PoolState::Serving);

        // The fourth machine makes a second copy of "mid"; the first stays.
        let first = hub.status().generation.unwrap();
        nodes.push(join(&hub, "d", 23));
        serve_all(&hub, &mut nodes);
        let s = hub.stats();
        assert_eq!(s.clusters.len(), 2);
        assert!(s.clusters.iter().all(|c| c.model_id == "mid" && c.machines == 2));
        assert!(s.clusters.iter().any(|c| c.generation == first));
        assert_eq!(s.nodes.iter().filter(|n| n.cluster.is_some()).count(), 4);

        // The busy cluster is skipped.
        let busy = s.clusters[0].generation;
        let busy_head = hub.inner.lock().unwrap().clusters.iter().find(|g| g.id == busy).unwrap().plan.head().to_string();
        hub.on_message(
            &busy_head,
            ToCoordinator::Stats(HeadStats { generation: busy, requests_active: 2, ..Default::default() }),
        );
        let r = hub.route(&nodes[0].id()).unwrap();
        assert_ne!(r.generation, busy);

        // A member of one cluster leaves: only that cluster goes.
        let other = s.clusters.iter().find(|c| c.generation != busy).unwrap().generation;
        let leaving = {
            let inner = hub.inner.lock().unwrap();
            inner.clusters.iter().find(|g| g.id == other).unwrap().plan.members[1].node_id.clone()
        };
        let i = nodes.iter().position(|n| n.id() == leaving).unwrap();
        let gone = nodes.remove(i);
        hub.disconnect(&gone.id(), gone.session);
        let s = hub.stats();
        assert_eq!(s.clusters.len(), 1);
        assert_eq!(s.clusters[0].generation, busy);
    }

    fn head_stats(generation: u64, active: u32, waits: u64, worker: Option<&str>) -> ToCoordinator {
        ToCoordinator::Stats(HeadStats {
            generation,
            requests_active: active,
            links: worker
                .map(|w| hyverk_pool::protocol::LinkStats { node_id: w.into(), path: "direct".into(), waits, ..Default::default() })
                .into_iter()
                .collect(),
            ..Default::default()
        })
    }

    /// Audit INT-3: a head with requests in flight and no RPC work is hung;
    /// its cluster is reformed. Negative controls: work that advances, no
    /// request in flight, and a head that reports no links all keep it.
    #[test]
    fn a_head_that_holds_requests_and_does_no_work_is_reformed() {
        let cfg = || PoolConfig { upgrade_after: Duration::ZERO, hung_after: Duration::from_nanos(1), ..PoolConfig::default() };
        let hub = hub_with(cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let w = worker.id();
        hub.on_message(&head.id(), head_stats(gen, 1, 10, Some(&w)));
        hub.on_message(&head.id(), head_stats(gen, 1, 25, Some(&w)));
        hub.on_message(&head.id(), head_stats(gen, 0, 25, Some(&w)));
        hub.on_message(&head.id(), head_stats(gen, 0, 25, Some(&w)));
        hub.on_message(&head.id(), head_stats(gen, 1, 25, None));
        hub.on_message(&head.id(), head_stats(gen, 1, 25, None));
        assert_eq!(hub.status().generation, Some(gen), "working, idle or unmeasured: kept");
        assert!(hub.is_serving());

        hub.on_message(&head.id(), head_stats(gen, 1, 40, Some(&w)));
        std::thread::sleep(Duration::from_millis(2));
        hub.on_message(&head.id(), head_stats(gen, 1, 40, Some(&w)));
        std::thread::sleep(Duration::from_millis(2));
        hub.on_message(&head.id(), head_stats(gen, 1, 40, Some(&w)));
        assert!(!hub.is_serving(), "the hung cluster no longer takes requests");
        assert_eq!(hub.status().generation, Some(gen + 1), "and the same machines form again");

        // The check can be turned off.
        let off = hub_with(PoolConfig { hung_after: Duration::ZERO, ..cfg() });
        let (head, worker, gen) = serving_pair(&off);
        for _ in 0..3 {
            off.on_message(&head.id(), head_stats(gen, 1, 40, Some(&worker.id())));
        }
        assert!(off.is_serving());
    }

    /// A head whose engine fails every request (500 "Compute error") while
    /// its node keeps pinging is reformed after `failing_after` failures in
    /// a row. Negative controls: an answer in between resets the count; a
    /// failure from an older generation is ignored; zero turns it off.
    #[test]
    fn a_head_that_fails_every_request_is_reformed() {
        let cfg = || PoolConfig { upgrade_after: Duration::ZERO, failing_after: 3, ..PoolConfig::default() };
        let hub = hub_with(cfg());
        let (_head, _worker, gen) = serving_pair(&hub);
        hub.record_answer(gen, false);
        hub.record_answer(gen, false);
        hub.record_answer(gen, true);
        hub.record_answer(gen, false);
        hub.record_answer(gen, false);
        hub.record_answer(gen - 1, false);
        hub.record_answer(gen + 7, false);
        assert!(hub.is_serving(), "an answer in between resets the count");
        assert_eq!(hub.status().generation, Some(gen));
        hub.record_answer(gen, false);
        assert!(!hub.is_serving(), "the failing copy takes no more requests");
        assert_eq!(hub.status().generation, Some(gen + 1), "and the same machines form again");

        let off = hub_with(PoolConfig { failing_after: 0, ..cfg() });
        let (_h, _w, gen) = serving_pair(&off);
        for _ in 0..10 {
            off.record_answer(gen, false);
        }
        assert!(off.is_serving(), "the check can be turned off");
    }

    /// Audit ESC-1: download progress, once a second per node, must not
    /// replan the pool. Negative control: a worker turning ready does, and
    /// the head gets its assignment.
    #[test]
    fn download_progress_does_not_replan_the_pool() {
        let hub = hub(Duration::ZERO);
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        let gen = hub.status().generation.unwrap();
        let x_is_worker = in_gen(&x.drain(), gen).is_some();
        y.drain();
        let (mut head, worker) = if x_is_worker { (y, x) } else { (x, y) };

        let before = hub.replans.load(Ordering::Relaxed);
        for done in 0..50u64 {
            let state = EngineState::Downloading { done_bytes: done * GIB, total_bytes: 50 * GIB };
            hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state });
        }
        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Starting });
        assert_eq!(hub.replans.load(Ordering::Relaxed), before, "progress replans nothing");
        assert!(assignment(&head.drain()).is_none());

        hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        assert_eq!(hub.replans.load(Ordering::Relaxed), before + 1);
        assert!(matches!(assignment(&head.drain()).unwrap().role, Role::Head { .. }));
    }

    /// Audit PERF-1: a cluster whose head reports an RPC stream on the hub
    /// relay says so in the public stats. Negative control: a direct one.
    #[test]
    fn a_cluster_whose_rpc_goes_through_the_hub_says_so() {
        let hub = hub(Duration::ZERO);
        let (head, worker, gen) = serving_pair(&hub);
        let report = |path: &str| {
            let mut s = HeadStats { generation: gen, ..Default::default() };
            s.links = vec![hyverk_pool::protocol::LinkStats { node_id: worker.id(), path: path.into(), ..Default::default() }];
            hub.on_message(&head.id(), ToCoordinator::Stats(s));
            hub.stats().clusters[0].rpc_through_hub
        };
        assert_eq!(report("direct"), 0);
        assert_eq!(report("hub"), 1);
    }

    /// Audit INT-2: a hub that starts later never reuses a generation id.
    /// Negative control: the old scheme, every hub from 1, collides.
    #[test]
    fn generation_ids_do_not_repeat_across_restarts() {
        let boot = 1_795_000_000; // some day in 2026
        let first_life = first_generation(boot);
        let handed_out = first_life + 500; // 500 generations in a 10 minute life
        assert!(first_generation(boot + 600) > handed_out);
        assert_eq!(first_generation(0), 1, "a clock before 2026 still gives a valid id");

        let a = hub(Duration::ZERO);
        let _n = join(&a, "a", 23);
        let id = a.status().generation.unwrap();
        assert!(id >= first_generation(unix_now() - 5), "ids come from the clock, not from 1: {id}");
        assert_ne!(id, 1);
    }

    /// Audit INT-2: a stopping hub waits for the requests it holds.
    /// Negative control: with nothing in flight it is drained at once.
    #[tokio::test]
    async fn a_stopping_hub_finishes_what_it_holds() {
        let hub = hub(Duration::ZERO);
        let queue = crate::front::Queue::default();
        let (_head, _worker, _gen) = serving_pair(&hub);
        assert!(crate::front::drained(&hub, &queue, Duration::ZERO).await);

        let slot = hub.reserve_front_slot().unwrap();
        hub.begin_drain();
        assert!(hub.is_draining());
        assert_eq!(hub.front_in_flight(), 1);
        assert!(!crate::front::drained(&hub, &queue, Duration::from_millis(150)).await, "still answering");
        let waiter = queue.join("k").unwrap();
        drop(slot);
        assert!(!crate::front::drained(&hub, &queue, Duration::from_millis(150)).await, "one still queued");
        drop(waiter);
        assert!(crate::front::drained(&hub, &queue, Duration::from_secs(2)).await);
    }

    /// Two copies of "mid" (40 GiB) on 30+30 each, then two 12 GiB machines
    /// that cannot form a third alone but can close one each: once stable,
    /// placement wants three copies where two run.
    fn fragmented(hub: &Arc<PoolHub>) -> (Vec<FakeNode>, Vec<u64>) {
        let mut nodes = vec![join(hub, "p", 30), join(hub, "q", 30)];
        serve_all(hub, &mut nodes);
        nodes.extend([join(hub, "r", 30), join(hub, "s", 30)]);
        serve_all(hub, &mut nodes);
        nodes.extend([join(hub, "w", 12), join(hub, "x", 12)]);
        serve_all(hub, &mut nodes);
        let running: Vec<u64> = hub.stats().clusters.iter().map(|c| c.generation).collect();
        assert_eq!(running.len(), 2);
        (nodes, running)
    }

    fn rolling() -> PoolConfig {
        PoolConfig {
            upgrade_after: Duration::from_millis(40),
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())),
            ..PoolConfig::default()
        }
    }

    /// Audit ESC-3: a repack moves one cluster at a time. Without the
    /// rolling step both serving clusters were released in the same instant
    /// and nothing served until the new ones loaded.
    #[test]
    fn a_repack_moves_one_cluster_at_a_time() {
        let hub = hub_with(rolling());
        let (mut nodes, before) = fragmented(&hub);
        std::thread::sleep(Duration::from_millis(60));
        hub.tick(); // the pool is stable: the repack begins
        let old = |hub: &PoolHub| -> Vec<u64> {
            hub.stats().clusters.iter().map(|c| c.generation).filter(|g| before.contains(g)).collect()
        };
        let stayed = old(&hub);
        assert_eq!(stayed.len(), 1, "one of the two copies keeps serving through the move");
        assert!(hub.is_serving());
        assert!(hub.stats().clusters.len() >= 2, "and a new copy is forming");

        // While a copy forms nothing else moves; step by step it ends at three.
        hub.tick();
        assert_eq!(old(&hub), stayed);
        for _ in 0..4 {
            serve_all(&hub, &mut nodes);
            hub.tick();
            assert!(hub.is_serving(), "never a moment with nothing serving");
        }
        let st = hub.stats();
        assert_eq!(st.clusters.iter().filter(|c| c.state == PoolState::Serving).count(), 3);
        assert_eq!(old(&hub), stayed, "the copy that stayed was never reloaded");
    }

    /// Audit ESC-3: an upgrade that needs every machine waits for requests
    /// in flight instead of cutting them. Negative control: once they end,
    /// the upgrade happens.
    #[test]
    fn an_upgrade_waits_for_requests_in_flight() {
        let hub = hub(Duration::from_millis(40));
        let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23)];
        serve_all(&hub, &mut nodes);
        assert_eq!(hub.status().model_id.as_deref(), Some("small"));
        let gen = hub.status().generation;

        let slot = hub.reserve_front_slot().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        hub.tick();
        assert_eq!(hub.status().generation, gen, "a request is running: nothing is released");
        assert!(hub.is_serving());

        drop(slot);
        // POOL72: the upgrade also needs the model on disk.
        hold(&hub, &nodes, "mid");
        hub.tick();
        assert_eq!(hub.status().model_id.as_deref(), Some("mid"));
    }

    /// Every node in `nodes` holds `model` on disk, as its hello would say.
    fn hold(hub: &PoolHub, nodes: &[FakeNode], model: &str) {
        let mut inner = hub.inner.lock().unwrap();
        for n in nodes {
            inner.nodes.get_mut(&n.id()).unwrap().hello.cached_models.push(model.into());
        }
    }

    /// Audit ESC-3: with another copy to take new requests, the cluster to
    /// be replaced stops taking them and goes when its last one ends.
    #[test]
    fn a_cluster_to_be_replaced_drains_when_another_serves() {
        let hub = hub_with(rolling());
        let (_nodes, before) = fragmented(&hub);
        // Every slot of both copies is taken (two each).
        let slots: Vec<FrontSlot> = (0..4).map(|_| hub.reserve_front_slot().unwrap()).collect();
        std::thread::sleep(Duration::from_millis(60));
        hub.tick();
        let now: Vec<u64> = hub.stats().clusters.iter().map(|c| c.generation).collect();
        assert_eq!(now, before, "busy: nothing released");

        // All four requests end. One copy is draining: only the other's two
        // slots are on offer, although four are free.
        drop(slots);
        let a = hub.reserve_front_slot().unwrap();
        let b = hub.reserve_front_slot().unwrap();
        assert_eq!(a.generation, b.generation);
        assert!(hub.reserve_front_slot().is_none(), "the draining copy takes no new request");

        // The drained copy is released at the next look; the other serves on.
        hub.tick();
        let st = hub.stats();
        let left: Vec<u64> = st.clusters.iter().map(|c| c.generation).filter(|g| before.contains(g)).collect();
        assert_eq!(left, vec![a.generation]);
        assert!(st.clusters.len() >= 2);
        assert!(hub.is_serving());
    }

    /// B2 (pool-trust-and-balance): a node's request marked
    /// `"privacy": "trusted"` only goes to a copy made entirely of trusted
    /// machines. Negative control: without the mark the same lookup takes
    /// the strangers' copy, which is the only one serving.
    #[test]
    fn trusted_privacy_never_routes_to_strangers() {
        let (t1, t2) = (NodeKey::generate(), NodeKey::generate());
        let trusted: std::collections::HashSet<String> = [t1.node_id(), t2.node_id()].into_iter().collect();
        let hub = hub_with(PoolConfig { trusted: Some(trusted.clone()), max_nodes_per_ip: 1000, ..pair_cfg() });
        let admit = |key: &NodeKey, name: &str| {
            let (tx, rx) = unbounded_channel();
            let session = hub.admit("n", hello(key, "n", name, 23), None, tx).unwrap();
            FakeNode { key: NodeKey::from_secret(&key.secret_bytes()).unwrap(), rx, session }
        };
        let (s1, s2) = (NodeKey::generate(), NodeKey::generate());
        let mut strangers = vec![admit(&s1, "s1"), admit(&s2, "s2")];
        serve_all(&hub, &mut strangers);
        let asker = s1.node_id();
        let open = hub.route_with(&asker, false).expect("the strangers' copy serves");
        assert!(!trusted.contains(&open.head));
        assert_eq!(hub.route_with(&asker, true), Err(RouteError::NotServing), "no trusted copy yet: refused, not sent to strangers");
        let mut ours = vec![admit(&t1, "t1"), admit(&t2, "t2")];
        serve_all(&hub, &mut ours);
        for _ in 0..20 {
            let r = hub.route_with(&asker, true).expect("a trusted copy serves");
            assert!(trusted.contains(&r.head));
        }
        drop(strangers);
    }

    /// A hub with `old` (any engine) and `new` (needs build 12969, like
    /// Qwen4), 30 GiB each, and an admit helper that sets the engine build.
    fn engine_hub() -> (Arc<PoolHub>, impl Fn(&str, u64, Option<u32>) -> FakeNode) {
        let mut new = spec("new", 20, 30);
        new.min_engine_build = 12969;
        let cat = Catalog::from_models(vec![spec("old", 10, 30), new]).unwrap();
        let hub = Arc::new(PoolHub::new(cat, PoolConfig { upgrade_after: Duration::ZERO, ..PoolConfig::default() }));
        let h2 = hub.clone();
        let admit = move |name: &str, gib: u64, build: Option<u32>| {
            let key = NodeKey::generate();
            let (tx, rx) = unbounded_channel();
            let mut h = hello(&key, "nonce-1", name, gib);
            h.caps.as_mut().unwrap().engine_build = build;
            let session = h2.admit("nonce-1", h, None, tx).unwrap();
            FakeNode { key, rx, session }
        };
        (hub, admit)
    }

    fn copies(hub: &PoolHub) -> Vec<(String, Vec<String>)> {
        let inner = hub.inner.lock().unwrap();
        inner.clusters.iter().map(|g| (g.model.id.clone(), g.plan.members.iter().map(|m| m.node_id.clone()).collect())).collect()
    }

    /// POOL15: llama.cpp RPC changes its wire format between builds, so a
    /// copy never mixes them, and a model is only planned on an engine that
    /// loads it. A node that does not report a build counts as b12606.
    /// Negative control: two nodes on one new build do form the copy that
    /// one old and one new node, with the same memory, cannot.
    #[test]
    fn a_copy_never_mixes_engine_builds() {
        let (hub, admit) = engine_hub();
        let old = admit("old", 20, None);
        let new = admit("new", 20, Some(12977));
        hub.tick();
        assert!(copies(&hub).is_empty(), "one old and one new engine form no copy: {:?}", copies(&hub));
        drop((old, new));

        let (hub, admit) = engine_hub();
        let (a, b) = (admit("a", 20, Some(12977)), admit("b", 20, Some(12977)));
        hub.tick();
        let c = copies(&hub);
        assert_eq!(c.len(), 1, "two nodes on one build form a copy");
        assert_eq!(c[0].0, "new", "and it runs the model their engine loads");
        let mut m = c[0].1.clone();
        m.sort();
        let mut want = vec![a.id(), b.id()];
        want.sort();
        assert_eq!(m, want);
    }

    /// POOL15: nodes on the old engine still serve what it loads while the
    /// new ones serve the new model; neither group borrows from the other.
    #[test]
    fn each_engine_build_serves_what_it_loads() {
        let (hub, admit) = engine_hub();
        let olds = [admit("o1", 20, None), admit("o2", 20, Some(12606))];
        let news = [admit("n1", 20, Some(12977)), admit("n2", 20, Some(12977))];
        hub.tick();
        let mut c = copies(&hub);
        c.sort();
        assert_eq!(c.len(), 2, "{c:?}");
        let ids = |nodes: &[FakeNode]| {
            let mut v: Vec<String> = nodes.iter().map(|n| n.id()).collect();
            v.sort();
            v
        };
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v
        };
        assert_eq!(c[0].0, "new");
        assert_eq!(sorted(c[0].1.clone()), ids(&news));
        assert_eq!(c[1].0, "old", "the old engine never gets the model it cannot load");
        assert_eq!(sorted(c[1].1.clone()), ids(&olds));
    }

    /// POOL15: with a fixed model the old engine cannot load, the old group
    /// steps down at once (waiting never fixes an engine), while the new
    /// group runs the fixed model.
    #[test]
    fn a_fixed_model_too_new_for_an_engine_steps_that_group_down_at_once() {
        let mut new = spec("new", 20, 30);
        new.min_engine_build = 12969;
        let cat = Catalog::from_models(vec![spec("old", 10, 30), new]).unwrap();
        let cfg = PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("new".into())),
            fallback_after: Some(Duration::from_secs(3600)),
            upgrade_after: Duration::ZERO,
            ..PoolConfig::default()
        };
        let hub = Arc::new(PoolHub::new(cat, cfg));
        let admit = |name: &str, build: Option<u32>| {
            let key = NodeKey::generate();
            let (tx, rx) = unbounded_channel();
            let mut h = hello(&key, "nonce-1", name, 20);
            h.caps.as_mut().unwrap().engine_build = build;
            let session = hub.admit("nonce-1", h, None, tx).unwrap();
            FakeNode { key, rx, session }
        };
        let _olds = [admit("o1", None), admit("o2", None)];
        hub.tick();
        let c = copies(&hub);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].0, "old", "the old engine serves what it loads, without waiting an hour");
        let _news = [admit("n1", Some(12977)), admit("n2", Some(12977))];
        hub.tick();
        let mut models: Vec<String> = copies(&hub).into_iter().map(|(m, _)| m).collect();
        models.sort();
        assert_eq!(models, vec!["new".to_string(), "old".to_string()]);
    }

    /// ESC-3 with SEC-1: the rolling repack stays inside each trust group.
    /// No step of it puts a stranger in a copy with trusted nodes, and a
    /// copy of strangers that never comes up does not hold the trusted
    /// repack back. Negative control: the strangers do form their own copy.
    #[test]
    fn a_rolling_repack_never_mixes_trusted_nodes_with_strangers() {
        let keys: Vec<NodeKey> = (0..6).map(|_| NodeKey::generate()).collect();
        let trusted: std::collections::HashSet<String> = keys.iter().map(|k| k.node_id()).collect();
        let hub = hub_with(PoolConfig { trusted: Some(trusted.clone()), ..rolling() });
        let admit = |key: &NodeKey, name: &str, gib: u64| {
            let (tx, rx) = unbounded_channel();
            let mut h = hello(key, "nonce-1", name, gib);
            h.cached_models = vec!["mid".into()];
            let session = hub.admit("nonce-1", h, None, tx).unwrap();
            FakeNode { key: NodeKey::from_secret(&key.secret_bytes()).unwrap(), rx, session }
        };
        let mixed = || {
            let inner = hub.inner.lock().unwrap();
            inner.clusters.iter().any(|g| {
                let t = g.plan.members.iter().filter(|m| trusted.contains(&m.node_id)).count();
                t > 0 && t < g.plan.members.len()
            })
        };
        // The fragmented trusted pool of `fragmented`: two copies on 30+30,
        // and two 12 GiB machines that can each close a copy.
        let mut ours = vec![admit(&keys[0], "p", 30), admit(&keys[1], "q", 30)];
        serve_all(&hub, &mut ours);
        ours.extend([admit(&keys[2], "r", 30), admit(&keys[3], "s", 30)]);
        serve_all(&hub, &mut ours);
        ours.extend([admit(&keys[4], "w", 12), admit(&keys[5], "x", 12)]);
        serve_all(&hub, &mut ours);
        // Strangers with an invented budget; their copy forms and never comes up.
        let (s1, s2) = (NodeKey::generate(), NodeKey::generate());
        let _strangers = [admit(&s1, "s1", 1000), admit(&s2, "s2", 1000)];
        let stranger_copy = || {
            let inner = hub.inner.lock().unwrap();
            inner.clusters.iter().filter(|g| g.plan.contains(&s1.node_id()) || g.plan.contains(&s2.node_id())).count()
        };
        assert!(stranger_copy() >= 1, "the strangers form copies of their own");
        assert!(!mixed());

        std::thread::sleep(Duration::from_millis(60));
        for _ in 0..5 {
            hub.tick();
            assert!(!mixed(), "no step of the repack mixes the groups");
            assert!(hub.is_serving(), "a trusted copy serves throughout");
            serve_all(&hub, &mut ours);
        }
        let ours_serving = hub
            .stats()
            .clusters
            .iter()
            .filter(|c| c.state == PoolState::Serving)
            .count();
        assert_eq!(ours_serving, 3, "the trusted repack finished although the strangers' copy still forms");
        let mut heads = Vec::new();
        while let Some(slot) = hub.reserve_front_slot() {
            heads.push(slot.head.clone());
            std::mem::forget(slot);
        }
        assert_eq!(heads.len(), 6, "three trusted copies, two slots each");
        assert!(heads.iter().all(|h| trusted.contains(h)));
    }

    /// A hub deploy with a serving pair: head on one Mac, worker on
    /// a PC, a second Mac (an older node, reports no `running`) in reserve. The
    /// old hub drains; its sessions close one by one, the worker's first
    /// (with no grace, or after the grace runs out during a long drain).
    /// The old hub must not release the cluster to the head that is still
    /// connected; the new hub then adopts it as it runs, and the second Mac
    /// that came in between the two reports stays out of it.
    ///
    /// Negative control: the same closes on a hub that is not stopping
    /// release the cluster, which is what stopped the head's engine.
    #[test]
    fn a_stopping_hub_leaves_the_cluster_for_the_next_one() {
        for (case, stopping) in [("no_grace", true), ("grace_out", true), ("no_grace", false), ("grace_out", false)] {
            let grace = if case == "no_grace" { Duration::ZERO } else { Duration::from_secs(30) };
            let old = hub_with(PoolConfig { reconnect_grace: grace, ..pair_cfg() });
            let mut x = join(&old, "x", 23);
            let mut y = join(&old, "y", 23);
            let gen = old.status().generation.unwrap();
            let (xm, ym) = (x.drain(), y.drain());
            let (mut head, mut pc, wa) = match in_gen(&xm, gen) {
                Some(a) => (y, x, a.clone()),
                None => (x, y, in_gen(&ym, gen).unwrap().clone()),
            };
            old.on_message(&pc.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
            let ha = in_gen(&head.drain(), gen).unwrap().clone();
            old.on_message(&head.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
            let mut work = join(&old, "work", 23);
            assert!(old.is_serving());
            (head.drain(), pc.drain(), work.drain());

            if stopping {
                old.begin_drain();
            }
            old.disconnect_as(&pc.id(), pc.session, Departure::Closed);
            if case == "grace_out" {
                old.inner.lock().unwrap().nodes.get_mut(&pc.id()).unwrap().away_since = Some(Instant::now() - Duration::from_secs(31));
                old.tick();
            }
            old.disconnect_as(&work.id(), work.session, Departure::Closed);
            let told = head.drain();
            if !stopping {
                assert!(released(&told, gen), "{case}: control: a hub that stays replans and releases the head");
                continue;
            }
            assert!(!released(&told, gen) && told.is_empty(), "{case}: the stopping hub tells the head nothing: {told:?}");
            old.disconnect_as(&head.id(), head.session, Departure::Closed);

            // The new hub: the PC rejoins first, the second Mac next, the head last.
            let new = restarted_hub(pair_cfg(), gen);
            let mut pc2 = rejoin(&new, pc.key, "pc", Some(wa.clone()));
            let mut work2 = rejoin(&new, work.key, "work", None);
            assert!(!new.has_clusters(), "{case}: nothing forms while the head has not reported");
            assert!(assignment(&work2.drain()).is_none(), "{case}: the second Mac is not placed alone");
            let mut head2 = rejoin(&new, head.key, "head", Some(ha.clone()));
            assert!(new.is_serving(), "{case}: adopted, serving without a reload");
            assert_eq!(new.status().generation, Some(gen), "{case}");
            assert_eq!(assignment(&head2.drain()), Some(&ha), "{case}: the head keeps its engine");
            let pm = pc2.drain();
            assert!(!released(&pm, gen) && assignment(&pm).is_none_or(|a| *a == wa), "{case}");
            assert!(work2.drain().iter().all(|m| !matches!(m, ToNode::Assign(a) if a.generation == gen)), "{case}");
        }
    }

    fn lease(n: &mut FakeNode) -> Option<bool> {
        n.drain().into_iter().find_map(|m| match m {
            ToNode::UpdateLease { granted, .. } => Some(granted),
            _ => None,
        })
    }

    /// Machines of one cluster never restart into an update together: the
    /// head is let go, its worker waits until the spacing has passed (and
    /// then goes). A node outside the cluster goes at once; a stopping hub
    /// lets no one go.
    #[test]
    fn one_member_of_a_cluster_restarts_at_a_time() {
        // POOL75, S2: members of the only serving copy wait for another copy
        // or the operator's approval of one reload; a machine in no copy goes
        // first. With the approval the copy switches together: its members
        // all get their turn while any other machine waits. A stopping hub
        // lets no one go.
        for gap_ok in [false, true] {
            let hub = hub_with(PoolConfig { update_gap_ok: gap_ok, ..pair_cfg() });
            let (mut head, mut worker, _gen) = serving_pair(&hub);
            let mut spare = join(&hub, "spare", 23);
            let ask = |n: &mut FakeNode| {
                hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
                lease(n)
            };
            assert_eq!(ask(&mut spare), Some(true), "in no copy: it goes first");
            assert_eq!(ask(&mut worker), Some(false), "the spare is restarting: one turn at a time");
            hub.inner.lock().unwrap().leases.clear();
            assert_eq!(ask(&mut worker), Some(gap_ok), "the only serving copy: only with gap_ok");
            assert_eq!(ask(&mut head), Some(gap_ok), "with gap_ok its mates switch together");
            hub.inner.lock().unwrap().leases.clear();
            hub.begin_drain();
            assert_eq!(ask(&mut spare), Some(false), "a stopping hub lets no one go");
        }
    }

    /// A worker that reports Stopped (it cancelled its own assignment) is
    /// not benched: it gets its role back and the copy keeps forming.
    /// Negative control: Failed still benches.
    #[test]
    fn a_stopped_member_gets_its_role_back_and_is_not_benched() {
        for (state, benched) in [(EngineState::Stopped, false), (EngineState::Failed { detail: "x".into() }, true)] {
            let hub = hub_with(pair_cfg());
            let mut x = join(&hub, "x", 23);
            let mut y = join(&hub, "y", 23);
            let gen = hub.status().generation.unwrap();
            let (mut worker, _head) = if in_gen(&x.drain(), gen).is_some() { (x, y) } else { y.drain(); (y, x) };
            hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Downloading { done_bytes: 1, total_bytes: 9 } });
            worker.drain();
            hub.on_message(&worker.id(), ToCoordinator::Engine { generation: gen, state: state.clone() });
            let is_benched = hub.inner.lock().unwrap().benched_until.contains_key(&worker.id());
            assert_eq!(is_benched, benched, "{state:?}");
            if !benched {
                assert_eq!(hub.status().generation, Some(gen), "the copy keeps forming");
                assert!(in_gen(&worker.drain(), gen).is_some(), "the worker gets its role back");
            }
        }
    }

    /// An idle pool forms its first copy at once, whatever the stability
    /// clock says: there is nothing to protect. Negative control: a serving
    /// copy of another model is only replaced once the pool is stable.
    #[test]
    fn an_idle_pool_forms_at_once_after_a_change() {
        let hub = hub_with(pair_cfg()); // upgrade_after one hour, model "mid"
        let mut a = join(&hub, "a", 23);
        assert!(!hub.has_clusters(), "one machine is below the floor");
        hub.inner.lock().unwrap().pool_changed_at = Instant::now();
        let _b = join(&hub, "b", 23);
        assert!(hub.has_clusters(), "idle: forms at once although the pool just changed");
        a.drain();

        let cfg = PoolConfig { policy: Policy::new(DEFAULT_MAX_MEMBERS, None).with_min_members(2), ..pair_cfg() };
        let hub = hub_with(cfg);
        let _x = join(&hub, "x", 11);
        let _y = join(&hub, "y", 11);
        assert_eq!(hub.status().model_id.as_deref(), Some("small"));
        let _z = join(&hub, "z", 30);
        assert_eq!(hub.status().model_id.as_deref(), Some("small"), "serving: the upgrade waits for stability");
    }

    /// The head of a forming copy is told to fetch the model at once, with
    /// its workers; its role still waits for them. Negative control: the
    /// workers get no prefetch, only their role.
    #[test]
    fn the_head_prefetches_while_its_workers_download() {
        let hub = hub_with(pair_cfg());
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        let gen = hub.status().generation.unwrap();
        let (xm, ym) = (x.drain(), y.drain());
        let (head, worker) = if in_gen(&xm, gen).is_some() { (ym, xm) } else { (xm, ym) };
        let prefetch = |m: &[ToNode]| m.iter().any(|m| matches!(m, ToNode::Prefetch { generation, .. } if *generation == gen));
        assert!(prefetch(&head), "the head fetches now");
        assert!(in_gen(&head, gen).is_none(), "its role waits for the workers");
        assert!(!prefetch(&worker) && in_gen(&worker, gen).is_some());
    }

    /// POOL43: a member of a cluster with front-door requests in flight
    /// waits for its turn; after LEASE_MAX_WAIT of asking it goes anyway.
    /// Negative control: the same node with no request in flight goes at
    /// once.
    #[test]
    fn an_update_turn_waits_for_requests_in_flight() {
        let hub = hub_with(PoolConfig { update_gap_ok: true, ..pair_cfg() });
        let (mut head, _worker, gen) = serving_pair(&hub);
        let ask = |n: &mut FakeNode| {
            hub.on_message(&n.id(), ToCoordinator::UpdateLease { version: "0.1.38".into() });
            lease(n)
        };
        let slot = hub.reserve_front_slot_on(gen);
        assert_eq!(ask(&mut head), Some(false), "a request is in flight");
        hub.inner.lock().unwrap().lease_asks.insert(head.id(), Instant::now() - LEASE_MAX_WAIT);
        assert_eq!(ask(&mut head), Some(true), "asked for 30 min: goes anyway");
        drop(slot);
        hub.inner.lock().unwrap().leases.clear();
        assert_eq!(ask(&mut head), Some(true), "nothing in flight: goes at once");
    }

    /// "Lent" in the public feed, /status and the history is what
    /// placement counts: RAM only when the hub uses it and every lending
    /// node reports it. Negative control: with RAM on and every node
    /// reporting it, the RAM is counted.
    #[test]
    fn lent_memory_is_what_placement_counts() {
        let lend = |use_ram: bool, ram: [Option<u64>; 2]| {
            let mut cfg = pair_cfg();
            cfg.use_ram = use_ram;
            let hub = hub_with(cfg);
            let a = join(&hub, "a", 7);
            let b = join(&hub, "b", 7);
            for (n, r) in [(&a, ram[0]), (&b, ram[1])] {
                hub.on_message(&n.id(), ToCoordinator::Lending { lending: true, budget_bytes: 7 * GIB, paused: None, ram_budget_bytes: r });
            }
            hub.sample_history(0);
            let st = hub.stats();
            let node_ram: u64 = st.nodes.iter().map(|n| n.ram_budget_bytes).sum();
            let hist = hub.history.view("1h", unix_now()).unwrap().points.last().unwrap().lent_bytes;
            (st.lent_bytes, hub.status().lent_bytes, node_ram, hist)
        };
        let gpu = 14 * GIB;
        assert_eq!(lend(false, [Some(10 * GIB), Some(10 * GIB)]), (gpu, gpu, 0, gpu), "RAM off at the hub");
        assert_eq!(lend(true, [Some(10 * GIB), None]), (gpu, gpu, 0, gpu), "one node does not report RAM: placement leaves all RAM out");
        let all = gpu + 20 * GIB;
        assert_eq!(lend(true, [Some(10 * GIB), Some(10 * GIB)]), (all, all, 20 * GIB, all), "RAM counted");
    }

    /// A member that lends less than its share (its owner lowered the
    /// slider) forces a new plan at once, with fill and spread on (the
    /// same three machines). Negative control: lending as much as before
    /// keeps the running copy.
    #[test]
    fn a_member_lending_less_than_its_share_replans_under_fill() {
        let mut cfg = pair_cfg();
        cfg.fill_pct = 85;
        cfg.use_ram = false;
        cfg.policy = cfg.policy.clone().with_spread(true);
        let hub = hub_with(cfg);
        let mut nodes = vec![join(&hub, "a", 23), join(&hub, "b", 23), join(&hub, "c", 23)];
        bring_up_all(&hub, &mut nodes);
        let gen = hub.status().generation.unwrap();
        let head = hub.inner.lock().unwrap().clusters[0].plan.head().to_string();
        let share = hub.inner.lock().unwrap().clusters[0].plan.members[0].share_bytes;
        let same = hub.inner.lock().unwrap().nodes[&head].budget_bytes;
        hub.on_message(&head, ToCoordinator::Lending { lending: true, budget_bytes: same + 1, paused: None, ram_budget_bytes: Some(0) });
        assert_eq!(hub.status().generation, Some(gen), "still fits: kept");
        let lower = share * 100 / 85 - GIB; // filled budget below the share
        hub.on_message(&head, ToCoordinator::Lending { lending: true, budget_bytes: lower, paused: None, ram_budget_bytes: Some(0) });
        let now = hub.status().generation;
        assert_ne!(now, Some(gen), "the copy replans");
        let fresh = hub.inner.lock().unwrap().clusters[0].plan.clone();
        let head_share = fresh.members.iter().find(|m| m.node_id == head).map(|m| m.share_bytes).unwrap();
        assert!(head_share * 100 <= lower * 85, "the new share fits what it lends now");
    }

    /// Slack (FILL_PCT) holds back Apple unified memory, not a discrete
    /// GPU's VRAM: the PC's share follows what it lends in full. Negative
    /// control: with no fill both kinds are used in full.
    #[test]
    fn fill_holds_back_unified_memory_only() {
        let share_of_pc = |fill: u8| {
            let mut cfg = pair_cfg();
            cfg.fill_pct = fill;
            cfg.use_ram = false;
            cfg.policy = cfg.policy.clone().with_spread(true);
            let hub = hub_with(cfg);
            // The PC first, so the copy that forms has all three.
            let key = NodeKey::generate();
            let (tx, rx) = unbounded_channel();
            let mut h = hello(&key, "nonce-1", "pc", 8);
            h.host = HostMemory { total_ram_bytes: 32 * GIB, accelerator: Accelerator::Cuda { vram_bytes: 9 * GIB } };
            let session = hub.admit("nonce-1", h, None, tx).unwrap();
            let mut nodes = vec![FakeNode { key, rx, session }, join(&hub, "a", 23), join(&hub, "b", 23)];
            bring_up_all(&hub, &mut nodes);
            let pc = nodes[0].id();
            let inner = hub.inner.lock().unwrap();
            inner.clusters[0].plan.members.iter().find(|m| m.node_id == pc).map(|m| m.share_bytes).unwrap()
        };
        let full = share_of_pc(100);
        let slack = share_of_pc(85);
        assert!(slack > full, "with Macs held back, the PC carries more ({slack} vs {full})");
        assert!(slack <= 8 * GIB, "never past what the PC lends");
    }

    /// A downloading member shows its bytes in the monitor; a ready one
    /// shows none (negative control).
    #[test]
    fn download_progress_shows_per_node() {
        let hub = hub_with(pair_cfg());
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        let gen = hub.status().generation.unwrap();
        let worker = if in_gen(&x.drain(), gen).is_some() { x.id() } else { y.drain(); y.id() };
        hub.on_message(&worker, ToCoordinator::Engine { generation: gen, state: EngineState::Downloading { done_bytes: 30, total_bytes: 84 } });
        let d = hub.stats().nodes.iter().find(|n| n.id == short(&worker)).and_then(|n| n.download);
        assert_eq!(d.map(|d| (d.done_bytes, d.total_bytes)), Some((30, 84)));
        hub.on_message(&worker, ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
        assert!(hub.stats().nodes.iter().all(|n| n.download.is_none()));
    }

    /// POOL42: what a machine reports it is reaches the public feed,
    /// bounded; with its GPU memory, the link's network, and what the
    /// ledger credits it. Negative controls: an older node sends no caps
    /// and shows none; a node that served nothing shows no credits; a long
    /// string is cut and control characters dropped.
    #[test]
    fn machine_capabilities_and_credits_reach_the_feed() {
        let hub = hub_with(pair_cfg());
        let key = NodeKey::generate();
        let (tx, _rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-1", "DESKTOP-SECRET", 23);
        h.host = HostMemory { total_ram_bytes: 32 * GIB, accelerator: Accelerator::Cuda { vram_bytes: 8 * GIB } };
        h.caps = Some(hyverk_pool::protocol::HostCaps {
            gpu: Some("NVIDIA GeForce RTX 4060".into()),
            cpu: Some(format!("AMD Ryzen 7\u{7} {}", "x".repeat(200))),
            cpu_cores: Some(8),
            os_version: Some("Windows 11 (26100)".into()),
            share_only_head: None,
            disk_free_bytes: Some(120 * GIB),
            free_ram_bytes: None,
            engine_build: None,
        });
        hub.admit("nonce-1", h, None, tx).unwrap();
        let old = join(&hub, "old", 23);
        hub.inner.lock().unwrap().nodes.get_mut(&old.id()).unwrap().hello.caps = None;
        let st = hub.stats();
        let pc = st.nodes.iter().find(|n| n.id == short(&key.node_id())).unwrap();
        let caps = pc.caps.as_ref().unwrap();
        assert_eq!(caps.gpu.as_deref(), Some("NVIDIA GeForce RTX 4060"));
        assert_eq!(caps.cpu.as_ref().unwrap().chars().count(), 64, "bounded");
        assert!(!caps.cpu.as_ref().unwrap().contains('\u{7}'), "no control characters");
        assert_eq!((caps.cpu_cores, caps.disk_free_bytes), (Some(8), Some(120 * GIB)));
        assert_eq!(pc.vram_bytes, Some(8 * GIB));
        let o = st.nodes.iter().find(|n| n.id == short(&old.id())).unwrap();
        assert!(o.caps.is_none() && o.vram_bytes.is_none(), "an older node reports nothing; Apple has no VRAM");
        assert!(st.nodes.iter().all(|n| n.credits.is_none()), "nothing served, nothing credited");
        let json = serde_json::to_string(&st).unwrap();
        assert!(!json.contains("DESKTOP-SECRET"), "the host name stays out");

        // Credits: what the ledger holds for each machine, by its full id.
        hub.ledger.credit(&[(key.node_id(), 3 * GIB), (old.id(), GIB)], 1000);
        let st = hub.stats();
        let c = st.nodes.iter().find(|n| n.id == short(&key.node_id())).unwrap().credits.unwrap();
        assert_eq!((c.earned, c.tokens_served, c.tokens_as_head), (750, 1000, 1000));
        assert_eq!((c.granted, c.spent, c.balance), (0, 0, 750), "the balance is the ledger's, earned only here");
        let c = st.nodes.iter().find(|n| n.id == short(&old.id())).unwrap().credits.unwrap();
        assert_eq!((c.earned, c.tokens_as_head), (250, 0));
        // Truncated, never rounded up (the balance uses floor too): 2/3 of 1000.
        let hub2 = hub_with(pair_cfg());
        let (a, b) = (join(&hub2, "a", 23), join(&hub2, "b", 23));
        hub2.ledger.credit(&[(a.id(), 2 * GIB), (b.id(), GIB)], 1000);
        let earned = hub2.stats().nodes.iter().find(|n| n.id == short(&a.id())).unwrap().credits.unwrap().earned;
        assert_eq!(earned, 666);
    }

    /// POOL78: a home whose machines reach the hub by IPv4 and IPv6 is
    /// still one local network once a head measures a `lan` link between
    /// them. Negative controls: before the report, and with a link over
    /// the internet, they are two networks of one machine each (none).
    #[test]
    fn a_measured_lan_link_joins_two_addresses_into_one_network() {
        let hub = hub_with(pair_cfg());
        let x = join_from(&hub, "x", 23, Some("192.0.2.10".parse().unwrap())).unwrap();
        let y = join_from(&hub, "y", 23, Some("2001:db8:1:2::5".parse().unwrap())).unwrap();
        let gen = hub.status().generation.unwrap();
        let head_id = hub.stats().clusters[0].head.clone();
        let (head, worker) = if x.id().starts_with(&head_id) { (x, y) } else { (y, x) };
        let nets = |hub: &PoolHub| hub.stats().nodes.iter().map(|n| n.network.clone()).collect::<Vec<_>>();
        assert!(nets(&hub).iter().all(Option::is_none), "two addresses, no report yet");
        let report = |net: &str| {
            let link = hyverk_pool::protocol::LinkStats { node_id: worker.id(), path: "direct".into(), net: net.into(), rtt_ms: 2, waits: 100, wait_ms: 300 };
            ToCoordinator::Stats(HeadStats { generation: gen, links: vec![link], ..Default::default() })
        };
        hub.on_message(&head.id(), report("internet"));
        assert!(nets(&hub).iter().all(Option::is_none), "a link over the internet joins nothing");
        hub.on_message(&head.id(), report("lan"));
        assert_eq!(nets(&hub), vec![Some("1".to_string()), Some("1".to_string())]);
        assert_eq!(hub.stats().clusters[0].local_network.as_deref(), Some("1"));
    }

    /// POOL79: a head's decode rate while it generates becomes its
    /// measured ms per token for that model, a moving average the planner
    /// and the stats read. Negative control: reports with no new tokens
    /// (an idle copy repeating its last rate) add nothing.
    #[test]
    fn a_head_speed_is_measured_while_it_generates() {
        let hub = hub(Duration::ZERO);
        let (head, _worker, gen) = serving_pair(&hub);
        let s = |tok, tps| ToCoordinator::Stats(HeadStats { generation: gen, requests_total: 1, requests_active: 1, predicted_tokens_total: tok, predicted_tps: tps, ..Default::default() });
        let ms = |hub: &PoolHub| hub.stats().nodes.iter().find(|n| head.id().starts_with(&n.id)).unwrap().head_ms.clone();
        hub.on_message(&head.id(), s(0, 4.0));
        assert!(ms(&hub).is_empty(), "no tokens yet");
        hub.on_message(&head.id(), s(100, 4.0));
        let model = hub.status().model_id.unwrap();
        assert_eq!(ms(&hub).get(&model), Some(&250));
        hub.on_message(&head.id(), s(100, 1.0));
        assert_eq!(ms(&hub).get(&model), Some(&250), "no new tokens, no sample");
        hub.on_message(&head.id(), s(200, 2.0));
        assert_eq!(ms(&hub).get(&model), Some(&300), "250 + 0.2 x (500 - 250)");
    }

    /// The head's view of where a direct link runs reaches the feed.
    #[test]
    fn a_links_network_reaches_the_feed() {
        let hub = hub_with(pair_cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let link = hyverk_pool::protocol::LinkStats { node_id: worker.id(), path: "direct".into(), net: "lan".into(), rtt_ms: 2, waits: 10, wait_ms: 30 };
        hub.on_message(&head.id(), ToCoordinator::Stats(HeadStats { generation: gen, links: vec![link], ..Default::default() }));
        let l = hub.stats().nodes.into_iter().find_map(|n| n.link).unwrap();
        assert_eq!((l.path.as_str(), l.net.as_str()), ("direct", "lan"));
    }

    /// A node whose disk cannot hold its model says so in the monitor,
    /// and the warning goes once it fits (negative control).
    #[test]
    fn a_short_disk_shows_per_node() {
        let hub = hub_with(pair_cfg());
        let (head, _worker, _gen) = serving_pair(&hub);
        let d = hyverk_pool::protocol::DiskShort { needs_free_bytes: 86 * GIB, free_bytes: Some(7 * GIB), volume: "C:".into(), over_link: false };
        hub.on_message(&head.id(), ToCoordinator::DiskShort { short: Some(d.clone()), disk: None });
        assert_eq!(hub.stats().nodes.iter().find_map(|n| n.disk_short.clone()), Some(d));
        hub.on_message(&head.id(), ToCoordinator::DiskShort { short: None, disk: None });
        assert!(hub.stats().nodes.iter().all(|n| n.disk_short.is_none()));
    }

    /// A member whose disk cannot hold its share leaves the copy when the
    /// others hold the model without it, and stays in when they cannot
    /// (negative control) (POOL56).
    #[test]
    fn a_disk_short_member_is_left_out_when_the_copy_fits_without_it() {
        let cfg = || PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2).with_spread(true),
            ..Default::default()
        };
        let ds = || hyverk_pool::protocol::DiskShort { needs_free_bytes: 8 * GIB, free_bytes: Some(GIB), volume: "C:".into(), over_link: false };
        for (b_budget, left_out) in [(21, true), (10, false)] {
            let hub = hub_with(cfg());
            let mut nodes = vec![join(&hub, "a", 21), join(&hub, "c", 21)];
            serve_all(&hub, &mut nodes);
            nodes.push(join(&hub, "b", b_budget));
            serve_all(&hub, &mut nodes);
            let c = nodes[1].id();
            let in_copy = |hub: &PoolHub| hub.stats().nodes.iter().any(|n| n.id == short(&c) && n.cluster.is_some());
            assert!(in_copy(&hub), "c lends to the first copy");
            hub.on_message(&c, ToCoordinator::DiskShort { short: Some(ds()), disk: None });
            serve_all(&hub, &mut nodes);
            assert_eq!(!in_copy(&hub), left_out, "b lends {b_budget}");
            assert_eq!(hub.status().state, PoolState::Serving);
        }
    }

    /// 2026-12-02: the fixed model fitted only with a machine whose disk
    /// cannot hold it, so every copy formed, pushed the weights over its
    /// link and failed, and the step-down never came. With a fallback, that
    /// machine does not count: the others step down to what they hold.
    /// Negative control: without a fallback it stays in (POOL56 as before).
    #[test]
    fn a_disk_short_machine_does_not_hold_the_fixed_model_up() {
        let cfg = |fallback| PoolConfig {
            policy: Policy::new(DEFAULT_MAX_MEMBERS, Some("mid".into())).with_min_members(2),
            fallback_after: fallback,
            ..Default::default()
        };
        let ds = || hyverk_pool::protocol::DiskShort { needs_free_bytes: 8 * GIB, free_bytes: Some(GIB), volume: "C:".into(), over_link: true };
        for (fallback, model) in [(Some(Duration::ZERO), "small"), (None, "mid")] {
            let hub = hub_with(cfg(fallback));
            let mut nodes = vec![join(&hub, "a", 14), join(&hub, "b", 14), join(&hub, "pc", 14)];
            let pc = nodes[2].id();
            hub.on_message(&pc, ToCoordinator::DiskShort { short: Some(ds()), disk: None });
            serve_all(&hub, &mut nodes);
            let st = hub.status();
            assert_eq!(st.state, PoolState::Serving, "{fallback:?}");
            assert_eq!(st.model_id.as_deref(), Some(model), "{fallback:?}");
            let pc_in = hub.stats().nodes.iter().any(|n| n.id == short(&pc) && n.cluster.is_some());
            assert_eq!(pc_in, fallback.is_none(), "{fallback:?}");
        }
    }

    fn join_with_disk(hub: &PoolHub, name: &str, budget_gib: u64, disk_gib: u64) -> FakeNode {
        let key = NodeKey::generate();
        let (tx, rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-1", name, budget_gib);
        h.caps = Some(hyverk_pool::protocol::HostCaps { disk_free_bytes: Some(disk_gib * GIB), ..Default::default() });
        let session = hub.admit("nonce-1", h, None, tx).expect("admitted");
        FakeNode { key, rx, session }
    }

    fn staged_model(msgs: &[ToNode]) -> Option<String> {
        msgs.iter().find_map(|m| match m {
            ToNode::Prefetch { generation, model, .. } if *generation == STAGE_GENERATION => Some(model.id.clone()),
            _ => None,
        })
    }

    /// POOL59 phase 1: a reserve that can replace a member downloads the
    /// copy's model ahead, once; when it reports the download complete, the
    /// members it covers are warm and get the short grace. Negative
    /// control: a reserve without disk to spare is never asked (its own
    /// download would delete other models to make room).
    #[test]
    fn a_reserve_stages_the_copy_model_and_makes_its_members_warm() {
        let hub = hub_with(pair_cfg());
        let (head, worker, _gen) = serving_pair(&hub);
        let mut spare = join_with_disk(&hub, "spare", 23, 500);
        assert_eq!(staged_model(&spare.drain()).as_deref(), Some("mid"), "asked to stage the copy's model");
        let _poke = join(&hub, "poke", 1);
        assert_eq!(staged_model(&spare.drain()), None, "asked once");
        assert!(hub.inner.lock().unwrap().warm.is_empty(), "not warm until downloaded");
        let total = 40 * GIB;
        hub.on_message(&spare.id(), ToCoordinator::Engine { generation: STAGE_GENERATION, state: EngineState::Downloading { done_bytes: total, total_bytes: total } });
        let _poke2 = join(&hub, "poke2", 1);
        let warm = hub.inner.lock().unwrap().warm.clone();
        assert!(warm.contains(&head.id()) && warm.contains(&worker.id()), "{warm:?}");
        let whys: Vec<_> = hub.stats().nodes.iter().map(|n| (n.name.clone(), n.why.clone(), n.cluster)).collect();
        assert!(hub.stats().nodes.iter().any(|n| n.why.as_deref().is_some_and(|w| w.contains("failover model mid ready"))), "{whys:?}");

        let hub = hub_with(pair_cfg());
        let _ = serving_pair(&hub);
        let mut tight = join_with_disk(&hub, "tight", 23, 30);
        assert_eq!(staged_model(&tight.drain()), None, "no disk to spare: never asked");
    }

    /// When no reserve keeps the model, the step-down is staged instead on
    /// the machines that would run it. Negative control: no step-down
    /// staging while a copy is still forming.
    #[test]
    fn without_a_rep_the_step_down_is_staged() {
        let hub = hub_with(pair_cfg());
        let _ = serving_pair(&hub);
        let mut small = join_with_disk(&hub, "small-box", 10, 500);
        assert_eq!(staged_model(&small.drain()).as_deref(), Some("small"), "the step-down model");

        let hub = hub_with(pair_cfg());
        let mut x = join(&hub, "x", 23);
        let mut y = join(&hub, "y", 23);
        x.drain();
        y.drain();
        // Both models are kept ready even before anything serves: a
        // machine in the small model's plan stages it.
        let mut early = join_with_disk(&hub, "early", 10, 500);
        assert_eq!(staged_model(&early.drain()).as_deref(), Some("small"), "before anything serves too");
    }

    /// A machine outside every copy says why, in plain words; a member says nothing.
    #[test]
    fn a_machine_outside_the_copy_says_why() {
        let hub = hub_with(pair_cfg());
        let (head, _worker, _gen) = serving_pair(&hub);
        let spare = join(&hub, "spare", 21);
        let why = |hub: &PoolHub, id: &str| hub.stats().nodes.iter().find(|n| n.id == short(id)).and_then(|n| n.why.clone());
        assert_eq!(why(&hub, &head.id()), None, "a member needs no reason");
        assert_eq!(why(&hub, &spare.id()).as_deref(), Some("reserve: the running copy does not need it"));
        hub.on_message(&spare.id(), ToCoordinator::Lending { lending: false, budget_bytes: 0, paused: None, ram_budget_bytes: None });
        assert_eq!(why(&hub, &spare.id()).as_deref(), Some("collaboration is off on this machine"));
    }

    /// A struck-out node says how long it stays out.
    #[test]
    fn struck_out_left_counts_down() {
        let now = Instant::now();
        let mut strikes = HashMap::new();
        strikes.insert("x".to_string(), vec![now - Duration::from_secs(60), now - Duration::from_secs(10)]);
        let left = struck_out_left(&strikes, "x", now).expect("out");
        assert!(left <= STRIKE_OUT_BASE && left > STRIKE_OUT_BASE - Duration::from_secs(11));
        assert!(struck_out_left(&strikes, "x", now + STRIKE_OUT_BASE).is_none());
    }

    /// The node's last update check shows in the monitor.
    #[test]
    fn the_last_update_check_shows_per_node() {
        let hub = hub_with(pair_cfg());
        let (head, _worker, _gen) = serving_pair(&hub);
        let check = hyverk_pool::protocol::UpdateCheck {
            mode: "app".into(),
            latest: Some("0.1.24".into()),
            checked_at: 1,
            state: "up_to_date".into(),
        };
        hub.on_message(&head.id(), ToCoordinator::UpdateCheck(check));
        let stats = hub.stats();
        let u = stats.nodes.iter().find_map(|n| n.update.clone()).expect("reported");
        assert_eq!((u.mode.as_str(), u.latest.as_deref(), u.state.as_str()), ("app", Some("0.1.24"), "up_to_date"));
        assert_eq!(stats.nodes.iter().filter(|n| n.update.is_some()).count(), 1, "only the node that reported");
    }

    // --- ESC-2: link history and trials -----------------------------------

    fn join_cached(hub: &PoolHub, name: &str, cached: bool) -> FakeNode {
        let key = NodeKey::generate();
        let (tx, rx) = unbounded_channel();
        let mut h = hello(&key, "nonce-c", name, 23);
        if cached {
            h.cached_models = vec!["mid".into()];
        }
        let session = hub.admit("nonce-c", h, None, tx).expect("admitted");
        FakeNode { key, rx, session }
    }

    fn measure(hub: &PoolHub, id: &str, ms: f64, at: Instant) {
        let q = placement::LinkQuality { path: "direct".into(), rtt_ms: 8, ms_per_wait: ms };
        let mut inner = hub.inner.lock().unwrap();
        inner.links.insert(id.to_string(), (at, q));
        inner.links_dirty = true;
    }

    fn settle_pool(hub: &PoolHub) {
        hub.inner.lock().unwrap().pool_changed_at = Instant::now() - Duration::from_secs(7200);
        hub.tick();
    }

    fn members_of(hub: &PoolHub) -> Vec<String> {
        let inner = hub.inner.lock().unwrap();
        inner.clusters.iter().flat_map(|g| g.plan.members.iter().map(|m| m.node_id.clone())).collect()
    }

    /// The pool from the live report: a head, a worker measured at 90 ms
    /// per wait, and a spare never measured under this hub.
    fn slow_pool(cached: bool, worker_ms: f64) -> (Arc<PoolHub>, FakeNode, FakeNode, FakeNode, u64) {
        let hub = hub_with(pair_cfg());
        let (head, worker, gen) = serving_pair(&hub);
        let spare = join_cached(&hub, "spare", cached);
        measure(&hub, &worker.id(), worker_ms, Instant::now());
        (hub, head, worker, spare, gen)
    }

    /// A stable, idle pool tries the never-measured spare in place of the
    /// slow worker: same copy size, the head stays, the worker steps out.
    /// Negative controls: no trial when the spare lacks the model, when the
    /// worker is not slow, when the copy is busy, when the pool is not
    /// stable, or when the spare was tried recently.
    #[test]
    fn a_stable_pool_tries_an_unmeasured_machine_for_a_slow_worker() {
        let (hub, head, worker, spare, gen) = slow_pool(true, 90.0);
        settle_pool(&hub);
        let now_gen = hub.status().generation.unwrap();
        assert_ne!(now_gen, gen, "a new copy for the trial");
        let m = members_of(&hub);
        assert_eq!(m.len(), 2, "every machine adds or stays out: same size");
        assert!(m.contains(&head.id()) && m.contains(&spare.id()) && !m.contains(&worker.id()));
        assert!(hub.inner.lock().unwrap().trial.is_some());

        for case in ["not_cached", "fast_worker", "busy", "unstable", "tried"] {
            let (hub, head, worker, spare, gen) = slow_pool(case != "not_cached", if case == "fast_worker" { 20.0 } else { 90.0 });
            match case {
                "busy" => {
                    hub.inner.lock().unwrap().active.insert(gen, 1);
                }
                "tried" => {
                    hub.inner.lock().unwrap().tried.insert(spare.id(), Instant::now() - Duration::from_secs(60));
                }
                _ => {}
            }
            if case == "unstable" {
                hub.tick();
            } else {
                settle_pool(&hub);
            }
            assert_eq!(hub.status().generation, Some(gen), "{case}: no trial");
            let m = members_of(&hub);
            assert!(m.contains(&head.id()) && m.contains(&worker.id()) && !m.contains(&spare.id()), "{case}");
        }
    }

    fn report_link(hub: &PoolHub, head: &str, gen: u64, worker: &str, ms_per_wait: u64) {
        hub.on_message(
            head,
            ToCoordinator::Stats(HeadStats {
                generation: gen,
                links: vec![hyverk_pool::protocol::LinkStats { net: String::new(),
                    node_id: worker.into(),
                    path: "direct".into(),
                    rtt_ms: 8,
                    waits: 100,
                    wait_ms: 100 * ms_per_wait,
                }],
                ..Default::default()
            }),
        );
    }

    /// The trial is kept when the spare waits less than the worker it
    /// replaced; otherwise the earlier layout comes back. Negative control
    /// for each: the other outcome.
    #[test]
    fn a_trial_is_kept_only_if_it_is_faster() {
        for (spare_ms, kept) in [(30, true), (120, false)] {
            let (hub, head, worker, spare, _gen) = slow_pool(true, 90.0);
            settle_pool(&hub);
            let trial_gen = hub.status().generation.unwrap();
            report_link(&hub, &head.id(), trial_gen, &spare.id(), spare_ms);
            assert!(hub.inner.lock().unwrap().trial.is_none(), "{spare_ms}: decided");
            let m = members_of(&hub);
            if kept {
                assert_eq!(hub.status().generation, Some(trial_gen), "kept: the copy stays");
                assert!(m.contains(&spare.id()) && !m.contains(&worker.id()));
            } else {
                assert_ne!(hub.status().generation, Some(trial_gen), "reverted: a new copy");
                assert!(m.contains(&worker.id()) && !m.contains(&spare.id()), "the earlier layout");
                // And it does not try the same machine again.
                settle_pool(&hub);
                assert!(members_of(&hub).contains(&worker.id()));
            }
        }
    }

    /// The live case: a restarted hub still knows from the saved history
    /// that the worker waits 90 ms, so it tries the spare instead of
    /// staying blind. Negative control: the same pool on a hub without the
    /// history keeps the slow worker.
    #[test]
    fn link_history_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("links.json");
        let (kx, ky) = (NodeKey::generate(), NodeKey::generate());
        let now = Instant::now();
        let q = placement::LinkQuality { path: "direct".into(), rtt_ms: 8, ms_per_wait: 90.0 };
        let saved: crate::linkbook::Links =
            [(kx.node_id(), (now, q.clone())), (ky.node_id(), (now, q))].into_iter().collect();
        assert!(crate::linkbook::write(&file, &crate::linkbook::encode(&saved, &Default::default(), &Default::default(), &Default::default(), now)));

        for with_history in [true, false] {
            let cfg = PoolConfig { links_file: with_history.then(|| file.clone()), ..pair_cfg() };
            let hub = hub_with(cfg);
            let mut x = rejoin(&hub, NodeKey::from_secret(&kx.secret_bytes()).unwrap(), "x", None);
            let mut y = rejoin(&hub, NodeKey::from_secret(&ky.secret_bytes()).unwrap(), "y", None);
            let gen = hub.status().generation.unwrap();
            for n in [&mut x, &mut y] {
                n.drain();
                hub.on_message(&n.id(), ToCoordinator::Engine { generation: gen, state: EngineState::Ready });
            }
            assert!(hub.is_serving());
            let spare = join_cached(&hub, "spare", true);
            settle_pool(&hub);
            let m = members_of(&hub);
            assert_eq!(m.contains(&spare.id()), with_history, "history {with_history}: {m:?}");
        }
    }


}

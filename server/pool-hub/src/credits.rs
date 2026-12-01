//! Credits (POOL37): what each key spends and what each lending node earns.
//!
//! - Keys carry a plan. `internal` keys (our own systems: every MeshKore
//!   agent, the Reddit project) are free and have no cap. `metered` keys
//!   have a daily token quota. `demo` is the open demo link (POOL39), with a
//!   small quota of its own.
//! - Spend is what the front door saw per request: prompt and completion
//!   tokens from the head's own `usage` (or `timings`) in the answer.
//! - Earnings come from the heads' measurements, not from what a node
//!   claims (POOL8): every token a cluster's head reports is credited to
//!   its members in proportion to the bytes of the model each one holds. A
//!   node kept out of every copy earns nothing.
//! - A caller that signs with its own key (`MeshKore-Sig`, POOL46) has an
//!   account named by that public key. One credit is one token. Its balance
//!   is what it was granted the first time it was seen, plus what the node
//!   with the same key earned, minus the tokens it spent (prompt and
//!   answer). Nothing here is money.
//! - A wallet is a key pair named by its public key (POOL47). A node earns
//!   into the wallet it names; with none named, into its own key, which is
//!   what a signed caller's account already was. Several nodes may name one
//!   wallet. An issued key can be bound to a wallet too: the key says who
//!   asks, the wallet pays. A wallet can merge what it earned into another,
//!   signed by its own key; welcome credits never move.
//! - The ledger is a JSON file (`HYVERK_CREDITS_FILE`), flushed by the
//!   hub's tick when it changed, so a restart or a deploy loses at most a
//!   few seconds of counts.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tracing::{info, warn};

/// Holder names that are ours, internal even when the key file says
/// nothing (operator, 2026-11-25).
pub const INTERNAL_HOLDERS: &[&str] = &["reddit-classifier", "meshkore-agents"];
/// Daily token quota of a metered key, unless the key file sets one.
pub const DEFAULT_DAILY_TOKENS: u64 = 200_000;
/// Daily token quota of the demo key.
pub const DEMO_DAILY_TOKENS: u64 = 100_000;
/// Credits in the welcome package (POOL46): measured on the hub, a request
/// of ours is about 1,150 prompt tokens and 150 of answer, so this is some
/// thirty to forty of them. One credit is one token, prompt and answer.
pub const WELCOME_CREDITS: u64 = 50_000;

/// Who gets a welcome package, and how often. The package is meant once
/// per person; a person is approximated by the network they call from
/// (and the key they sign with), so the limits are per network.
///
/// The defaults below are deliberately plain. The values a deployment runs
/// with come from the environment (`HYVERK_WELCOME_*`), set as secrets and
/// written down nowhere public: knowing them only helps someone farm
/// packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WelcomePolicy {
    pub credits: u64,
    /// Seconds a network waits after one package before another key from
    /// it may get one.
    pub cooldown_secs: u64,
    /// Packages one network may get inside `window_secs`.
    pub per_network: u32,
    pub window_secs: u64,
    /// Packages given in a UTC day, to everyone.
    pub per_day: u32,
    /// Requests paid in credits one network may send in an hour.
    pub calls_per_hour: u32,
}

impl Default for WelcomePolicy {
    fn default() -> Self {
        Self { credits: WELCOME_CREDITS, cooldown_secs: 3600, per_network: 2, window_secs: 30 * 86_400, per_day: 200, calls_per_hour: 240 }
    }
}

impl WelcomePolicy {
    /// The defaults, each replaced by its `HYVERK_WELCOME_*` variable when
    /// that holds a number.
    pub fn from_env() -> Self {
        let d = Self::default();
        let num = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        Self {
            credits: num("HYVERK_WELCOME_CREDITS").unwrap_or(d.credits),
            cooldown_secs: num("HYVERK_WELCOME_COOLDOWN_SECS").unwrap_or(d.cooldown_secs),
            per_network: num("HYVERK_WELCOME_PER_NETWORK").map_or(d.per_network, |v| v as u32),
            window_secs: num("HYVERK_WELCOME_WINDOW_SECS").unwrap_or(d.window_secs),
            per_day: num("HYVERK_WELCOME_PER_DAY").map_or(d.per_day, |v| v as u32),
            calls_per_hour: num("HYVERK_WELCOME_CALLS_PER_HOUR").map_or(d.calls_per_hour, |v| v as u32),
        }
    }
}

/// The network an address belongs to for the welcome rules: the /24 of an
/// IPv4 address, the /64 of an IPv6 one (one subscriber routes a whole
/// /64). An unknown address is one network shared by all of them.
pub fn network_of(ip: Option<std::net::IpAddr>) -> String {
    use std::net::IpAddr;
    match ip.map(|ip| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }) {
        Some(IpAddr::V4(a)) => {
            let o = a.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        Some(IpAddr::V6(a)) => {
            let s = a.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        None => "unknown".to_string(),
    }
}

/// What asking for a welcome package came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Welcome {
    /// Given now.
    Granted,
    /// This key had its package before.
    Already,
    /// Not now: this network had its share, or today's packages are gone.
    Refused,
}
/// Prefix of a signed caller's entry in [`LedgerData::keys`], so its usage
/// never collides with the name of an issued key.
pub const ACCOUNT_PREFIX: &str = "mk:";

/// How a wallet's public key is written in settings and key files:
/// `mkw_` and 64 hex characters. Inside the ledger it is the bare hex, the
/// same form a node id has.
pub const WALLET_PREFIX: &str = "mkw_";
/// How a wallet's SECRET is written by the tool that makes one. It belongs
/// in the cluster's credentials folder and nowhere a service can read: the
/// hub refuses to start if it sees this prefix in its environment or its
/// key file ([`secret_in_sight`]).
pub const WALLET_SECRET_PREFIX: &str = "mkwsec_";
/// Seconds a node waits before it may name a different wallet again.
pub const REBIND_EVERY_SECS: u64 = 24 * 3600;

/// The public key (hex) in `mkw_<hex>`, a `did:key:<hex>` or bare hex.
/// `None` for anything else, a secret included.
pub fn parse_wallet(s: &str) -> Option<String> {
    let s = s.trim();
    let hex_part = s.strip_prefix(WALLET_PREFIX).or_else(|| s.strip_prefix("did:key:")).unwrap_or(s);
    (hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex_part.to_ascii_lowercase())
}

/// Where a wallet secret is visible to this process, if anywhere: the name
/// of the environment variable, or "key file". A wallet secret has no
/// business on a server; this is the check that says so out loud.
pub fn secret_in_sight(env: impl Iterator<Item = (String, String)>, key_file: &str) -> Option<String> {
    for (name, value) in env {
        if value.contains(WALLET_SECRET_PREFIX) {
            return Some(format!("environment variable {name}"));
        }
    }
    key_file.contains(WALLET_SECRET_PREFIX).then(|| "key file".to_string())
}

/// The tokens a cluster's machines are credited for one report of its
/// head: what it generated, and, when `with_prompt`, also the prompt tokens
/// it processed.
///
/// A request is charged prompt plus answer. With only the answer credited,
/// a wallet whose machines serve its own requests gets back about a ninth
/// of what it pays (our requests are some 1,150 prompt and 150 answer
/// tokens): it drains however many machines it has. Crediting the prompt
/// too closes the loop: what is spent on a request is what its machines
/// earn for serving it. The operator chose that (2026-11-26: "so nothing
/// stops while we start to build up a balance"); `with_prompt` false is
/// the earlier rule.
pub fn earned_tokens(generated: u64, prompt: u64, with_prompt: bool) -> u64 {
    if with_prompt {
        generated + prompt
    } else {
        generated
    }
}

/// The holder name under which a signed caller's usage is kept.
pub fn account_holder(pubkey_hex: &str) -> String {
    format!("{ACCOUNT_PREFIX}{pubkey_hex}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Internal,
    Metered,
    Demo,
    /// A signed caller paying with its credit balance. Never read from the
    /// key file: [`Plan::parse`] does not know it.
    Credits,
}

impl Plan {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "internal" => Some(Self::Internal),
            "metered" => Some(Self::Metered),
            "demo" => Some(Self::Demo),
            _ => None,
        }
    }
}

/// What a key may spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyPlan {
    pub plan: Plan,
    /// Tokens (in and out) per UTC day; `None` is no cap.
    pub daily_tokens: Option<u64>,
}

impl KeyPlan {
    pub fn internal() -> Self {
        Self { plan: Plan::Internal, daily_tokens: None }
    }

    /// A signed caller: no daily quota, its balance is the limit.
    pub fn credits() -> Self {
        Self { plan: Plan::Credits, daily_tokens: None }
    }

    /// The plan of a key-file line's extra fields (`[plan] [daily=<n>]`),
    /// for holder `name`.
    pub fn from_fields<'a>(name: &str, fields: impl Iterator<Item = &'a str>) -> Self {
        let mut plan = None;
        let mut daily = None;
        for f in fields {
            if let Some(n) = f.strip_prefix("daily=") {
                daily = n.parse().ok();
            } else if let Some(p) = Plan::parse(f) {
                plan = Some(p);
            }
        }
        let plan = plan.unwrap_or(if INTERNAL_HOLDERS.contains(&name) { Plan::Internal } else { Plan::Metered });
        let daily_tokens = match plan {
            Plan::Internal => None,
            Plan::Metered => Some(daily.unwrap_or(DEFAULT_DAILY_TOKENS)),
            Plan::Demo => Some(daily.unwrap_or(DEMO_DAILY_TOKENS)),
            Plan::Credits => None,
        };
        Self { plan, daily_tokens }
    }

    pub fn is_internal(&self) -> bool {
        self.plan == Plan::Internal
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyUsage {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// UTC day (days since 1970) of `day_tokens`.
    pub day: u64,
    pub day_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeCredit {
    /// Tokens credited, each weighted by the share of the model this node
    /// held when its cluster produced it.
    pub credits: f64,
    /// Tokens of the clusters it was in, unweighted.
    pub tokens_served: u64,
    /// Of those, as head.
    pub tokens_as_head: u64,
    /// Of `credits`, what was earned while the node named another wallet:
    /// it counts for that wallet, not for the node's own key.
    #[serde(default)]
    pub to_wallet: f64,
    /// Credits from copies with machines the hub does not trust: their
    /// heads' reports are not checked yet, so these cannot be spent until
    /// a replay check confirms them (pool-trust-and-balance B3).
    #[serde(default)]
    pub pending: f64,
}

/// What a wallet holds beyond its own key's entries (POOL47).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WalletBook {
    /// Credits earned for it by nodes that name it.
    pub earned: f64,
    /// Tokens spent through issued keys bound to it.
    pub charged: u64,
    pub merged_in: u64,
    pub merged_out: u64,
    /// Set once it merged into another wallet: what its nodes earn from
    /// then on goes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_into: Option<String>,
}

/// The wallet a node named, and since when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub wallet: String,
    pub since: u64,
}

/// Why a merge was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeError {
    SameWallet,
    /// The destination has itself merged away.
    Retired,
    NothingToMove,
}

/// A signed caller, named by its public key (hex).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// Free credits given when it was first seen.
    pub granted: u64,
    pub first_seen: u64,
}

/// What a signed caller has, in credits (one per token).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Balance {
    pub granted: u64,
    /// Whole credits earned by serving: by the node with the same key, and
    /// by every node that names this wallet.
    pub earned: u64,
    /// Prompt plus answer tokens of its answered requests: signed with its
    /// key, or through an issued key bound to it.
    pub spent: u64,
    /// Earned credits merged in from other wallets, and merged out.
    #[serde(default)]
    pub merged_in: u64,
    #[serde(default)]
    pub merged_out: u64,
    /// `granted + earned + merged_in - merged_out - spent`; below zero
    /// after a last answer that cost more than was left.
    pub balance: i64,
    /// Earned in copies whose work is not verified yet: shown, not
    /// spendable, not in `balance` (B3).
    #[serde(default)]
    pub pending: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerData {
    #[serde(default)]
    pub keys: HashMap<String, KeyUsage>,
    #[serde(default)]
    pub nodes: HashMap<String, NodeCredit>,
    #[serde(default)]
    pub accounts: HashMap<String, Account>,
    /// When each network got a welcome package, newest last. The key is a
    /// salted hash of the network ([`network_of`]): the ledger holds no
    /// address, and the hash means nothing without this file's salt.
    #[serde(default)]
    pub networks: HashMap<String, Vec<u64>>,
    #[serde(default)]
    pub network_salt: String,
    /// The wallet each node named (POOL47). A node not listed earns into
    /// its own key.
    #[serde(default)]
    pub bindings: HashMap<String, Binding>,
    #[serde(default)]
    pub wallets: HashMap<String, WalletBook>,
    /// Per node or wallet (bare hex): one row per UTC day, the last
    /// [`DAYS_KEPT`] days (pool-trust-and-balance A1). Counts only.
    #[serde(default)]
    pub days: HashMap<String, std::collections::BTreeMap<u64, DayRow>>,
    /// Per node or wallet: its latest activity, newest last, at most
    /// [`RECENT_KEPT`]. Counts and tokens, never content.
    #[serde(default)]
    pub recent: HashMap<String, std::collections::VecDeque<Activity>>,
}

/// Days of history kept per node and wallet.
pub const DAYS_KEPT: u64 = 30;
/// Latest activity lines kept per node and wallet.
pub const RECENT_KEPT: usize = 20;
/// Activity of one kind closer than this to the last line joins it: a head
/// reports every few seconds, and one answer is one line.
pub const RECENT_JOIN_SECS: u64 = 60;

/// One UTC day of a node or a wallet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DayRow {
    /// Credits earned (weighted by the share held, as in [`NodeCredit`]).
    #[serde(default)]
    pub earned: f64,
    /// Credits spent asking (prompt plus answer tokens).
    #[serde(default)]
    pub spent: u64,
    /// Tokens of the copies it served in, unweighted.
    #[serde(default)]
    pub served_tokens: u64,
    /// Requests its copies finished.
    #[serde(default)]
    pub served_requests: u64,
    /// Requests it asked.
    #[serde(default)]
    pub asked_requests: u64,
    /// Seconds connected and lending.
    #[serde(default)]
    pub online_secs: u64,
}

/// One line of latest activity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    /// Unix seconds of the last report folded into this line.
    pub t: u64,
    /// `served` (its copy answered) or `asked` (it spent).
    pub kind: String,
    pub requests: u64,
    pub tokens: u64,
    /// Credits it earned (served) or spent (asked).
    pub credits: f64,
}

/// The public account of a node or a wallet (`GET /pool/v1/balance/{id}`).
#[derive(Debug, Clone, Serialize)]
pub struct Statement {
    pub credits: Balance,
    pub days: Vec<(u64, DayRow)>,
    pub recent: Vec<Activity>,
}

fn day_row<'a>(data: &'a mut LedgerData, id: &str, unix_secs: u64) -> &'a mut DayRow {
    let today = utc_day(unix_secs);
    let rows = data.days.entry(id.to_string()).or_default();
    while rows.first_key_value().is_some_and(|(d, _)| *d + DAYS_KEPT <= today) {
        rows.pop_first();
    }
    rows.entry(today).or_default()
}

fn note(data: &mut LedgerData, id: &str, kind: &str, requests: u64, tokens: u64, credits: f64, unix_secs: u64) {
    let lines = data.recent.entry(id.to_string()).or_default();
    if let Some(last) = lines.back_mut().filter(|l| l.kind == kind && unix_secs < l.t + RECENT_JOIN_SECS) {
        last.t = unix_secs;
        last.requests += requests;
        last.tokens += tokens;
        last.credits += credits;
        return;
    }
    lines.push_back(Activity { t: unix_secs, kind: kind.to_string(), requests, tokens, credits });
    while lines.len() > RECENT_KEPT {
        lines.pop_front();
    }
}

/// Why a request is refused before it queues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverQuota {
    pub used: u64,
    pub quota: u64,
}

pub struct Ledger {
    path: Option<PathBuf>,
    state: Mutex<(LedgerData, bool)>,
    /// Issued keys bound to a wallet (from the key file, not saved here):
    /// what such a key spends is charged to the wallet.
    key_wallets: Mutex<HashMap<String, String>>,
    /// Of those, the keys that are served even when the wallet is at zero
    /// or below (`overdraft` in the key file): the debt is booked and the
    /// wallet's later earnings pay it.
    overdraft: Mutex<std::collections::HashSet<String>>,
}

pub fn utc_day(unix_secs: u64) -> u64 {
    unix_secs / 86_400
}

impl Ledger {
    /// A ledger kept in `path` (loaded now when it exists), or in memory.
    pub fn open(path: Option<PathBuf>) -> Self {
        let data = path
            .as_ref()
            .and_then(|p| match std::fs::read_to_string(p) {
                Ok(t) => match serde_json::from_str::<LedgerData>(&t) {
                    Ok(d) => {
                        info!(path = %p.display(), keys = d.keys.len(), nodes = d.nodes.len(), "Credits loaded");
                        Some(d)
                    }
                    Err(e) => {
                        // Keep the unreadable file for the operator; start
                        // counting again beside it.
                        warn!(path = %p.display(), error = %e, "Credits file unreadable; starting a new ledger");
                        let _ = std::fs::rename(p, p.with_extension("corrupt"));
                        None
                    }
                },
                Err(_) => None,
            })
            .unwrap_or_default();
        Self { path, state: Mutex::new((data, false)), key_wallets: Mutex::new(HashMap::new()), overdraft: Mutex::new(Default::default()) }
    }

    pub fn from_env() -> Self {
        Self::open(std::env::var_os("HYVERK_CREDITS_FILE").filter(|p| !p.is_empty()).map(Into::into))
    }

    /// May `holder` start a request today?
    pub fn allow(&self, holder: &str, plan: &KeyPlan, unix_secs: u64) -> Result<(), OverQuota> {
        let Some(quota) = plan.daily_tokens else { return Ok(()) };
        let st = self.state.lock().unwrap();
        let used = st.0.keys.get(holder).filter(|u| u.day == utc_day(unix_secs)).map_or(0, |u| u.day_tokens);
        if used >= quota {
            return Err(OverQuota { used, quota });
        }
        Ok(())
    }

    /// One answered request of `holder`.
    pub fn spend(&self, holder: &str, prompt: u64, completion: u64, unix_secs: u64) {
        let mut st = self.state.lock().unwrap();
        // The public statement of whoever pays: the signing key, or the
        // wallet an issued key is bound to.
        let payer = holder
            .strip_prefix(ACCOUNT_PREFIX)
            .map(str::to_string)
            .or_else(|| self.key_wallets.lock().unwrap().get(holder).cloned());
        if let Some(payer) = payer {
            let row = day_row(&mut st.0, &payer, unix_secs);
            row.spent += prompt + completion;
            row.asked_requests += 1;
            note(&mut st.0, &payer, "asked", 1, prompt + completion, (prompt + completion) as f64, unix_secs);
        }
        let u = st.0.keys.entry(holder.to_string()).or_default();
        let today = utc_day(unix_secs);
        if u.day != today {
            u.day = today;
            u.day_tokens = 0;
        }
        u.requests += 1;
        u.prompt_tokens += prompt;
        u.completion_tokens += completion;
        u.day_tokens += prompt + completion;
        // An issued key bound to a wallet: the key keeps its own count
        // above, and the wallet pays.
        if let Some(wallet) = self.key_wallets.lock().unwrap().get(holder) {
            st.0.wallets.entry(wallet.clone()).or_default().charged += prompt + completion;
        }
        st.1 = true;
    }

    /// Which issued keys are bound to which wallet, as the key file says
    /// now. Replaces what was set before.
    pub fn set_key_wallets(&self, map: HashMap<String, String>) {
        *self.key_wallets.lock().unwrap() = map;
    }

    /// Which bound keys are never refused for lack of credits. Replaces
    /// what was set before. A key that is not bound to a wallet has nothing
    /// to overdraw and is not affected by being listed.
    pub fn set_overdraft(&self, holders: std::collections::HashSet<String>) {
        *self.overdraft.lock().unwrap() = holders;
    }

    /// May this bound key go on with its wallet at zero or below?
    pub fn may_overdraw(&self, holder: &str) -> bool {
        self.overdraft.lock().unwrap().contains(holder)
    }

    /// The wallet an issued key is bound to.
    pub fn key_wallet(&self, holder: &str) -> Option<String> {
        self.key_wallets.lock().unwrap().get(holder).cloned()
    }

    /// The wallet `node` earns into: the one it named (following a merge),
    /// or its own key.
    pub fn wallet_of(&self, node: &str) -> String {
        Self::wallet_in(&self.state.lock().unwrap().0, node)
    }

    fn wallet_in(data: &LedgerData, node: &str) -> String {
        let mut w = data.bindings.get(node).map_or(node, |b| b.wallet.as_str());
        // A retired wallet hands its nodes' earnings on. Chains are short;
        // the bound is against a loop written by hand into the file.
        for _ in 0..8 {
            match data.wallets.get(w).and_then(|b| b.retired_into.as_deref()) {
                Some(next) => w = next,
                None => break,
            }
        }
        w.to_string()
    }

    /// A node names the wallet it earns into (`None`: its own key). True
    /// when the binding is now as asked; false when the node changed
    /// wallet too recently and keeps the one it had.
    pub fn bind(&self, node: &str, wallet: Option<&str>, unix_secs: u64) -> bool {
        let mut st = self.state.lock().unwrap();
        let wanted = wallet.filter(|w| *w != node);
        let current = st.0.bindings.get(node);
        if current.map(|b| b.wallet.as_str()) == wanted {
            return true;
        }
        if current.is_some_and(|b| unix_secs < b.since.saturating_add(REBIND_EVERY_SECS)) {
            return false;
        }
        match wanted {
            Some(w) => {
                st.0.bindings.insert(node.to_string(), Binding { wallet: w.to_string(), since: unix_secs });
            }
            None => {
                st.0.bindings.remove(node);
            }
        }
        st.1 = true;
        true
    }

    /// Move everything `from` earned and has not spent into `to`, and
    /// retire `from`: its nodes earn into `to` from now on. Welcome credits
    /// stay where they were given. The caller has checked that `from`'s
    /// key signed this. Returns the credits moved.
    pub fn merge(&self, from: &str, to: &str) -> Result<u64, MergeError> {
        if from == to {
            return Err(MergeError::SameWallet);
        }
        let mut st = self.state.lock().unwrap();
        if st.0.wallets.get(to).is_some_and(|w| w.retired_into.is_some()) {
            return Err(MergeError::Retired);
        }
        let b = Self::balance_in(&st.0, from);
        // Welcome credits are spent first, so what is left of the earned
        // side is the balance, capped by what was earned or merged in.
        let movable = b.balance.max(0).min((b.earned + b.merged_in).saturating_sub(b.merged_out) as i64) as u64;
        let already = st.0.wallets.get(from).is_some_and(|w| w.retired_into.is_some());
        if movable == 0 && already {
            return Err(MergeError::NothingToMove);
        }
        let src = st.0.wallets.entry(from.to_string()).or_default();
        src.merged_out += movable;
        src.retired_into = Some(to.to_string());
        st.0.wallets.entry(to.to_string()).or_default().merged_in += movable;
        st.1 = true;
        Ok(movable)
    }

    fn balance_in(data: &LedgerData, pubkey: &str) -> Balance {
        let granted = data.accounts.get(pubkey).map_or(0, |a| a.granted);
        let own = data.nodes.get(pubkey).map_or(0.0, |n| (n.credits - n.to_wallet).max(0.0));
        let book = data.wallets.get(pubkey);
        let earned = (own + book.map_or(0.0, |w| w.earned)).floor() as u64;
        let signed = data.keys.get(&account_holder(pubkey)).map_or(0, |u| u.prompt_tokens + u.completion_tokens);
        let spent = signed + book.map_or(0, |w| w.charged);
        let (merged_in, merged_out) = book.map_or((0, 0), |w| (w.merged_in, w.merged_out));
        let balance = (granted + earned + merged_in) as i64 - (merged_out + spent) as i64;
        let pending = data.nodes.get(pubkey).map_or(0.0, |n| n.pending).floor() as u64;
        Balance { granted, earned, spent, merged_in, merged_out, balance, pending }
    }

    /// `tokens` produced by a cluster whose members held `shares` bytes
    /// each (head first): every member earns its share of them.
    pub fn credit(&self, shares: &[(String, u64)], tokens: u64) {
        self.credit_at(shares, tokens, 0, crate::hub::unix_now());
    }

    /// [`Self::credit`], with the requests the copy finished in this report
    /// and the time, for the daily rows and the latest activity.
    pub fn credit_at(&self, shares: &[(String, u64)], tokens: u64, requests: u64, unix_secs: u64) {
        let total: u64 = shares.iter().map(|(_, b)| b).sum();
        if (tokens == 0 && requests == 0) || total == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for (i, (node, bytes)) in shares.iter().enumerate() {
            let share = tokens as f64 * *bytes as f64 / total as f64;
            let wallet = Self::wallet_in(&st.0, node);
            let row = day_row(&mut st.0, node, unix_secs);
            row.earned += share;
            row.served_tokens += tokens;
            row.served_requests += requests;
            note(&mut st.0, node, "served", requests, tokens, share, unix_secs);
            if wallet != *node {
                let row = day_row(&mut st.0, &wallet, unix_secs);
                row.earned += share;
                row.served_tokens += tokens;
                row.served_requests += requests;
                note(&mut st.0, &wallet, "served", requests, tokens, share, unix_secs);
            }
            let c = st.0.nodes.entry(node.clone()).or_default();
            c.credits += share;
            c.tokens_served += tokens;
            if i == 0 {
                c.tokens_as_head += tokens;
            }
            // The machine's own figure stays whole; a node that names a
            // wallet earns for that wallet.
            if wallet != *node {
                c.to_wallet += share;
                st.0.wallets.entry(wallet).or_default().earned += share;
            }
        }
        st.1 = true;
    }

    /// Is `pubkey` a signed caller we already granted credits to?
    pub fn has_account(&self, pubkey: &str) -> bool {
        self.state.lock().unwrap().0.accounts.contains_key(pubkey)
    }

    /// Give `pubkey` its welcome package if it never had one and its
    /// network (see [`network_of`]) is inside `policy`. Once per key, for
    /// good; per network, what the policy allows. Decided and written under
    /// one lock, so two requests at once cannot both be first.
    pub fn welcome(&self, pubkey: &str, network: &str, policy: &WelcomePolicy, unix_secs: u64) -> Welcome {
        let mut st = self.state.lock().unwrap();
        if st.0.accounts.contains_key(pubkey) {
            return Welcome::Already;
        }
        let today = utc_day(unix_secs);
        let given_today = st.0.accounts.values().filter(|a| utc_day(a.first_seen) == today).count();
        if given_today >= policy.per_day as usize {
            return Welcome::Refused;
        }
        if st.0.network_salt.is_empty() {
            st.0.network_salt = hyverk_pool::identity::random_secret();
        }
        let tag = {
            use sha2::{Digest, Sha256};
            hex::encode(&Sha256::digest(format!("{}:{network}", st.0.network_salt).as_bytes())[..16])
        };
        let since = unix_secs.saturating_sub(policy.window_secs);
        let seen = st.0.networks.entry(tag).or_default();
        seen.retain(|t| *t > since);
        let cooling = seen.last().is_some_and(|last| unix_secs < last.saturating_add(policy.cooldown_secs));
        if cooling || seen.len() >= policy.per_network as usize {
            if seen.is_empty() {
                st.0.networks.retain(|_, v| !v.is_empty());
            }
            return Welcome::Refused;
        }
        seen.push(unix_secs);
        st.0.accounts.insert(pubkey.to_string(), Account { granted: policy.credits, first_seen: unix_secs });
        st.1 = true;
        Welcome::Granted
    }

    /// What the wallet `pubkey` has: its welcome grant, plus what was
    /// earned for it (by the node with that key and by every node naming
    /// it), plus merges in, minus merges out and what it spent.
    pub fn balance(&self, pubkey: &str) -> Balance {
        Self::balance_in(&self.state.lock().unwrap().0, pubkey)
    }

    /// Tokens served by a copy whose machines are not all trusted: each
    /// member's share is recorded as pending, not earned (B3). Counted in
    /// the machine's served tokens; never in a balance until checked.
    pub fn credit_pending(&self, shares: &[(String, u64)], tokens: u64, requests: u64, unix_secs: u64) {
        let total: u64 = shares.iter().map(|(_, b)| b).sum();
        if (tokens == 0 && requests == 0) || total == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for (node, bytes) in shares {
            let share = tokens as f64 * *bytes as f64 / total as f64;
            let row = day_row(&mut st.0, node, unix_secs);
            row.served_tokens += tokens;
            row.served_requests += requests;
            note(&mut st.0, node, "served_pending", requests, tokens, share, unix_secs);
            let c = st.0.nodes.entry(node.clone()).or_default();
            c.pending += share;
            c.tokens_served += tokens;
        }
        st.1 = true;
    }

    /// Seconds `nodes` were connected and lending. Kept in memory and
    /// written with the next change (or at stop): uptime alone never makes
    /// the hub write its ledger.
    pub fn online(&self, nodes: &[String], secs: u64, unix_secs: u64) {
        if secs == 0 || nodes.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for node in nodes {
            day_row(&mut st.0, node, unix_secs).online_secs += secs;
        }
    }

    /// The public statement of a node or a wallet (bare hex): its balance,
    /// its last 30 days, oldest first, and its latest activity, newest
    /// first. `None` when the ledger has never seen it.
    pub fn statement(&self, id: &str, unix_secs: u64) -> Option<Statement> {
        let st = self.state.lock().unwrap();
        let d = &st.0;
        let known = d.nodes.contains_key(id) || d.wallets.contains_key(id) || d.accounts.contains_key(id) || d.days.contains_key(id);
        if !known {
            return None;
        }
        let today = utc_day(unix_secs);
        let days = d
            .days
            .get(id)
            .map(|rows| rows.iter().filter(|(day, _)| *day + DAYS_KEPT > today).map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default();
        let recent = d.recent.get(id).map(|l| l.iter().rev().cloned().collect()).unwrap_or_default();
        Some(Statement { credits: Self::balance_in(d, id), days, recent })
    }

    /// The full id of the node or wallet that `prefix` (at least 8 hex
    /// characters) names, when exactly one does.
    pub fn resolve(&self, prefix: &str) -> Option<String> {
        let p = prefix.trim().to_ascii_lowercase();
        if p.len() < 8 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let st = self.state.lock().unwrap();
        let d = &st.0;
        let mut hits: std::collections::BTreeSet<&String> = d.nodes.keys().chain(d.wallets.keys()).chain(d.days.keys()).filter(|k| k.starts_with(&p)).collect();
        hits.extend(d.accounts.keys().filter(|k| k.starts_with(&p)));
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap().clone())
    }

    /// The nodes that earn into `wallet` now, with what each earned in all.
    pub fn wallet_nodes(&self, wallet: &str) -> Vec<(String, NodeCredit)> {
        let st = self.state.lock().unwrap();
        let mut out: Vec<(String, NodeCredit)> =
            st.0.nodes.iter().filter(|(n, _)| Self::wallet_in(&st.0, n) == wallet).map(|(n, c)| (n.clone(), c.clone())).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn key(&self, holder: &str) -> KeyUsage {
        self.state.lock().unwrap().0.keys.get(holder).cloned().unwrap_or_default()
    }

    pub fn node(&self, node_id: &str) -> NodeCredit {
        self.state.lock().unwrap().0.nodes.get(node_id).cloned().unwrap_or_default()
    }

    pub fn snapshot(&self) -> LedgerData {
        self.state.lock().unwrap().0.clone()
    }

    /// Write the ledger out when it changed since the last flush.
    pub fn flush(&self) {
        let Some(path) = &self.path else { return };
        let json = {
            let mut st = self.state.lock().unwrap();
            if !st.1 {
                return;
            }
            st.1 = false;
            serde_json::to_vec(&st.0)
        };
        let Ok(json) = json else { return };
        let tmp = path.with_extension("tmp");
        let written = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = written {
            warn!(path = %path.display(), error = %e, "Credits not saved; will retry");
            self.state.lock().unwrap().1 = true;
        }
    }
}

/// Tokens of one answer, read from what the head sent back: `usage`
/// (OpenAI) or llama-server's `timings`. Sees chunks as they pass and keeps
/// only a small tail and a count of streamed events.
#[derive(Default)]
pub struct UsageMeter {
    tail: Vec<u8>,
    events: u64,
}

const TAIL: usize = 16 * 1024;

impl UsageMeter {
    pub fn feed(&mut self, chunk: &[u8]) {
        self.events += chunk.windows(6).filter(|w| *w == b"data: ").count() as u64;
        self.tail.extend_from_slice(chunk);
        if self.tail.len() > TAIL {
            let cut = self.tail.len() - TAIL;
            self.tail.drain(..cut);
        }
    }

    /// `(prompt, completion)` tokens. When the answer said nothing, a
    /// stream counts one token per content event; a whole answer counts 0.
    pub fn tokens(&self) -> (u64, u64) {
        let text = String::from_utf8_lossy(&self.tail);
        let num = |key: &str| -> Option<u64> {
            let at = text.rfind(&format!("\"{key}\""))?;
            let rest = &text[at + key.len() + 2..];
            let rest = rest.trim_start().strip_prefix(':')?.trim_start();
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            rest[..end].parse().ok()
        };
        let prompt = num("prompt_tokens").or_else(|| num("prompt_n")).unwrap_or(0);
        let completion = num("completion_tokens")
            .or_else(|| num("predicted_n"))
            .unwrap_or_else(|| self.events.saturating_sub(1));
        (prompt, completion)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B3: what an unchecked copy serves is pending: shown, never in the
    /// balance. Negative control: the same tokens through `credit_at` are
    /// earned and spendable.
    #[test]
    fn unchecked_copies_earn_pending_credits_only() {
        let l = Ledger::open(None);
        l.credit_pending(&[("aa".into(), 1), ("bb".into(), 1)], 1000, 1, 100);
        let b = l.balance("aa");
        assert_eq!((b.earned, b.pending, b.balance), (0, 500, 0));
        assert_eq!(l.node("aa").tokens_served, 1000);
        l.credit_at(&[("aa".into(), 1), ("bb".into(), 1)], 1000, 1, 200);
        let b = l.balance("aa");
        assert_eq!((b.earned, b.pending, b.balance), (500, 500, 500));
    }

    /// pool-trust-and-balance A1: a machine's statement has one row per
    /// day, its latest activity, its lending time, and what its wallet
    /// sees. Negative controls: an id the ledger never saw has no
    /// statement; a prefix that names two machines names none; rows older
    /// than 30 days drop off.
    #[test]
    fn statement_keeps_days_activity_and_uptime() {
        let l = Ledger::open(None);
        let (a, b) = ("aa11bb22".repeat(8), "aa11bb33".repeat(8));
        let day = 20_000 * 86_400;
        assert!(l.statement(&a, day).is_none(), "never seen: no statement");
        l.bind(&b, Some(&"ee".repeat(32)), 0);
        l.credit_at(&[(a.clone(), 3), (b.clone(), 1)], 1000, 1, day + 10);
        l.credit_at(&[(a.clone(), 3), (b.clone(), 1)], 200, 0, day + 30); // same answer, later report
        l.credit_at(&[(a.clone(), 3), (b.clone(), 1)], 400, 1, day + 500); // next answer
        l.online(std::slice::from_ref(&a), 90, day + 600);
        l.spend(&account_holder(&a), 100, 20, day + 700);
        let s = l.statement(&a, day + 800).unwrap();
        assert_eq!(s.days.len(), 1);
        let r = &s.days[0].1;
        assert_eq!((r.earned.round() as u64, r.served_tokens, r.served_requests, r.online_secs), (1200, 1600, 2, 90));
        assert_eq!((r.spent, r.asked_requests), (120, 1));
        let kinds: Vec<(&str, u64, u64)> = s.recent.iter().map(|x| (x.kind.as_str(), x.requests, x.tokens)).collect();
        assert_eq!(kinds, vec![("asked", 1, 120), ("served", 1, 400), ("served", 1, 1200)], "newest first; reports of one answer join");
        assert_eq!(s.credits.balance, 1200 - 120);
        // The wallet b names sees what b earned.
        let w = l.statement(&"ee".repeat(32), day + 800).unwrap();
        assert_eq!(w.days[0].1.earned.round() as u64, 400);
        assert_eq!(w.credits.earned, 400);
        // Prefixes: unique names one, shared names none, short is refused.
        assert_eq!(l.resolve(&a[..12]), Some(a.clone()));
        assert_eq!(l.resolve("aa11bb2"), None, "under 8 characters");
        assert_eq!(l.resolve("aa11bb"), None);
        assert_eq!(l.resolve(&format!("{}", &a[..6])), None);
        assert_eq!(l.resolve("aa11bb2"), None);
        l.credit_at(&[("aa11bb22ff".to_string() + &"0".repeat(54), 1)], 5, 0, day);
        assert_eq!(l.resolve("aa11bb22"), None, "two machines share the prefix");
        // Thirty days later the old row is gone.
        l.online(std::slice::from_ref(&a), 5, day + 30 * 86_400);
        let later = l.statement(&a, day + 30 * 86_400).unwrap();
        assert_eq!(later.days.len(), 1);
        assert_eq!(later.days[0].1.online_secs, 5);
        // Uptime alone does not mark the ledger for writing.
        let quiet = Ledger::open(None);
        quiet.online(std::slice::from_ref(&a), 5, day);
        assert!(!quiet.state.lock().unwrap().1);
    }

    /// POOL46: a signed caller's balance is grant + earned - spent, and the
    /// grant happens once. Negative control: a second grant changes nothing,
    /// and a key with no account and no node has nothing.
    #[test]
    fn account_balance_is_grant_plus_earned_minus_spent() {
        let l = Ledger::open(None);
        assert_eq!(l.balance("aa"), Balance::default(), "unknown key has nothing");
        let p = WelcomePolicy::default();
        assert_eq!(l.welcome("aa", "198.51.100.0/24", &p, 10), Welcome::Granted);
        assert_eq!(l.welcome("aa", "203.0.113.0/24", &p, 11), Welcome::Already, "once per key, from anywhere");
        assert!(l.has_account("aa") && !l.has_account("bb"));
        // The node with the same key serves: 1000 tokens, holding 3/4 of the model.
        l.credit(&[("aa".to_string(), 3), ("cc".to_string(), 1)], 1000);
        l.spend(&account_holder("aa"), 400, 100, 20);
        let b = l.balance("aa");
        assert_eq!((b.granted, b.earned, b.spent), (WELCOME_CREDITS, 750, 500));
        assert_eq!(b.balance, WELCOME_CREDITS as i64 + 250);
        // A node that only lends, never granted: it can spend what it earned.
        assert_eq!(l.balance("cc").balance, 250);
        // Spending past the balance shows as a negative balance, not a wrap.
        l.spend(&account_holder("cc"), 300, 0, 21);
        assert_eq!(l.balance("cc").balance, -50);
        // An issued key named like a public key is a different ledger entry.
        l.spend("aa", 9, 9, 22);
        assert_eq!(l.balance("aa").spent, 500);
    }

    #[test]
    fn accounts_survive_a_reload_and_old_files_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credits.json");
        std::fs::write(&path, r#"{"keys":{},"nodes":{}}"#).unwrap();
        let l = Ledger::open(Some(path.clone()));
        let p = WelcomePolicy { credits: 7, ..WelcomePolicy::default() };
        assert_eq!(l.welcome("aa", "198.51.100.0/24", &p, 1), Welcome::Granted);
        l.flush();
        let again = Ledger::open(Some(path.clone()));
        assert_eq!(again.balance("aa").granted, 7);
        // A restart forgets neither the key nor the network: the same
        // network asking with a new key right after is still cooling down.
        assert_eq!(again.welcome("aa", "198.51.100.0/24", &p, 2), Welcome::Already);
        assert_eq!(again.welcome("bb", "198.51.100.0/24", &p, 2), Welcome::Refused);
        // The file holds no address, only a salted tag.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("198.51.100"), "{text}");
    }

    /// The package is once per person, a person being a network. Negative
    /// controls, each of which must be refused: a second key from the same
    /// network inside the cooldown; a key past the network's share once the
    /// cooldown is over; a key when the day's packages are gone. And the
    /// ones that must pass: another network, and the same network after its
    /// window has moved on.
    #[test]
    fn welcome_is_once_per_network_within_the_policy() {
        let p = WelcomePolicy { credits: 10, cooldown_secs: 100, per_network: 2, window_secs: 1000, per_day: 50, calls_per_hour: 1 };
        let l = Ledger::open(None);
        let net = "198.51.100.0/24";
        assert_eq!(l.welcome("k1", net, &p, 1000), Welcome::Granted);
        assert_eq!(l.welcome("k2", net, &p, 1050), Welcome::Refused, "cooling down");
        assert!(!l.has_account("k2"), "a refused key leaves no account");
        assert_eq!(l.welcome("k9", "203.0.113.0/24", &p, 1050), Welcome::Granted, "another network is another person");
        assert_eq!(l.welcome("k2", net, &p, 1100), Welcome::Granted, "after the cooldown, the second of two");
        assert_eq!(l.welcome("k3", net, &p, 1300), Welcome::Refused, "this network had its share");
        assert_eq!(l.welcome("k3", net, &p, 1999), Welcome::Refused, "still inside the window");
        assert_eq!(l.welcome("k3", net, &p, 2200), Welcome::Granted, "the window moved on");
        assert_eq!(l.balance("k3").granted, 10);

        // The day's packages: two, then no more for anyone.
        let day = WelcomePolicy { per_day: 2, ..p };
        let l = Ledger::open(None);
        assert_eq!(l.welcome("a", "10.0.1.0/24", &day, 86_400), Welcome::Granted);
        assert_eq!(l.welcome("b", "10.0.2.0/24", &day, 86_401), Welcome::Granted);
        assert_eq!(l.welcome("c", "10.0.3.0/24", &day, 86_402), Welcome::Refused);
        assert_eq!(l.welcome("c", "10.0.3.0/24", &day, 2 * 86_400), Welcome::Granted, "next day");
    }

    /// POOL47: an issued key bound to a wallet charges the wallet, and what
    /// machines naming that wallet earn pays for it. Negative controls: a
    /// key that is not bound charges no wallet, and a machine that names no
    /// wallet earns only for itself.
    #[test]
    fn a_bound_key_spends_what_the_wallets_machines_earn() {
        let l = Ledger::open(None);
        let (w, other) = ("11".repeat(32), "22".repeat(32));
        l.set_key_wallets([("reddit-classifier".to_string(), w.clone())].into());
        assert_eq!(l.key_wallet("reddit-classifier"), Some(w.clone()));
        assert_eq!(l.key_wallet("someone-else"), None);

        // Three machines name the wallet, a fourth names nothing.
        for n in ["m1", "m2", "m3"] {
            assert!(l.bind(n, Some(&w), 0));
        }
        l.credit(&[("m1".into(), 2), ("m2".into(), 1), ("m3".into(), 1), ("solo".into(), 4)], 8000);
        assert_eq!(l.balance(&w).earned, 4000, "m1 2000 + m2 1000 + m3 1000");
        assert_eq!(l.node("m1").credits, 2000.0, "the machine's own figure stays whole");
        assert_eq!(l.balance("m1").earned, 0, "but it is the wallet's to spend, not the node key's");
        assert_eq!(l.balance("solo").earned, 4000, "a machine with no wallet earns for its own key");
        assert_eq!(l.balance(&other), Balance::default(), "a wallet nobody names has nothing");

        // The bound key spends: its own count moves, and the wallet pays.
        l.spend("reddit-classifier", 1150, 150, 10);
        assert_eq!(l.key("reddit-classifier").prompt_tokens, 1150);
        let b = l.balance(&w);
        assert_eq!((b.earned, b.spent, b.balance), (4000, 1300, 2700));
        // The unbound key spends: no wallet is touched.
        l.spend("someone-else", 500, 500, 10);
        assert_eq!(l.balance(&w).spent, 1300);
        assert_eq!(l.balance(&other).spent, 0);
        // Unbinding the key stops the charging.
        l.set_key_wallets(HashMap::new());
        l.spend("reddit-classifier", 10, 10, 11);
        assert_eq!(l.balance(&w).spent, 1300);
        // Who earns into the wallet, for the owner's view.
        let names: Vec<String> = l.wallet_nodes(&w).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["m1", "m2", "m3"]);
    }

    /// One wallet, many machines, one welcome package; and a node may not
    /// hop between wallets. Negative controls: the second machine on the
    /// wallet brings no second package, and a rebinding inside the wait is
    /// refused and changes nothing.
    #[test]
    fn a_shared_wallet_gets_one_package_and_nodes_do_not_hop() {
        let l = Ledger::open(None);
        let p = WelcomePolicy { credits: 100, cooldown_secs: 0, per_network: 10, window_secs: 1000, per_day: 50, calls_per_hour: 1 };
        let (w, w2) = ("aa".repeat(32), "bb".repeat(32));
        assert!(l.bind("m1", Some(&w), 0) && l.bind("m2", Some(&w), 0));
        assert_eq!(l.welcome(&l.wallet_of("m1"), "10.0.0.0/24", &p, 1), Welcome::Granted);
        assert_eq!(l.welcome(&l.wallet_of("m2"), "10.0.9.0/24", &p, 2), Welcome::Already);
        assert_eq!(l.balance(&w).granted, 100);

        assert!(l.bind("m1", Some(&w), 5), "naming the same wallet again is nothing");
        assert!(!l.bind("m1", Some(&w2), REBIND_EVERY_SECS - 1), "too soon");
        assert_eq!(l.wallet_of("m1"), w);
        assert!(l.bind("m1", Some(&w2), REBIND_EVERY_SECS));
        assert_eq!(l.wallet_of("m1"), w2);
        assert!(!l.bind("m1", None, REBIND_EVERY_SECS + 1), "nor back to its own key right away");
        assert!(l.bind("m3", Some("m3"), 0) && l.wallet_of("m3") == "m3", "naming yourself is naming nothing");
    }

    /// Merge is how a wallet is changed: everything earned moves, welcome
    /// credits stay, and the old wallet's machines earn into the new one.
    /// Negative controls: into itself, into a retired wallet, and a second
    /// merge with nothing left are all refused.
    #[test]
    fn merge_moves_what_was_earned_and_retires_the_wallet() {
        let l = Ledger::open(None);
        let p = WelcomePolicy { credits: 1000, cooldown_secs: 0, per_network: 10, window_secs: 1000, per_day: 50, calls_per_hour: 1 };
        let (old, new, third) = ("0a".repeat(32), "0b".repeat(32), "0c".repeat(32));
        assert!(l.bind("m1", Some(&old), 0));
        assert_eq!(l.welcome(&old, "10.1.0.0/24", &p, 1), Welcome::Granted);
        l.credit(&[("m1".into(), 1)], 5000);
        // 1,400 spent: the welcome 1,000 goes first, then 400 of the earned.
        l.spend(&account_holder(&old), 1400, 0, 2);
        assert_eq!(l.merge(&old, &old), Err(MergeError::SameWallet));
        assert_eq!(l.merge(&old, &new), Ok(4600));
        let (o, n) = (l.balance(&old), l.balance(&new));
        assert_eq!((o.merged_out, o.balance), (4600, 0), "nothing left: the welcome part was already spent");
        assert_eq!((n.merged_in, n.balance, n.granted), (4600, 4600, 0), "no welcome credits travelled");
        // The old wallet's machine now earns for the new one.
        l.credit(&[("m1".into(), 1)], 300);
        assert_eq!(l.balance(&new).balance, 4900);
        assert_eq!(l.balance(&old).balance, 0);
        assert_eq!(l.wallet_of("m1"), new);
        assert_eq!(l.merge(&old, &third), Err(MergeError::NothingToMove));
        assert_eq!(l.merge(&third, &old), Err(MergeError::Retired));

        // Unspent welcome credits stay behind.
        let l = Ledger::open(None);
        assert_eq!(l.welcome(&old, "10.2.0.0/24", &p, 1), Welcome::Granted);
        l.credit(&[(old.clone(), 1)], 200);
        assert_eq!(l.merge(&old, &new), Ok(200));
        assert_eq!(l.balance(&old).balance, 1000, "the package stays where it was given");
    }

    /// The loop a wallet lives on. With only answers credited, three
    /// machines serving their own wallet's requests lose most of what they
    /// pay; with prompts credited too, they break even. Negative control:
    /// the switch off is exactly today's rule.
    #[test]
    fn crediting_the_prompt_is_what_makes_a_closed_loop_break_even() {
        let w = "77".repeat(32);
        let run = |with_prompt: bool| {
            let l = Ledger::open(None);
            l.set_key_wallets([("ours".to_string(), w.clone())].into());
            for n in ["m1", "m2", "m3"] {
                l.bind(n, Some(&w), 0);
            }
            // 100 requests of 1,150 prompt and 150 answer tokens, served by
            // the wallet's own three machines.
            for _ in 0..100 {
                l.credit(&[("m1".into(), 2), ("m2".into(), 1), ("m3".into(), 1)], earned_tokens(150, 1150, with_prompt));
                l.spend("ours", 1150, 150, 1);
            }
            l.balance(&w)
        };
        let today = run(false);
        assert_eq!((today.earned, today.spent, today.balance), (15_000, 130_000, -115_000));
        let closed = run(true);
        assert_eq!((closed.earned, closed.spent, closed.balance), (130_000, 130_000, 0));
        assert_eq!(earned_tokens(150, 1150, false), 150, "off is today's rule");
    }

    /// Only a public wallet id is a wallet; a secret in sight is named.
    /// Negative control: a clean environment and key file find nothing.
    #[test]
    fn wallet_ids_parse_and_a_secret_in_sight_is_found() {
        let h = "Ab".repeat(32);
        assert_eq!(parse_wallet(&format!("mkw_{h}")), Some(h.to_lowercase()));
        assert_eq!(parse_wallet(&format!("did:key:{h}")), Some(h.to_lowercase()));
        assert_eq!(parse_wallet(&format!("mkwsec_{h}")), None, "a secret is not a wallet id");
        assert_eq!(parse_wallet("mkw_abc"), None);
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>().into_iter();
        assert_eq!(secret_in_sight(env(&[("PATH", "/bin"), ("HYVERK_WALLET", &format!("mkw_{h}"))]), "reddit abc wallet=mkw_x"), None);
        assert_eq!(secret_in_sight(env(&[("OUR_WALLET", &format!("mkwsec_{h}"))]), ""), Some("environment variable OUR_WALLET".into()));
        assert_eq!(secret_in_sight(env(&[]), &format!("reddit abc wallet=mkwsec_{h}")), Some("key file".into()));
    }

    /// A person is their /24 or their /64, not one address.
    #[test]
    fn a_network_is_a_slash_24_or_a_slash_64() {
        let n = |s: &str| network_of(Some(s.parse().unwrap()));
        assert_eq!(n("198.51.100.7"), "198.51.100.0/24");
        assert_eq!(n("198.51.100.250"), n("198.51.100.7"));
        assert_ne!(n("198.51.101.7"), n("198.51.100.7"));
        assert_eq!(n("2001:db8:1:2:aaaa::1"), "2001:db8:1:2::/64");
        assert_eq!(n("2001:db8:1:2:ffff:ffff:ffff:ffff"), n("2001:db8:1:2::1"));
        assert_ne!(n("2001:db8:1:3::1"), n("2001:db8:1:2::1"));
        assert_eq!(n("::ffff:198.51.100.9"), "198.51.100.0/24", "IPv4 seen through IPv6 is the same network");
        assert_eq!(network_of(None), "unknown");
    }

    #[test]
    fn welcome_policy_reads_numbers_and_keeps_defaults() {
        assert_eq!(WelcomePolicy::default().credits, WELCOME_CREDITS);
        assert_eq!(WELCOME_CREDITS, 50_000);
    }

    #[test]
    fn plans_come_from_the_key_file_and_our_holders_are_internal() {
        let p = |name: &str, fields: &str| KeyPlan::from_fields(name, fields.split_whitespace());
        assert_eq!(p("reddit-classifier", ""), KeyPlan::internal());
        assert_eq!(p("meshkore-agents", ""), KeyPlan::internal());
        assert_eq!(p("lab", "internal"), KeyPlan::internal());
        assert_eq!(p("alice", ""), KeyPlan { plan: Plan::Metered, daily_tokens: Some(DEFAULT_DAILY_TOKENS) });
        assert_eq!(p("bob", "metered daily=50"), KeyPlan { plan: Plan::Metered, daily_tokens: Some(50) });
        assert_eq!(p("demo", "demo").daily_tokens, Some(DEMO_DAILY_TOKENS));
        // Negative control: an internal holder named in the file as metered is metered.
        assert_eq!(p("reddit-classifier", "metered").plan, Plan::Metered);
    }

    /// A metered key stops at its quota and starts again the next day;
    /// internal keys never stop. Negative control: under quota passes.
    #[test]
    fn quotas_hold_metered_keys_and_never_internal_ones() {
        let l = Ledger::open(None);
        let day = 20_000 * 86_400;
        let metered = KeyPlan { plan: Plan::Metered, daily_tokens: Some(100) };
        assert!(l.allow("m", &metered, day).is_ok());
        l.spend("m", 40, 59, day);
        assert!(l.allow("m", &metered, day).is_ok(), "99 of 100");
        l.spend("m", 1, 0, day);
        assert_eq!(l.allow("m", &metered, day), Err(OverQuota { used: 100, quota: 100 }));
        assert!(l.allow("m", &metered, day + 86_400).is_ok(), "a new day");
        l.spend("i", 1_000_000, 1_000_000, day);
        assert!(l.allow("i", &KeyPlan::internal(), day).is_ok());
        let u = l.key("m");
        assert_eq!((u.requests, u.prompt_tokens, u.completion_tokens), (2, 41, 59));
    }

    /// Earnings follow the bytes each member holds; the head is counted.
    #[test]
    fn members_earn_their_share_of_served_tokens() {
        let l = Ledger::open(None);
        l.credit(&[("h".into(), 30), ("w".into(), 10)], 100);
        assert_eq!(l.node("h").credits, 75.0);
        assert_eq!(l.node("w").credits, 25.0);
        assert_eq!((l.node("h").tokens_as_head, l.node("w").tokens_as_head), (100, 0));
        assert_eq!(l.node("reserve"), NodeCredit::default(), "kept out: nothing");
    }

    /// The ledger survives a restart through its file; an unreadable file
    /// is set aside, not trusted.
    #[test]
    fn the_ledger_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("hyverk-credits-{}-{:?}.json", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let l = Ledger::open(Some(path.clone()));
        l.spend("k", 3, 4, 0);
        l.credit(&[("n".into(), 1)], 7);
        l.flush();
        let again = Ledger::open(Some(path.clone()));
        assert_eq!(again.key("k").completion_tokens, 4);
        assert_eq!(again.node("n").tokens_served, 7);
        std::fs::write(&path, "not json").unwrap();
        let fresh = Ledger::open(Some(path.clone()));
        assert_eq!(fresh.snapshot(), LedgerData::default());
        assert!(path.with_extension("corrupt").exists());
        let _ = std::fs::remove_file(path.with_extension("corrupt"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn usage_is_read_from_the_answer() {
        let mut whole = UsageMeter::default();
        whole.feed(br#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":12,"#);
        whole.feed(br#""completion_tokens":34,"total_tokens":46}}"#);
        assert_eq!(whole.tokens(), (12, 34));
        let mut sse = UsageMeter::default();
        for _ in 0..5 {
            sse.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n");
        }
        sse.feed(b"data: {\"timings\":{\"prompt_n\":7,\"predicted_n\":5}}\n\ndata: [DONE]\n\n");
        assert_eq!(sse.tokens(), (7, 5));
        // Negative control: nothing said, a stream counts its events.
        let mut bare = UsageMeter::default();
        for _ in 0..4 {
            bare.feed(b"data: {}\n\n");
        }
        assert_eq!(bare.tokens(), (0, 3));
    }
}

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
/// Credits a signed caller gets the first time it is seen (POOL46): enough
/// for about fifty requests of 2,000 tokens.
pub const FREE_CREDITS: u64 = 100_000;
/// Prefix of a signed caller's entry in [`LedgerData::keys`], so its usage
/// never collides with the name of an issued key.
pub const ACCOUNT_PREFIX: &str = "mk:";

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
    /// Whole credits the node with the same key earned by serving.
    pub earned: u64,
    /// Prompt plus answer tokens of its answered requests.
    pub spent: u64,
    /// `granted + earned - spent`; below zero after a last answer that
    /// cost more than was left.
    pub balance: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerData {
    #[serde(default)]
    pub keys: HashMap<String, KeyUsage>,
    #[serde(default)]
    pub nodes: HashMap<String, NodeCredit>,
    #[serde(default)]
    pub accounts: HashMap<String, Account>,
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
        Self { path, state: Mutex::new((data, false)) }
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
        st.1 = true;
    }

    /// `tokens` produced by a cluster whose members held `shares` bytes
    /// each (head first): every member earns its share of them.
    pub fn credit(&self, shares: &[(String, u64)], tokens: u64) {
        let total: u64 = shares.iter().map(|(_, b)| b).sum();
        if tokens == 0 || total == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for (i, (node, bytes)) in shares.iter().enumerate() {
            let c = st.0.nodes.entry(node.clone()).or_default();
            c.credits += tokens as f64 * *bytes as f64 / total as f64;
            c.tokens_served += tokens;
            if i == 0 {
                c.tokens_as_head += tokens;
            }
        }
        st.1 = true;
    }

    /// Is `pubkey` a signed caller we already granted credits to?
    pub fn has_account(&self, pubkey: &str) -> bool {
        self.state.lock().unwrap().0.accounts.contains_key(pubkey)
    }

    /// Open the account of `pubkey` with `credits` free ones. False, and
    /// nothing changes, when it already has one: the grant is once per key.
    pub fn grant(&self, pubkey: &str, credits: u64, unix_secs: u64) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.0.accounts.contains_key(pubkey) {
            return false;
        }
        st.0.accounts.insert(pubkey.to_string(), Account { granted: credits, first_seen: unix_secs });
        st.1 = true;
        true
    }

    /// What the signed caller `pubkey` has: its grant, plus what the node
    /// with that key earned, minus what it spent.
    pub fn balance(&self, pubkey: &str) -> Balance {
        let st = self.state.lock().unwrap();
        let granted = st.0.accounts.get(pubkey).map_or(0, |a| a.granted);
        let earned = st.0.nodes.get(pubkey).map_or(0, |n| n.credits.max(0.0).floor() as u64);
        let spent = st.0.keys.get(&account_holder(pubkey)).map_or(0, |u| u.prompt_tokens + u.completion_tokens);
        Balance { granted, earned, spent, balance: (granted + earned) as i64 - spent as i64 }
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

    /// POOL46: a signed caller's balance is grant + earned - spent, and the
    /// grant happens once. Negative control: a second grant changes nothing,
    /// and a key with no account and no node has nothing.
    #[test]
    fn account_balance_is_grant_plus_earned_minus_spent() {
        let l = Ledger::open(None);
        assert_eq!(l.balance("aa"), Balance::default(), "unknown key has nothing");
        assert!(l.grant("aa", FREE_CREDITS, 10));
        assert!(!l.grant("aa", FREE_CREDITS, 11), "the grant is once per key");
        assert!(l.has_account("aa") && !l.has_account("bb"));
        // The node with the same key serves: 1000 tokens, holding 3/4 of the model.
        l.credit(&[("aa".to_string(), 3), ("cc".to_string(), 1)], 1000);
        l.spend(&account_holder("aa"), 400, 100, 20);
        let b = l.balance("aa");
        assert_eq!((b.granted, b.earned, b.spent), (FREE_CREDITS, 750, 500));
        assert_eq!(b.balance, FREE_CREDITS as i64 + 250);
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
        assert!(l.grant("aa", 7, 1));
        l.flush();
        assert_eq!(Ledger::open(Some(path)).balance("aa").granted, 7);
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

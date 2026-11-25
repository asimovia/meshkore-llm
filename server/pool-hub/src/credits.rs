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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Internal,
    Metered,
    Demo,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerData {
    #[serde(default)]
    pub keys: HashMap<String, KeyUsage>,
    #[serde(default)]
    pub nodes: HashMap<String, NodeCredit>,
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

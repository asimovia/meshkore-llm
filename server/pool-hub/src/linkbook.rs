//! Link history that outlives a hub restart (ESC-2).
//!
//! The planner reads each node's RPC link as its last head measured it.
//! Kept only in memory, every restart made it blind: a slow worker stayed
//! in, and a machine never measured under the current hub was never tried.
//! This keeps the measurements, and when each node was last tried in place
//! of a slow worker, in a small JSON file beside the credits ledger
//! (`HYVERK_LINKS_FILE`, else `links.json` in `HYVERK_CREDITS_FILE`'s
//! folder, else in `HYVERK_STATE_DIR`). Times are stored as Unix seconds
//! and come back as ages, so an entry older than the hub's memory is
//! dropped on load like it would have been in memory.

use hyverk_pool::placement::LinkQuality;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    links: BTreeMap<String, Saved>,
    /// Unix seconds of each node's last trial in place of a slow worker.
    #[serde(default)]
    tried: BTreeMap<String, u64>,
    /// Unix seconds each relay endpoint id was last seen on a node in the
    /// pool (POOL54): the relay admits them as soon as a restarted hub is up.
    #[serde(default)]
    relay: BTreeMap<String, u64>,
    /// Each machine's average ms per token as head, by `<node>|<model>`
    /// (POOL79). Kept with no age limit: a head's speed does not go stale
    /// the way a network path does; new measurements move the average.
    #[serde(default)]
    heads: BTreeMap<String, HeadSpeed>,
}

/// A machine's measured speed as head of one model (POOL79).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadSpeed {
    /// Moving average of ms per generated token, whole copy.
    pub ms_per_token: f64,
    pub samples: u64,
}

impl HeadSpeed {
    /// Weight of a new measurement in the average.
    const ALPHA: f64 = 0.2;

    pub fn add(prev: Option<HeadSpeed>, ms: f64) -> HeadSpeed {
        match prev {
            Some(p) if p.ms_per_token.is_finite() => {
                HeadSpeed { ms_per_token: p.ms_per_token + Self::ALPHA * (ms - p.ms_per_token), samples: p.samples + 1 }
            }
            _ => HeadSpeed { ms_per_token: ms, samples: 1 },
        }
    }
}

/// Head speeds by `(node id, model id)`.
pub type Heads = HashMap<(String, String), HeadSpeed>;

#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    path: String,
    rtt_ms: u64,
    ms_per_wait: f64,
    /// Unix seconds of the measurement.
    at: u64,
}

pub type Links = HashMap<String, (Instant, LinkQuality)>;
pub type Tried = HashMap<String, Instant>;
/// Relay endpoint ids of pool nodes, and when each was last seen.
pub type RelayIds = HashMap<String, Instant>;

/// Where the history lives, from the environment.
pub fn path_from_env() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    path_from(var("HYVERK_LINKS_FILE"), var("HYVERK_CREDITS_FILE"), var("HYVERK_STATE_DIR"))
}

fn path_from(links: Option<PathBuf>, credits: Option<PathBuf>, state: Option<PathBuf>) -> Option<PathBuf> {
    links
        .or_else(|| credits.and_then(|c| c.parent().map(|d| d.join("links.json"))))
        .or_else(|| state.map(|d| d.join("links.json")))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `at` (Unix seconds) as an `Instant`, if it is no older than `max_age`.
fn instant_of(at: u64, wall: u64, now: Instant, max_age: Duration) -> Option<Instant> {
    let age = Duration::from_secs(wall.saturating_sub(at));
    (age < max_age).then(|| now.checked_sub(age)).flatten()
}

/// Load what an earlier hub measured, dropping entries older than `max_age`.
pub fn load(path: &Path, now: Instant, max_age: Duration) -> (Links, Tried, RelayIds, Heads) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Default::default(),
    };
    let data: Data = match serde_json::from_str(&text) {
        Ok(d) => d,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "Link history unreadable; starting without it");
            let _ = std::fs::rename(path, path.with_extension("corrupt"));
            return Default::default();
        }
    };
    let wall = unix_now();
    let links: Links = data
        .links
        .into_iter()
        .filter(|(_, s)| s.ms_per_wait.is_finite() && s.ms_per_wait > 0.0)
        .filter_map(|(id, s)| {
            let at = instant_of(s.at, wall, now, max_age)?;
            Some((id, (at, LinkQuality { path: s.path, rtt_ms: s.rtt_ms, ms_per_wait: s.ms_per_wait })))
        })
        .collect();
    let tried: Tried =
        data.tried.into_iter().filter_map(|(id, at)| Some((id, instant_of(at, wall, now, max_age)?))).collect();
    let relay: RelayIds =
        data.relay.into_iter().filter_map(|(id, at)| Some((id, instant_of(at, wall, now, max_age)?))).collect();
    let heads: Heads = data
        .heads
        .into_iter()
        .filter(|(_, h)| h.ms_per_token.is_finite() && h.ms_per_token > 0.0)
        .filter_map(|(k, h)| k.split_once('|').map(|(n, m)| ((n.to_string(), m.to_string()), h)))
        .collect();
    info!(path = %path.display(), links = links.len(), tried = tried.len(), relay = relay.len(), heads = heads.len(), "Link history loaded");
    (links, tried, relay, heads)
}

/// The history as JSON, for [`write`] outside the hub's lock.
pub fn encode(links: &Links, tried: &Tried, relay: &RelayIds, heads: &Heads, now: Instant) -> Vec<u8> {
    let wall = unix_now();
    let at = |t: &Instant| wall.saturating_sub(now.saturating_duration_since(*t).as_secs());
    let data = Data {
        links: links
            .iter()
            .map(|(id, (t, q))| {
                (id.clone(), Saved { path: q.path.clone(), rtt_ms: q.rtt_ms, ms_per_wait: q.ms_per_wait, at: at(t) })
            })
            .collect(),
        tried: tried.iter().map(|(id, t)| (id.clone(), at(t))).collect(),
        relay: relay.iter().map(|(id, t)| (id.clone(), at(t))).collect(),
        heads: heads.iter().map(|((n, m), h)| (format!("{n}|{m}"), *h)).collect(),
    };
    serde_json::to_vec(&data).unwrap_or_default()
}

/// Write atomically; a failure is logged and the caller retries later.
pub fn write(path: &Path, json: &[u8]) -> bool {
    let tmp = path.with_extension("tmp");
    match std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, path)) {
        Ok(()) => true,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "Link history not saved; will retry");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The average follows new measurements without jumping on one.
    #[test]
    fn a_head_speed_is_a_moving_average() {
        let a = HeadSpeed::add(None, 400.0);
        assert_eq!(a, HeadSpeed { ms_per_token: 400.0, samples: 1 });
        let b = HeadSpeed::add(Some(a), 200.0);
        assert_eq!(b.samples, 2);
        assert!((b.ms_per_token - 360.0).abs() < 1e-9, "one sample moves it a fifth of the way: {}", b.ms_per_token);
    }

    #[test]
    fn where_the_file_goes() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert_eq!(path_from(p("/x/l.json"), p("/data/credits.json"), p("/s")), p("/x/l.json"));
        assert_eq!(path_from(None, p("/data/credits.json"), p("/s")), p("/data/links.json"));
        assert_eq!(path_from(None, None, p("/s")), p("/s/links.json"));
        assert_eq!(path_from(None, None, None), None);
    }

    /// What one hub saved, the next loads with the same ages. Negative
    /// control: entries past the memory are dropped, and a broken file is
    /// set aside instead of crashing or being trusted.
    #[test]
    fn history_survives_a_restart_and_ages_out() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("links.json");
        let now = Instant::now();
        let q = |ms: f64| LinkQuality { path: "direct".into(), rtt_ms: 8, ms_per_wait: ms };
        let mut links = Links::new();
        links.insert("pc".into(), (now - Duration::from_secs(600), q(90.0)));
        links.insert("old".into(), (now - Duration::from_secs(7200), q(10.0)));
        let mut tried = Tried::new();
        tried.insert("mac".into(), now - Duration::from_secs(60));
        let mut relay = RelayIds::new();
        relay.insert("ab".repeat(32), now - Duration::from_secs(60));
        relay.insert("cd".repeat(32), now - Duration::from_secs(7200));
        let mut heads = Heads::new();
        heads.insert(("mac".into(), "big".into()), HeadSpeed { ms_per_token: 370.0, samples: 9 });
        assert!(write(&path, &encode(&links, &tried, &relay, &heads, now)));

        let later = Instant::now();
        let (l, t, r, h) = load(&path, later, Duration::from_secs(3600));
        assert_eq!(h, heads, "head speeds survive a restart");
        assert_eq!(r.keys().collect::<Vec<_>>(), vec![&"ab".repeat(32)], "relay ids age out like the rest");
        assert_eq!(l.len(), 1, "the 2 h old entry is past a 1 h memory");
        let (at, got) = &l["pc"];
        assert_eq!(got, &q(90.0));
        let age = later.duration_since(*at).as_secs();
        assert!((599..=602).contains(&age), "age kept: {age}");
        assert!(t.contains_key("mac"));

        std::fs::write(&path, b"{not json").unwrap();
        let (l, t, r, h) = load(&path, later, Duration::from_secs(3600));
        assert!(l.is_empty() && t.is_empty() && r.is_empty() && h.is_empty());
        assert!(path.with_extension("corrupt").is_file());
    }
}

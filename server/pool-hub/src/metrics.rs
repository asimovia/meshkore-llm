//! `GET /metrics` (POOL38): the hub's state in the Prometheus text format.
//!
//! Gauges for what is true now (queue, slots, speed per cluster, link wait
//! per worker, nodes by state) and counters since the hub started
//! (requests, tokens, rejections by reason, replans). Node ids are cut to
//! 12 characters and no address or name leaves the hub. Set
//! `HYVERK_METRICS_TOKEN` to require `Authorization: Bearer <token>`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex};

static REJECTIONS: LazyLock<Mutex<BTreeMap<String, u64>>> = LazyLock::new(Default::default);

/// Count a request the front door refused or failed, by its error type
/// (`pool_unavailable`, `pool_busy`, `insufficient_quota`, ...).
pub fn count_rejection(reason: &str) {
    *REJECTIONS.lock().unwrap().entry(reason.to_string()).or_insert(0) += 1;
}

pub fn rejections() -> BTreeMap<String, u64> {
    REJECTIONS.lock().unwrap().clone()
}

/// What `/metrics` shows, taken under the hub's lock in one go.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub queue_length: usize,
    pub front_in_flight: u32,
    pub nodes_online: usize,
    pub nodes_lending: usize,
    pub nodes_away: usize,
    pub nodes_benched: usize,
    pub nodes_memory_paused: usize,
    pub clusters: Vec<ClusterMetrics>,
    pub requests_total: u64,
    pub tokens_total: u64,
    pub prompt_tokens_total: u64,
    pub relay_bytes_total: u64,
    pub replans_total: u64,
    pub tokens_per_second: f64,
}

#[derive(Debug, Clone, Default)]
pub struct ClusterMetrics {
    pub generation: u64,
    pub model: String,
    /// `serving`, `forming` or `draining`.
    pub state: &'static str,
    pub members: usize,
    pub slots: u32,
    pub active: u32,
    pub tokens_per_second: f64,
    pub estimated_tps: f64,
    /// `(worker short id, path, ms per wait, rtt ms)`.
    pub links: Vec<(String, String, f64, u64)>,
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

pub fn render(s: &Snapshot) -> String {
    let mut o = String::new();
    let mut gauge = |o: &mut String, name: &str, help: &str| {
        let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} gauge");
    };
    gauge(&mut o, "hyverk_queue_length", "Front-door requests waiting for a slot.");
    let _ = writeln!(o, "hyverk_queue_length {}", s.queue_length);
    gauge(&mut o, "hyverk_front_in_flight", "Front-door requests holding a slot.");
    let _ = writeln!(o, "hyverk_front_in_flight {}", s.front_in_flight);
    gauge(&mut o, "hyverk_nodes", "Nodes by state.");
    for (state, n) in [
        ("online", s.nodes_online),
        ("lending", s.nodes_lending),
        ("away", s.nodes_away),
        ("benched", s.nodes_benched),
        ("memory_paused", s.nodes_memory_paused),
    ] {
        let _ = writeln!(o, "hyverk_nodes{{state=\"{state}\"}} {n}");
    }
    gauge(&mut o, "hyverk_clusters", "Clusters by state.");
    for state in ["serving", "forming", "draining"] {
        let n = s.clusters.iter().filter(|c| c.state == state).count();
        let _ = writeln!(o, "hyverk_clusters{{state=\"{state}\"}} {n}");
    }
    gauge(&mut o, "hyverk_cluster_slots", "Engine slots per cluster.");
    for c in &s.clusters {
        let _ = writeln!(o, "hyverk_cluster_slots{{generation=\"{}\",model=\"{}\"}} {}", c.generation, esc(&c.model), c.slots);
    }
    gauge(&mut o, "hyverk_cluster_active", "Requests the hub routed to each cluster now (front door, members, demo).");
    for c in &s.clusters {
        let _ = writeln!(o, "hyverk_cluster_active{{generation=\"{}\"}} {}", c.generation, c.active);
    }
    gauge(&mut o, "hyverk_cluster_members", "Machines per cluster.");
    for c in &s.clusters {
        let _ = writeln!(o, "hyverk_cluster_members{{generation=\"{}\"}} {}", c.generation, c.members);
    }
    gauge(&mut o, "hyverk_cluster_tokens_per_second", "Single-stream generation speed the head reports.");
    for c in &s.clusters {
        let _ = writeln!(o, "hyverk_cluster_tokens_per_second{{generation=\"{}\"}} {}", c.generation, c.tokens_per_second);
    }
    gauge(&mut o, "hyverk_cluster_estimated_tps", "Placement's estimate of the cluster's speed from its links.");
    for c in &s.clusters {
        let _ = writeln!(o, "hyverk_cluster_estimated_tps{{generation=\"{}\"}} {:.3}", c.generation, c.estimated_tps);
    }
    gauge(&mut o, "hyverk_link_ms_per_wait", "Head-to-worker RPC wait per round trip, as the head measures it.");
    for c in &s.clusters {
        for (w, path, ms, _) in &c.links {
            let _ = writeln!(o, "hyverk_link_ms_per_wait{{generation=\"{}\",worker=\"{}\",path=\"{}\"}} {ms:.3}", c.generation, esc(w), esc(path));
        }
    }
    gauge(&mut o, "hyverk_link_rtt_ms", "Head-to-worker round trip the transport reports (0 unknown).");
    for c in &s.clusters {
        for (w, path, _, rtt) in &c.links {
            let _ = writeln!(o, "hyverk_link_rtt_ms{{generation=\"{}\",worker=\"{}\",path=\"{}\"}} {rtt}", c.generation, esc(w), esc(path));
        }
    }
    gauge(&mut o, "hyverk_tokens_per_second", "Tokens per second over the last minute, all clusters.");
    let _ = writeln!(o, "hyverk_tokens_per_second {}", s.tokens_per_second);
    let mut counter = |o: &mut String, name: &str, help: &str, v: u64| {
        let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} counter\n{name} {v}");
    };
    counter(&mut o, "hyverk_requests_total", "Requests the heads finished.", s.requests_total);
    counter(&mut o, "hyverk_tokens_total", "Tokens the heads generated.", s.tokens_total);
    counter(&mut o, "hyverk_prompt_tokens_total", "Prompt tokens the heads read.", s.prompt_tokens_total);
    counter(&mut o, "hyverk_relay_bytes_total", "Bytes the hub's link relay carried.", s.relay_bytes_total);
    counter(&mut o, "hyverk_replans_total", "Placement runs.", s.replans_total);
    let _ = writeln!(o, "# HELP hyverk_rejections_total Front-door requests refused or failed, by reason.\n# TYPE hyverk_rejections_total counter");
    for (reason, n) in rejections() {
        let _ = writeln!(o, "hyverk_rejections_total{{reason=\"{}\"}} {n}", esc(&reason));
    }
    o
}

/// Whether a scrape may read `/metrics`.
pub fn allowed(token: Option<&str>, headers: &axum::http::HeaderMap) -> bool {
    let Some(token) = token.filter(|t| !t.is_empty()) else { return true };
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|v| v.trim().as_bytes() == token.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_every_family_with_labels() {
        count_rejection("pool_busy");
        let s = Snapshot {
            queue_length: 3,
            nodes_online: 4,
            clusters: vec![ClusterMetrics {
                generation: 9,
                model: "qwen".into(),
                state: "serving",
                members: 2,
                slots: 2,
                active: 1,
                tokens_per_second: 7.5,
                estimated_tps: 12.0,
                links: vec![("abc".into(), "relay".into(), 41.5, 30)],
            }],
            ..Snapshot::default()
        };
        let text = render(&s);
        for line in [
            "hyverk_queue_length 3",
            "hyverk_nodes{state=\"online\"} 4",
            "hyverk_clusters{state=\"serving\"} 1",
            "hyverk_cluster_slots{generation=\"9\",model=\"qwen\"} 2",
            "hyverk_cluster_active{generation=\"9\"} 1",
            "hyverk_cluster_tokens_per_second{generation=\"9\"} 7.5",
            "hyverk_link_ms_per_wait{generation=\"9\",worker=\"abc\",path=\"relay\"} 41.500",
            "hyverk_link_rtt_ms{generation=\"9\",worker=\"abc\",path=\"relay\"} 30",
        ] {
            assert!(text.lines().any(|l| l == line), "missing {line:?} in\n{text}");
        }
        assert!(text.lines().any(|l| l.starts_with("hyverk_rejections_total{reason=\"pool_busy\"} ")));
    }

    #[test]
    fn a_token_closes_the_endpoint() {
        let mut h = axum::http::HeaderMap::new();
        assert!(allowed(None, &h), "no token set: open");
        assert!(!allowed(Some("t0k"), &h));
        h.insert(axum::http::header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert!(!allowed(Some("t0k"), &h), "negative control");
        h.insert(axum::http::header::AUTHORIZATION, "Bearer t0k".parse().unwrap());
        assert!(allowed(Some("t0k"), &h));
    }
}

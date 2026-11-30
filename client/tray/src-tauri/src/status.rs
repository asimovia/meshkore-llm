//! Turn the node's `GET /status` into the two status lines of the menu.

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct View {
    pub this_machine: String,
    pub pool: String,
    pub lending: bool,
    pub pause_on_battery: bool,
    pub pause_on_low_power: bool,
    pub share_pct: Option<u8>,
}

/// The store builds (POOL50) describe the feature as collaborating on large
/// models, never as lending or sharing the machine.
const STORE: bool = cfg!(feature = "store");

fn gb(bytes: u64) -> String {
    format!("{:.0} GB", bytes as f64 / 1e9)
}

pub fn summarize(s: Option<&Value>) -> View {
    let Some(s) = s else {
        return View {
            this_machine: "Starting the node".into(),
            pool: "Pool: connecting".into(),
            lending: false,
            pause_on_battery: true,
            pause_on_low_power: false,
            share_pct: None,
        };
    };
    let lending = s["lending"].as_bool().unwrap_or(false);
    let budget = s["budget_bytes"].as_u64().unwrap_or(0);
    let engine = &s["engine"]["state"];
    // Nodes before POOL25 send no such field; their default was no pause.
    let pause_on_battery = s["pause_on_battery"].as_bool().unwrap_or(false);
    // Nodes before 0.1.5 paused in Low Power Mode with the battery flag.
    let pause_on_low_power = s["pause_on_low_power"].as_bool().unwrap_or(pause_on_battery);
    let this_machine = if !lending {
        if STORE { "Off" } else { "Not lending" }.to_string()
    } else if s["paused"].as_str() == Some("on_battery") {
        "Paused: on battery".to_string()
    } else if s["paused"].as_str() == Some("low_power") {
        "Paused: Low Power Mode".to_string()
    } else if s["paused"].as_str() == Some("memory_pressure") {
        // POOL31: the node stepped back so the owner's machine stays usable.
        "Paused: protecting this machine's memory".to_string()
    } else {
        match engine["state"].as_str() {
            Some("downloading") => {
                let done = engine["done_bytes"].as_u64().unwrap_or(0);
                let total = engine["total_bytes"].as_u64().unwrap_or(0).max(1);
                format!("Downloading the model, {}%", done * 100 / total)
            }
            Some("starting") => "Loading the model".into(),
            Some("ready") if STORE => format!("Collaborating, using {}", gb(budget)),
            Some("ready") => format!("Lending {}", gb(budget)),
            Some("failed") => "Engine failed, see the node log".into(),
            _ if STORE => format!("Ready with {}, waiting for other machines", gb(budget)),
            _ => format!("Offering {}, waiting for the pool", gb(budget)),
        }
    };

    let p = &s["pool"];
    let model = p["model_name"].as_str().or(p["model_id"].as_str());
    let nodes = p["nodes_lending"].as_u64().unwrap_or(0);
    let pool = match (p["state"].as_str(), model) {
        (Some("serving"), Some(m)) => format!("Pool: {m} on {nodes} node{}", if nodes == 1 { "" } else { "s" }),
        (Some("forming"), _) => "Pool: loading a model".into(),
        (Some(_), _) if p["waiting"].is_object() => {
            let w = &p["waiting"];
            format!(
                "Pool: waiting for machines, {} of {} {}",
                gb(w["lent_bytes"].as_u64().unwrap_or(0)),
                gb(w["footprint_bytes"].as_u64().unwrap_or(0)),
                if STORE { "ready" } else { "lent" }
            )
        }
        (Some(_), _) => format!("Pool: idle, {} {}", gb(p["lent_bytes"].as_u64().unwrap_or(0)), if STORE { "ready" } else { "offered" }),
        (None, _) => "Pool: hub unreachable".into(),
    };

    let share_pct = s["memory_fraction"].as_f64().map(|f| (f * 100.0).round() as u8);
    View { this_machine, pool, lending, pause_on_battery, pause_on_low_power, share_pct }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_node_yet() {
        let v = summarize(None);
        assert_eq!(v.this_machine, "Starting the node");
        assert!(!v.lending);
    }

    #[test]
    fn lending_and_serving() {
        let s = json!({
            "lending": true, "memory_fraction": 0.75, "budget_bytes": 18_000_000_000u64,
            "engine": { "state": { "state": "ready" } },
            "pool": { "state": "serving", "model_name": "Qwen3.6 35B", "nodes_lending": 2, "lent_bytes": 40_000_000_000u64 },
        });
        let v = summarize(Some(&s));
        let want = if STORE { "Collaborating, using 18 GB" } else { "Lending 18 GB" };
        assert_eq!(v.this_machine, want);
        assert_eq!(v.pool, "Pool: Qwen3.6 35B on 2 nodes");
        assert_eq!(v.share_pct, Some(75));
    }

    #[test]
    fn downloading_and_hub_down() {
        let s = json!({
            "lending": true, "memory_fraction": 0.5, "budget_bytes": 1,
            "engine": { "state": { "state": "downloading", "done_bytes": 25, "total_bytes": 100 } },
            "pool": null,
        });
        let v = summarize(Some(&s));
        assert_eq!(v.this_machine, "Downloading the model, 25%");
        assert_eq!(v.pool, "Pool: hub unreachable");
    }

    #[test]
    fn not_lending() {
        let waiting = json!({ "lending": true, "memory_fraction": 0.9, "pool": { "state": "idle", "lent_bytes": 24_000_000_000u64,
            "waiting": { "model_id": "m", "model_name": "M", "footprint_bytes": 43_000_000_000u64, "min_members": 2,
                         "lent_bytes": 24_000_000_000u64, "nodes_lending": 1 } } });
        let want = if STORE { "Pool: waiting for machines, 24 GB of 43 GB ready" } else { "Pool: waiting for machines, 24 GB of 43 GB lent" };
        assert_eq!(summarize(Some(&waiting)).pool, want);
        let s = json!({ "lending": false, "memory_fraction": 0.25, "pool": { "state": "idle", "lent_bytes": 0 } });
        let v = summarize(Some(&s));
        let want = if STORE { ("Off", "Pool: idle, 0 GB ready") } else { ("Not lending", "Pool: idle, 0 GB offered") };
        assert_eq!((v.this_machine.as_str(), v.pool.as_str()), want);
    }

    #[test]
    fn paused_by_memory_pressure() {
        let s = json!({ "lending": true, "paused": "memory_pressure", "memory_pressure": true, "pool": null });
        let v = summarize(Some(&s));
        assert_eq!(v.this_machine, "Paused: protecting this machine's memory");
        assert!(v.lending, "the owner's choice stays checked");
        // Negative control: no pause, the engine state shows.
        let fine = json!({ "lending": true, "engine": { "state": { "state": "ready" } }, "budget_bytes": 1, "pool": null });
        assert!(!summarize(Some(&fine)).this_machine.starts_with("Paused"));
    }

    #[test]
    fn paused_by_power() {
        let s = json!({
            "lending": true, "memory_fraction": 0.5, "budget_bytes": 1,
            "pause_on_battery": true, "paused": "on_battery",
            "engine": { "state": null },
            "pool": { "state": "idle", "lent_bytes": 0 },
        });
        let v = summarize(Some(&s));
        assert_eq!(v.this_machine, "Paused: on battery");
        assert!(v.lending && v.pause_on_battery, "the owner's choices stay checked");
        let low = json!({ "lending": true, "pause_on_battery": true, "paused": "low_power", "pool": null });
        assert_eq!(summarize(Some(&low)).this_machine, "Paused: Low Power Mode");
        assert!(summarize(Some(&low)).pause_on_low_power, "an older node paused with the battery flag");
        let opted_out = json!({ "lending": true, "pause_on_battery": true, "pause_on_low_power": false, "pool": null });
        assert!(!summarize(Some(&opted_out)).pause_on_low_power);
    }
}

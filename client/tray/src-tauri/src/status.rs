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
    /// Something the owner should know or fix, shown on the menu's first
    /// line; a `Problem` also turns the icon red (POOL58).
    pub alert: Option<Alert>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub level: Level,
    pub kind: AlertKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    /// The menu line and a red icon: the machine cannot take part.
    Problem,
}

/// What clicking the alert line does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlertKind {
    Disk,
    Log,
    Network,
    /// Put the app's node in place of another one.
    #[cfg(not(feature = "store"))]
    Foreign,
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
            alert: None,
        };
    };
    let lending = s["lending"].as_bool().unwrap_or(false);
    let budget = s["budget_bytes"].as_u64().unwrap_or(0);
    let engine = &s["engine"]["state"];
    // Nodes before POOL25 send no such field; their default was no pause.
    let pause_on_battery = s["pause_on_battery"].as_bool().unwrap_or(false);
    // Nodes before 0.1.5 paused in Low Power Mode with the battery flag.
    let pause_on_low_power = s["pause_on_low_power"].as_bool().unwrap_or(pause_on_battery);
    let this_machine = if disconnected(s) {
        "Disconnected from the pool, retrying".into()
    } else if !lending {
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
            Some("ready") => format!("Lending {} to the pool", gb(budget)),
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
    let alert = alert_of(s, lending);
    View { this_machine, pool, lending, pause_on_battery, pause_on_low_power, share_pct, alert }
}

/// The most important thing the owner should act on, if any. Order: what
/// stops the machine taking part first, the owner's own choice last.
fn alert_of(s: &Value, lending: bool) -> Option<Alert> {
    let problem = |kind, text: String| Some(Alert { level: Level::Problem, kind, text });
    if s["engine"]["state"]["state"].as_str() == Some("failed") {
        return problem(AlertKind::Log, "⚠ The engine failed. Click to open the node log".into());
    }
    let d = &s["disk_short"];
    if d.is_object() && !d["over_link"].as_bool().unwrap_or(false) {
        let needs = d["needs_free_bytes"].as_u64().unwrap_or(0);
        let free = d["free_bytes"].as_u64().unwrap_or(0);
        let volume = d["volume"].as_str().filter(|v| !v.is_empty()).unwrap_or("this disk");
        return problem(
            AlertKind::Disk,
            format!("⚠ Not enough disk for the model: free {} more on {volume}", gb(needs.saturating_sub(free).max(1_000_000_000))),
        );
    }
    if let Some(text) = cap_too_small(s) {
        return problem(AlertKind::Disk, text);
    }
    if disconnected(s) {
        return problem(AlertKind::Log, "⚠ No active pool connection. Click to open the node log".into());
    }
    if lending && s["pool"].is_null() {
        return problem(AlertKind::Network, "⚠ Cannot reach the pool. Check the internet connection".into());
    }
    // Off is the owner's choice: the header says "Off" and the switch
    // "Turn On"; no alert.
    let _ = lending;
    None
}

pub fn disconnected(s: &Value) -> bool {
    s["lending"] == true && !s["paused"].is_string() && s["engine"]["connected"] == false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reachable_public_status_does_not_imply_a_session() {
        let mut s = json!({"lending":true,"pool":{"state":"serving"},"engine":{"connected":false}});
        let v = summarize(Some(&s));
        assert!(v.this_machine.contains("Disconnected"));
        assert_eq!(v.alert.unwrap().level, Level::Problem);
        s["engine"]["connected"] = json!(true);
        assert!(summarize(Some(&s)).alert.is_none());
    }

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
        let want = if STORE { "Collaborating, using 18 GB" } else { "Lending 18 GB to the pool" };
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

    /// POOL58: each problem has its alert, and a healthy node has none.
    #[test]
    fn alerts() {
        let healthy = json!({ "lending": true, "engine": { "state": { "state": "ready" } }, "budget_bytes": 1, "pool": { "state": "serving" } });
        assert_eq!(summarize(Some(&healthy)).alert, None, "negative control");
        let disk = json!({ "lending": true, "pool": { "state": "idle" },
            "disk_short": { "needs_free_bytes": 87_000_000_000u64, "free_bytes": 29_000_000_000u64, "volume": "C:" } });
        let a = summarize(Some(&disk)).alert.expect("disk alert");
        assert_eq!((a.level, a.kind), (Level::Problem, AlertKind::Disk));
        assert_eq!(a.text, "⚠ Not enough disk for the model: free 58 GB more on C:");
        let over_link = json!({ "lending": true, "pool": { "state": "serving" },
            "disk_short": { "needs_free_bytes": 1, "volume": "C:", "over_link": true } });
        assert_eq!(summarize(Some(&over_link)).alert, None, "serving over the link is not a fault");
        let off = json!({ "lending": false, "pool": { "state": "idle" } });
        assert_eq!(summarize(Some(&off)).alert, None, "off is a choice, not an alert");
        let failed = json!({ "lending": true, "engine": { "state": { "state": "failed" } }, "pool": null });
        assert_eq!(summarize(Some(&failed)).alert.unwrap().kind, AlertKind::Log, "a failed engine comes first");
        let offline = json!({ "lending": true, "pool": null });
        assert_eq!(summarize(Some(&offline)).alert.unwrap().kind, AlertKind::Network);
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

/// The menu's two balance lines from the node's `GET /balance` (the hub's
/// public statement of this machine, pool-trust-and-balance A3):
/// The owner's disk cap holds no model of the catalog and none is on disk
/// already: the node downloads nothing (POOL69).
fn cap_too_small(s: &Value) -> Option<String> {
    let d = &s["disk"];
    let cap = d["limit_bytes"].as_u64()?;
    let smallest = d["needs"].as_array()?.iter().filter_map(|n| n["bytes"].as_u64()).min()?;
    let has_one = d["models"].as_array().is_some_and(|ms| {
        ms.iter().any(|m| !m["partial"].as_bool().unwrap_or(true) && d["needs"].as_array().is_some_and(|ns| ns.iter().any(|n| n["id"] == m["id"])))
    });
    (cap < smallest && !has_one).then(|| format!("⚠ Disk for models ({}) is below the smallest model ({}): raise it", gb(cap), gb(smallest)))
}

/// One line per catalog model: what it takes and whether the cap holds it.
pub fn need_lines(s: &Value) -> Vec<String> {
    let d = &s["disk"];
    let cap = d["limit_bytes"].as_u64();
    d["needs"]
        .as_array()
        .map(|ns| {
            ns.iter()
                .filter_map(|n| {
                    let b = n["bytes"].as_u64()?;
                    let fits = cap.is_none_or(|c| b <= c);
                    Some(format!("{} {}: {}", if fits { "✓" } else { "✗" }, n["name"].as_str().unwrap_or("model"), gb(b)))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Labels of the disk steps: "5% · 46 GB" of the whole disk.
pub fn disk_step_label(pct: u8, total: Option<u64>) -> String {
    match (pct, total) {
        (0, _) => "No share set (system margin only)".into(),
        (p, Some(t)) => format!("{p}% · {}", gb(t / 100 * u64::from(p))),
        (p, None) => format!("{p}%"),
    }
}

/// "Free now: 45 GB · the system keeps 100 GB".
pub fn disk_free_line(s: &Value) -> Option<String> {
    let d = &s["disk"];
    let free = d["free_bytes"].as_u64()?;
    let margin = d["margin_bytes"].as_u64().map(|m| format!(" · the system keeps {}", gb(m))).unwrap_or_default();
    Some(format!("Free now: {}{margin}", gb(free)))
}

/// "Disk: 84 GB in models, 45 GB free" from the node's `/status`
/// (POOL69), with the owner's cap when set.
pub fn disk_line(s: &Value) -> Option<String> {
    let d = &s["disk"];
    let models: u64 = d["models"].as_array()?.iter().filter_map(|m| m["bytes"].as_u64()).sum();
    let gb = |b: u64| if b < 10_000_000_000 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} GB", b / 1_000_000_000) };
    let mut line = format!("Disk: {} in models", gb(models));
    if let Some(l) = d["limit_bytes"].as_u64() {
        line.push_str(&format!(" of {}", gb(l)));
    }
    if let Some(f) = d["free_bytes"].as_u64() {
        line.push_str(&format!(", {} free", gb(f)));
    }
    Some(line)
}

/// "Balance: 12,345 credits" and "Earned today: 678". `None` when the
/// answer is not a statement (hub unreachable, machine not known yet).
pub fn balance_lines(v: &Value) -> Option<(String, String)> {
    let balance = v["credits"]["balance"].as_i64()?;
    let today = v["totals"]["earned_today"].as_u64().unwrap_or(0);
    Some((format!("Balance: {} credits", thousands(balance)), format!("Earned today: {}", thousands(today as i64))))
}

fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

#[cfg(test)]
mod balance_tests {
    use super::*;

    #[test]
    fn a_cap_below_every_model_is_a_red_alert() {
        let needs = serde_json::json!([{"id": "big", "name": "Qwen 125B", "bytes": 84_000_000_000u64}, {"id": "mid", "name": "Qwen 35B", "bytes": 29_000_000_000u64}]);
        let low = serde_json::json!({"lending": true, "pool": {"state": "idle"}, "disk": {"limit_bytes": 20_000_000_000u64, "needs": needs, "models": []}});
        let a = summarize(Some(&low)).alert.expect("red");
        assert_eq!((a.level, a.kind), (Level::Problem, AlertKind::Disk));
        assert_eq!(a.text, "⚠ Disk for models (20 GB) is below the smallest model (29 GB): raise it");
        // Negative controls: a model already on disk, or a cap that holds one.
        let has = serde_json::json!({"lending": true, "pool": {"state": "serving"}, "disk": {"limit_bytes": 20_000_000_000u64, "needs": needs, "models": [{"id": "big", "partial": false}]}});
        assert_eq!(summarize(Some(&has)).alert, None);
        let ok = serde_json::json!({"lending": true, "pool": {"state": "idle"}, "disk": {"limit_bytes": 30_000_000_000u64, "needs": needs, "models": []}});
        assert_eq!(summarize(Some(&ok)).alert, None);
        assert_eq!(need_lines(&ok), vec!["✗ Qwen 125B: 84 GB".to_string(), "✓ Qwen 35B: 29 GB".to_string()]);
        assert_eq!(disk_step_label(5, Some(1_000_000_000_000)), "5% · 50 GB");
    }

    #[test]
    fn disk_line_reads_the_status() {
        let s = serde_json::json!({"disk": {"free_bytes": 45_300_000_000u64, "limit_bytes": null,
            "models": [{"bytes": 83_600_000_000u64}, {"bytes": 1_200_000_000u64}]}});
        assert_eq!(disk_line(&s).as_deref(), Some("Disk: 84 GB in models, 45 GB free"));
        let s = serde_json::json!({"disk": {"limit_bytes": 200_000_000_000u64, "models": [{"bytes": 2_500_000_000u64}]}});
        assert_eq!(disk_line(&s).as_deref(), Some("Disk: 2.5 GB in models of 200 GB"));
        assert_eq!(disk_line(&serde_json::json!({})), None, "no disk report: no line");
    }

    #[test]
    fn balance_lines_read_the_statement() {
        let v = serde_json::json!({"credits": {"balance": 1234567}, "totals": {"earned_today": 980}});
        assert_eq!(balance_lines(&v), Some(("Balance: 1,234,567 credits".into(), "Earned today: 980".into())));
        let neg = serde_json::json!({"credits": {"balance": -50}, "totals": {}});
        assert_eq!(balance_lines(&neg).unwrap().0, "Balance: -50 credits");
        // Negative control: an error from the hub is not a balance.
        assert_eq!(balance_lines(&serde_json::json!({"error": "unknown id"})), None);
    }
}

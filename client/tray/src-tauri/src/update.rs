//! Signed self-update (POOL32, unattended since POOL43).
//!
//! The app reads `https://data.meshkore.com/downloads/updates/<target>-<arch>.json`,
//! and installs a newer build only when its archive carries a valid
//! signature from our updater key (the public half is in `tauri.conf.json`);
//! an unsigned, tampered or older build is refused by the plugin, which
//! checks the signature on download and again on install.
//!
//! Nobody has to touch the machine: the app checks every ten minutes (with
//! a random delay, so machines do not ask together). A newer build is
//! downloaded and verified, then the app asks its node for its turn
//! (`POST /control/update-turn`): the hub lets one machine of a copy go at
//! a time and never while the copy has requests in flight, and the node's
//! own head drains first. Manual checks follow the same rule. The node
//! retains the outage clock across HTTP retries and reports progress to
//! the local status page.

use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};
use tauri_plugin_shell::ShellExt;
use std::sync::atomic::Ordering;
use tauri_plugin_updater::UpdaterExt;

const FIRST_CHECK: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(10 * 60);
const MAX_JITTER_SECS: u64 = 4 * 60;
/// Retry a long wait without losing the outage clock held by the node.
const TURN_TIMEOUT: Duration = Duration::from_secs(40 * 60);
/// Without a node to ask (it is not running, or too old to know the
/// endpoint), wait up to this long, different on each machine.
const OWN_STAGGER_SECS: u64 = 20 * 60;

/// A different delay per machine and per call, without a random crate.
fn jitter(max_secs: u64) -> Duration {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let pid = std::process::id() as u64;
    Duration::from_secs((nanos ^ pid.wrapping_mul(2_654_435_761)) % max_secs.max(1))
}

fn node_http(timeout: Duration) -> Option<reqwest::Client> {
    reqwest::Client::builder().no_proxy().timeout(timeout).build().ok()
}

/// Tell the node what this check found (best effort).
async fn report(latest: Option<&str>, state: &str) {
    if crate::get_status().await.is_some_and(|s| s["update"]["enabled"] == true) {
        return;
    }
    let Some(c) = node_http(Duration::from_secs(5)) else { return };
    let _ = c
        .post(format!("{}/control/update-report", crate::API))
        .json(&json!({ "latest": latest, "state": state }))
        .send()
        .await;
}

/// Wait until the node says this machine may restart: its turn from the
/// hub (POOL75, I3). The app never restarts for an update without it, also
/// when the owner pressed "Check for updates": a node that answers keeps
/// it waiting, asking again. Only a node that cannot be reached at all
/// lets the app go, after its own stagger: then this machine serves
/// nothing and there is nothing to protect.
async fn wait_for_turn(app: &AppHandle, version: &str) {
    loop {
        let asked = match node_http(TURN_TIMEOUT) {
            Some(c) => c
                .post(format!("{}/control/update-turn", crate::API))
                .json(&json!({ "version": version }))
                .send()
                .await
                .map(|r| r.status().is_success()),
            None => Ok(false),
        };
        match asked {
            Ok(true) => {
                crate::note(app, &format!("Update {version}: the node gave this machine its turn"));
                return;
            }
            Ok(false) => {
                // The node answered but holds the turn (or timed out waiting
                // for the hub): ask again.
                crate::note(app, &format!("Update {version}: waiting for its turn"));
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Err(e) if e.is_connect() => {
                let wait = jitter(OWN_STAGGER_SECS);
                crate::note(app, &format!("Update {version}: the node is not running; restarting in {}s", wait.as_secs()));
                tokio::time::sleep(wait).await;
                return;
            }
            Err(e) => {
                crate::note(app, &format!("Update {version}: no answer from the node ({e}); asking again"));
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}

pub(crate) fn version(v: &str) -> Option<[u64; 3]> {
    let mut parts = v.split('.');
    let numbers = [parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?];
    parts.next().is_none().then_some(numbers)
}

/// The node bundled in this app is `target`: never stop a running node
/// unless its replacement is actually here.
async fn bundled_node_is(app: &AppHandle, target: &str) -> Result<(), String> {
    let probe = app.shell().sidecar("hyverk-node").map_err(|e| e.to_string())?
        .args(["version"]).output().await.map_err(|e| e.to_string())?;
    if !probe.status.success() || String::from_utf8_lossy(&probe.stdout).trim() != target {
        return Err("bundled node version mismatch".into());
    }
    Ok(())
}

// An installer can replace the tray while its old node still
// owns the loopback port. An app update alone does not update that process.
fn stale_desktop_node(status: &serde_json::Value, target: &str) -> bool {
    let update = &status["update"];
    let Some(running) = status["version"].as_str() else { return false };
    update["mode"] == "app" && update["enabled"] == false && update["running"] == running
        && status["node_id"].as_str().is_some_and(|id| !id.is_empty())
        && matches!((version(running), version(target)), (Some(old), Some(new)) if old < new)
}

fn same_restart(status: &serde_json::Value, before: &serde_json::Value, target: &str) -> bool {
    stale_desktop_node(status, target)
        && status["node_id"] == before["node_id"]
        && status["version"] == before["version"]
        && status["update"]["state"] == "restarting"
        && status["update"]["latest"] == target
}

fn desktop_state(status: &serde_json::Value, target: &str) -> &'static str {
    if status["version"].as_str().and_then(|v| v.split('+').next()) == Some(target) {
        "up_to_date"
    } else {
        "node_update_pending"
    }
}

static CHECK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn recover_desktop_node(app: &AppHandle, target: &str) -> Result<(), String> {
    let Some(before) = crate::get_status().await else { return Ok(()) };
    if !stale_desktop_node(&before, target) { return Ok(()) }
    bundled_node_is(app, target).await?;
    wait_for_turn(app, target).await;
    let Some(current) = crate::get_status().await else { return Ok(()) };
    if !same_restart(&current, &before, target) {
        return Err("node changed while waiting for restart".into());
    }
    if !crate::post("/control/shutdown", json!({})).await {
        return Err("previous node did not accept shutdown".into());
    }
    // The existing supervisor launches the bundled node after three missed polls.
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if crate::get_status().await.is_some_and(|s| s["version"] == target && s["node_id"] == before["node_id"]) {
            return Ok(());
        }
    }
    Err("updated node did not rejoin the local API".into())
}

/// Automatic takeovers this run of the app may try. A supervisor that keeps
/// winning the node's place must not cost the pool a reload every check;
/// the menu's alert stays, and a click on it tries again.
const TAKEOVERS: u32 = 2;
static TRIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Put this app's node in place of a source build that holds this
/// machine's identity (`foreign::Foreign::Replaceable`): with the pool's
/// permission, same identity, same settings. Without it the app reported
/// its own version for a node it did not run, and neither got updated.
/// `asked`: the owner clicked the alert.
pub async fn take_over(app: &AppHandle, asked: bool) {
    // The background check may be waiting for a turn for this very reason.
    let Ok(_check) = CHECK.try_lock() else { return };
    take_over_locked(app, asked).await;
}

async fn take_over_locked(app: &AppHandle, asked: bool) {
    let Some(before) = crate::get_status().await else { return };
    match crate::foreign::of(app, &before) {
        Some(crate::foreign::Foreign::Replaceable { newer }) if asked || !newer => {}
        _ => return,
    }
    if !asked && TRIED.fetch_add(1, Ordering::SeqCst) >= TAKEOVERS {
        return;
    }
    let other = format!("{} (v{})", before["exe"].as_str().unwrap_or("a source build"), before["version"].as_str().unwrap_or("?"));
    let target = app.package_info().version.to_string();
    crate::note(app, &format!("Another node holds this machine: {other}. Taking over with the app's node {target}"));
    match replace_node(app, &before, &target).await {
        Ok(()) => crate::note(app, &format!("The app's node {target} runs in place of {other}. What started that node may try again: it will refuse to start while this one runs")),
        Err(e) => crate::note(app, &format!("Could not take over from {other}: {e}")),
    }
}

async fn replace_node(app: &AppHandle, before: &serde_json::Value, target: &str) -> Result<(), String> {
    bundled_node_is(app, target).await?;
    wait_for_turn(app, target).await;
    let Some(now) = crate::get_status().await else { return Ok(()) };
    if now["node_id"] != before["node_id"] || now["version"] != before["version"] || crate::foreign::of(app, &now).is_none() {
        return Err("the node changed while waiting for its turn".into());
    }
    // Ours first, waiting for the lock on the identity: it takes it the
    // moment the other lets go, before a supervisor starts that one again.
    crate::spawn_node_waiting(app);
    tokio::time::sleep(Duration::from_secs(1)).await;
    if !crate::post("/control/shutdown", json!({})).await {
        return Err("it did not accept the shutdown".into());
    }
    for _ in 0..90 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(s) = crate::get_status().await else { continue };
        if s["version"] == target && crate::foreign::of(app, &s).is_none() {
            if s["node_id"] != before["node_id"] {
                return Err("the app's node has another identity".into());
            }
            // A wallet given on the other node's command line is not in the
            // shared settings.
            if let Some(w) = before["wallet"].as_str().filter(|w| s["wallet"].as_str() != Some(*w)) {
                crate::post("/control/wallet", json!({ "wallet": w })).await;
            }
            return Ok(());
        }
    }
    Err("the app's node did not come up in its place".into())
}

/// Manual and unattended updates share the same restart lease.
pub async fn check_and_install(app: &AppHandle, unattended: bool) -> Result<Option<String>, String> {
    // A manual check and the background timer must not stage two restarts.
    let Ok(_check) = CHECK.try_lock() else { return Ok(None) };
    // Older nodes may accept desktop reports even while running their
    // own updater. Never replace their status with the tray's version.
    let independent = crate::get_status().await.is_some_and(|s| s["update"]["enabled"] == true);
    if independent && !unattended && !crate::post("/control/update", json!({})).await {
        crate::note(app, "The node did not accept a manual update check");
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = match updater.check().await {
        Ok(u) => u,
        Err(e) => {
            report(None, &format!("error: {e}")).await;
            return Err(e.to_string());
        }
    };
    let Some(update) = update else {
        let current = app.package_info().version.to_string();
        if independent { return Ok(None); }
        if let Err(e) = recover_desktop_node(app, &current).await {
            report(Some(&current), &format!("error: {e}")).await;
            return Err(e);
        }
        if let Some(s) = crate::get_status().await {
            if s["update"]["enabled"] != true {
                let state = desktop_state(&s, &current);
                report(Some(&current), state).await;
            }
        }
        return Ok(None);
    };
    let version = update.version.clone();
    crate::note(app, &format!("Update {version} found; downloading and checking its signature"));
    report(Some(&version), "downloading").await;
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(b) => b,
        Err(e) => {
            report(Some(&version), &format!("error: {e}")).await;
            return Err(e.to_string());
        }
    };
    // Unattended or pressed by the owner, the restart waits for this
    // machine's turn (POOL75, I3).
    report(Some(&version), "waiting_for_turn").await;
    wait_for_turn(app, &version).await;
    // On Windows install can exit the tray without returning. Drain the
    // owned sidecar after the lease and before handing off to the installer.
    let stop_first = cfg!(windows) && app.state::<crate::Node>().owned.load(Ordering::SeqCst);
    if stop_first {
        crate::stop_node(app).await;
    }
    // `install` checks the signature again before it touches the app.
    if let Err(e) = update.install(&bytes) {
        if stop_first {
            app.state::<crate::Node>().quitting.store(false, Ordering::SeqCst);
            // The supervisor restarts the previous node if installation failed.
        }
        report(Some(&version), &format!("error: {e}")).await;
        return Err(e.to_string());
    }
    crate::note(app, &format!("Update {version} installed; stopping the node and restarting"));
    crate::stop_node(app).await;
    app.restart();
}

/// Background checks for the life of the app.
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        {
            let _guard = CHECK.lock().await;
            // A node already up when the app starts answers at once; one a
            // supervisor starts later is caught by the loop below.
            take_over_locked(&app, false).await;
            let target = app.package_info().version.to_string();
            if let Err(e) = recover_desktop_node(&app, &target).await {
                report(Some(&target), &format!("error: {e}")).await;
            }
        }
        tokio::time::sleep(FIRST_CHECK + jitter(MAX_JITTER_SECS)).await;
        loop {
            take_over(&app, false).await;
            match check_and_install(&app, true).await {
                Ok(None) => {}
                Ok(Some(v)) => crate::note(&app, &format!("Update {v} not installed")),
                Err(e) => crate::note(&app, &format!("Update check failed: {e}")),
            }
            tokio::time::sleep(EVERY + jitter(MAX_JITTER_SECS)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_needs_an_older_app_node_and_its_own_turn() {
        let status = json!({"node_id":"test", "version":"0.1.43",
            "update":{"mode":"app","enabled":false,"running":"0.1.43","latest":"0.1.45","state":"restarting"}});
        assert!(same_restart(&status, &status, "0.1.45"));
        assert!(stale_desktop_node(&status, "0.1.63"));
        for target in ["0.1.43", "0.1.9", "invalid"] {
            assert!(!stale_desktop_node(&status, target));
        }
        for (field, value) in [("mode", json!("source")), ("mode", json!("headless")),
            ("enabled", json!(true)), ("state", json!("waiting_for_turn")), ("latest", json!("0.1.44"))] {
            let mut other = status.clone();
            other["update"][field] = value;
            assert!(!same_restart(&other, &status, "0.1.45"));
        }
        let mut other = status.clone();
        other["node_id"] = json!("other");
        assert!(!same_restart(&other, &status, "0.1.45"));
    }

    #[test]
    fn the_running_node_must_match_before_reporting_success() {
        for running in ["0.1.25", "0.1.45", "unknown", ""] {
            assert_eq!(desktop_state(&json!({"version":running}), "0.1.46"), "node_update_pending");
        }
        assert_eq!(desktop_state(&json!({"version":"0.1.46+build"}), "0.1.46"), "up_to_date");
    }

    #[test]
    fn jitter_stays_within_its_bound() {
        for _ in 0..100 {
            assert!(jitter(MAX_JITTER_SECS) < Duration::from_secs(MAX_JITTER_SECS));
            assert!(jitter(OWN_STAGGER_SECS) < Duration::from_secs(OWN_STAGGER_SECS));
        }
        // Checks every 10-14 min (POOL43).
        assert!(EVERY + Duration::from_secs(MAX_JITTER_SECS) <= Duration::from_secs(14 * 60));
    }
}

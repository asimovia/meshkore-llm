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
//! own head drains first; both give up waiting after about 30 minutes.
//! Only then does the app stop the node and restart into the new build.
//! Each check is reported to the node (`POST /control/update-report`) for
//! `/status` and the hub's monitor.
//!
//! "Check for updates" in the menu installs at once: the owner chose the
//! moment.

use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

const FIRST_CHECK: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(10 * 60);
const MAX_JITTER_SECS: u64 = 4 * 60;
/// The node answers the turn request within ~30 min (lease and drain);
/// past this the app goes on its own stagger.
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
async fn wait_for_turn(version: &str) {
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
                eprintln!("Update {version}: the node gave this machine its turn");
                return;
            }
            Ok(false) => {
                // The node answered but holds the turn (or timed out waiting
                // for the hub): ask again.
                eprintln!("Update {version}: waiting for its turn");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Err(e) if e.is_connect() => {
                let wait = jitter(OWN_STAGGER_SECS);
                eprintln!("Update {version}: the node is not running; restarting in {}s", wait.as_secs());
                tokio::time::sleep(wait).await;
                return;
            }
            Err(e) => {
                eprintln!("Update {version}: no answer from the node ({e}); asking again");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}

/// Install a newer signed build if there is one. `unattended`: wait for this
/// machine's turn first. Returns `Ok(None)` when this build is current; it
/// does not return when it installs (the app restarts).
pub async fn check_and_install(app: &AppHandle, unattended: bool) -> Result<Option<String>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = match updater.check().await {
        Ok(u) => u,
        Err(e) => {
            report(None, &format!("error: {e}")).await;
            return Err(e.to_string());
        }
    };
    let Some(update) = update else {
        report(Some(&app.package_info().version.to_string()), "up_to_date").await;
        return Ok(None);
    };
    let version = update.version.clone();
    eprintln!("Update {version} found; downloading and checking its signature");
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
    let _ = unattended;
    report(Some(&version), "waiting_for_turn").await;
    wait_for_turn(&version).await;
    // `install` checks the signature again before it touches the app.
    if let Err(e) = update.install(&bytes) {
        report(Some(&version), &format!("error: {e}")).await;
        return Err(e.to_string());
    }
    eprintln!("Update {version} installed; stopping the node and restarting");
    crate::stop_node(app).await;
    app.restart();
}

/// Background checks for the life of the app.
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK + jitter(MAX_JITTER_SECS)).await;
        loop {
            match check_and_install(&app, true).await {
                Ok(None) => {}
                Ok(Some(v)) => eprintln!("Update {v} not installed"),
                Err(e) => eprintln!("Update check failed: {e}"),
            }
            tokio::time::sleep(EVERY + jitter(MAX_JITTER_SECS)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_within_its_bound() {
        for _ in 0..100 {
            assert!(jitter(MAX_JITTER_SECS) < Duration::from_secs(MAX_JITTER_SECS));
            assert!(jitter(OWN_STAGGER_SECS) < Duration::from_secs(OWN_STAGGER_SECS));
        }
        // Checks every 10-14 min, as the operator asked (POOL43).
        assert!(EVERY + Duration::from_secs(MAX_JITTER_SECS) <= Duration::from_secs(14 * 60));
    }
}

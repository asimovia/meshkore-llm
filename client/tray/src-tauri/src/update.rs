//! Signed self-update (POOL32).
//!
//! The app reads `https://data.meshkore.com/downloads/updates/<target>-<arch>.json`,
//! and installs a newer build only when its archive carries a valid
//! signature from our updater key (the public half is in `tauri.conf.json`);
//! an unsigned, tampered or older build is refused by the plugin. Then it
//! stops the node cleanly and restarts into the new build.
//!
//! Checks run a few minutes after start and every six hours, each with a
//! random delay, so machines of one cluster do not restart at the same
//! moment and leave the pool without a copy.

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

const FIRST_CHECK: Duration = Duration::from_secs(3 * 60);
const EVERY: Duration = Duration::from_secs(6 * 3600);
const MAX_JITTER_SECS: u64 = 30 * 60;

/// A different delay per machine and per check, without a random crate.
fn jitter() -> Duration {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let pid = std::process::id() as u64;
    Duration::from_secs((nanos ^ pid.wrapping_mul(2_654_435_761)) % MAX_JITTER_SECS)
}

/// Install a newer signed build if there is one. Returns the version found
/// (it does not return when it installs: the app restarts), `Ok(None)` when
/// this build is current.
pub async fn check_and_install(app: &AppHandle) -> Result<Option<String>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let version = update.version.clone();
    eprintln!("Update {version} found; downloading and checking its signature");
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    eprintln!("Update {version} installed; stopping the node and restarting");
    crate::stop_node(app).await;
    app.restart();
}

/// Background checks for the life of the app.
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK + jitter() / 6).await;
        loop {
            match check_and_install(&app).await {
                Ok(None) => {}
                Ok(Some(v)) => eprintln!("Update {v} not installed"),
                Err(e) => eprintln!("Update check failed: {e}"),
            }
            tokio::time::sleep(EVERY + jitter()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_within_half_an_hour() {
        for _ in 0..100 {
            assert!(jitter() < Duration::from_secs(MAX_JITTER_SECS));
        }
    }
}

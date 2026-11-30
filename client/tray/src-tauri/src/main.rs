//! MeshKore LLM menu bar (macOS) and system tray (Windows) app.
//!
//! It owns one `hyverk-node pool` process, bundled as a sidecar, and talks
//! to it only through the node's loopback API on 127.0.0.1:17080. When a
//! node is already answering there (started by hand or by a service), the
//! app drives that one and leaves it running on quit.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod status;
#[cfg(not(feature = "store"))]
mod takeover;
#[cfg(not(feature = "store"))]
mod update;

/// Built for an official store (POOL50).
const STORE: bool = cfg!(feature = "store");

use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, RunEvent, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_shell::process::{CommandChild, CommandEvent};
use tauri_plugin_shell::ShellExt;

pub const API: &str = "http://127.0.0.1:17080";
const DEFAULT_HUB: &str = "https://llm.meshkore.com";
const SHARES: [u8; 4] = [25, 50, 75, 90];
const POLL: Duration = Duration::from_secs(3);
/// Polls without an answer before a node is (re)started.
const SILENT_POLLS: u32 = 3;
/// Long enough for the engines to stop; the node gives each one 10 s.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(25);
const LOG_ROTATE_BYTES: u64 = 20 * 1024 * 1024;

struct Items {
    this_machine: MenuItem<Wry>,
    pool: MenuItem<Wry>,
    lend: CheckMenuItem<Wry>,
    pause_on_battery: CheckMenuItem<Wry>,
    pause_on_low_power: CheckMenuItem<Wry>,
    shares: Vec<(u8, CheckMenuItem<Wry>)>,
}

#[derive(Default)]
struct Node {
    child: Mutex<Option<CommandChild>>,
    /// The app started the node, so it stops it on quit.
    owned: AtomicBool,
    quitting: AtomicBool,
    /// Why the node could not be started, shown in place of its status.
    error: Mutex<Option<String>>,
}

fn http() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    // no_proxy: a system proxy must never see loopback traffic.
    CLIENT.get_or_init(|| reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build().unwrap())
}

fn hub_url() -> String {
    std::env::var("HYVERK_HUB").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| DEFAULT_HUB.into())
}

async fn get_status() -> Option<Value> {
    http().get(format!("{API}/status")).send().await.ok()?.json().await.ok()
}

async fn post(path: &str, body: Value) -> bool {
    http().post(format!("{API}{path}")).json(&body).send().await.is_ok_and(|r| r.status().is_success())
}

fn log_path(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_log_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("node.log"))
}

fn open_log(app: &AppHandle) -> Option<std::fs::File> {
    let path = log_path(app)?;
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
}

fn spawn_node(app: &AppHandle) {
    let node = app.state::<Node>();
    if node.quitting.load(Ordering::SeqCst) {
        return;
    }
    let spawned = app.shell().sidecar("hyverk-node").and_then(|c| c.args(["pool"]).spawn());
    let (mut rx, child) = match spawned {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("could not start hyverk-node: {e}");
            eprintln!("{msg}");
            if let Some(mut f) = open_log(app) {
                let _ = writeln!(f, "{msg}");
            }
            *node.error.lock().unwrap() = Some(msg);
            return;
        }
    };
    node.error.lock().unwrap().take();
    *node.child.lock().unwrap() = Some(child);
    node.owned.store(true, Ordering::SeqCst);

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut log = open_log(&app);
        while let Some(event) = rx.recv().await {
            let line = match event {
                CommandEvent::Stdout(b) | CommandEvent::Stderr(b) => b,
                CommandEvent::Terminated(p) => format!("node exited: code {:?} signal {:?}\n", p.code, p.signal).into_bytes(),
                _ => continue,
            };
            if let Some(f) = log.as_mut() {
                let _ = f.write_all(&line);
                if !line.ends_with(b"\n") {
                    let _ = f.write_all(b"\n");
                }
            }
        }
        app.state::<Node>().child.lock().unwrap().take();
    });
}

/// Ask an owned node to stop its engines and exit; kill it only if it does
/// not go in time.
async fn stop_node(app: &AppHandle) {
    let node = app.state::<Node>();
    node.quitting.store(true, Ordering::SeqCst);
    if !node.owned.load(Ordering::SeqCst) || node.child.lock().unwrap().is_none() {
        return;
    }
    post("/control/shutdown", json!({})).await;
    let step = Duration::from_millis(250);
    let mut waited = Duration::ZERO;
    while waited < SHUTDOWN_WAIT && node.child.lock().unwrap().is_some() {
        tokio::time::sleep(step).await;
        waited += step;
    }
    let stuck = node.child.lock().unwrap().take();
    if let Some(child) = stuck {
        let _ = child.kill();
    }
}

fn refresh(app: &AppHandle, s: Option<&Value>) {
    let items = app.state::<Items>();
    let mut view = status::summarize(s);
    if s.is_none() && app.state::<Node>().error.lock().unwrap().is_some() {
        view.this_machine = "The node did not start, see the log".into();
    }
    let _ = items.this_machine.set_text(view.this_machine);
    let _ = items.pool.set_text(view.pool);
    let _ = items.lend.set_enabled(s.is_some());
    let _ = items.lend.set_checked(view.lending);
    let _ = items.pause_on_battery.set_enabled(s.is_some());
    let _ = items.pause_on_battery.set_checked(view.pause_on_battery);
    let _ = items.pause_on_low_power.set_enabled(s.is_some());
    let _ = items.pause_on_low_power.set_checked(view.pause_on_low_power);
    for (pct, item) in &items.shares {
        let _ = item.set_enabled(s.is_some());
        let _ = item.set_checked(view.share_pct == Some(*pct));
    }
}

fn on_menu(app: &AppHandle, event: MenuEvent) {
    let id = event.id().as_ref().to_string();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let items = app.state::<Items>();
        match id.as_str() {
            "lend" => {
                let on = items.lend.is_checked().unwrap_or(false);
                post("/control/settings", json!({ "lending": on })).await;
            }
            "pause_battery" => {
                let on = items.pause_on_battery.is_checked().unwrap_or(true);
                post("/control/settings", json!({ "pause_on_battery": on })).await;
            }
            "pause_low_power" => {
                let on = items.pause_on_low_power.is_checked().unwrap_or(false);
                post("/control/settings", json!({ "pause_on_low_power": on })).await;
            }
            "dashboard" => {
                let _ = app.opener().open_url(hub_url(), None::<&str>);
            }
            "log" => {
                if let Some(p) = log_path(&app) {
                    let _ = app.opener().reveal_item_in_dir(p);
                }
            }
            "login" => {
                let auto = app.autolaunch();
                let _ = if auto.is_enabled().unwrap_or(false) { auto.disable() } else { auto.enable() };
            }
            #[cfg(not(feature = "store"))]
            "updates" => {
                // Installs and restarts when a newer signed build exists.
                if let Err(e) = update::check_and_install(&app, false).await {
                    eprintln!("Update check failed: {e}");
                }
            }
            "quit" => {
                stop_node(&app).await;
                app.exit(0);
                return;
            }
            other => {
                if let Some(pct) = other.strip_prefix("share-").and_then(|p| p.parse::<u8>().ok()) {
                    post("/control/settings", json!({ "memory_fraction": pct as f32 / 100.0 })).await;
                }
            }
        }
        refresh(&app, get_status().await.as_ref());
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let this_machine = MenuItem::with_id(app, "this", "Starting the node", false, None::<&str>)?;
    let pool = MenuItem::with_id(app, "pool", "Pool: connecting", false, None::<&str>)?;
    let lend_label = if STORE { "Collaborate on large models" } else { "Lend this computer" };
    let lend = CheckMenuItem::with_id(app, "lend", lend_label, false, false, None::<&str>)?;
    // Store build: one plain line under the switch saying what it does.
    let what = MenuItem::with_id(
        app,
        "what",
        "When on, this Mac runs part of a large model with other machines and answers their requests",
        false,
        None::<&str>,
    )?;
    let pause_on_battery = CheckMenuItem::with_id(app, "pause_battery", "Pause on battery", false, true, None::<&str>)?;
    let low_power_label = if cfg!(windows) { "Pause in battery saver" } else { "Pause in Low Power Mode" };
    let pause_on_low_power = CheckMenuItem::with_id(app, "pause_low_power", low_power_label, false, false, None::<&str>)?;
    let shares: Vec<(u8, CheckMenuItem<Wry>)> = SHARES
        .iter()
        .map(|p| CheckMenuItem::with_id(app, format!("share-{p}"), format!("{p}% of memory"), false, false, None::<&str>).map(|i| (*p, i)))
        .collect::<Result<_, _>>()?;
    let share_refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = shares.iter().map(|(_, i)| i as _).collect();
    let share_menu = Submenu::with_items(app, if STORE { "Memory it may use" } else { "Memory to lend" }, true, &share_refs)?;
    let login_on = app.autolaunch().is_enabled().unwrap_or(false);
    let login = CheckMenuItem::with_id(app, "login", "Start at login", true, login_on, None::<&str>)?;
    let dashboard = MenuItem::with_id(app, "dashboard", "Open pool dashboard", true, None::<&str>)?;
    let log = MenuItem::with_id(app, "log", "Show node log", true, None::<&str>)?;
    // The store build shows its version; the store updates it.
    let updates = MenuItem::with_id(
        app,
        "updates",
        if STORE { format!("Version {}", app.package_info().version) } else { format!("Check for updates (v{})", app.package_info().version) },
        !STORE,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit MeshKore LLM", true, None::<&str>)?;
    let sep = || PredefinedMenuItem::separator(app);
    // Store builds set no login item themselves: the sandboxed Mac build
    // cannot write a LaunchAgent (SMAppService later, POOL52), and an MSIX
    // declares a startup task the owner turns on in Windows Settings
    // (POOL51).
    let mut entries: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = vec![&this_machine, &pool];
    let (s1, s2, s3) = (sep()?, sep()?, sep()?);
    entries.push(&s1);
    entries.push(&lend);
    if STORE {
        entries.push(&what);
    }
    entries.extend([&share_menu as &dyn tauri::menu::IsMenuItem<Wry>, &pause_on_battery, &pause_on_low_power, &s2, &dashboard, &log]);
    if !STORE {
        entries.push(&login);
    }
    entries.extend([&updates as &dyn tauri::menu::IsMenuItem<Wry>, &s3, &quit]);
    let menu = Menu::with_items(app, &entries)?;

    #[cfg(target_os = "macos")]
    let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    #[cfg(not(target_os = "macos"))]
    let icon = Image::from_bytes(include_bytes!("../icons/tray-color.png"))?;
    TrayIconBuilder::with_id("hyverk")
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .tooltip("MeshKore LLM")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(on_menu)
        .build(app)?;

    app.manage(Items { this_machine, pool, lend, pause_on_battery, pause_on_low_power, shares });
    Ok(())
}

fn main() {
    let builder = tauri::Builder::default();
    // Before the single-instance lock: another copy holding it would make
    // this one exit, and the owner opened this one. A store build never
    // signals other processes: a second copy finds the node's port taken
    // and drives that node.
    #[cfg(not(feature = "store"))]
    let builder = {
        let stopped = takeover::quit_other_copies();
        if stopped > 0 {
            eprintln!("Took over from {stopped} other running cop{}", if stopped == 1 { "y" } else { "ies" });
        }
        let stamp = takeover::binary_stamp();
        builder.plugin(tauri_plugin_single_instance::init(move |app, _, _| {
            // Opened again after the app was replaced in place: restart
            // into the new build instead of carrying on with the old one.
            if takeover::binary_changed(stamp) {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    stop_node(&app).await;
                    app.restart();
                });
            }
        }))
    };
    #[cfg(feature = "store")]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|_, _, _| {}));
    #[cfg(not(feature = "store"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .manage(Node::default())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let first_run = app
                .path()
                .app_config_dir()
                .ok()
                .map(|d| first_login_default(&d))
                .unwrap_or(false);
            #[cfg(not(feature = "store"))]
            {
                // The login item names the app and its path: drop the one from
                // before the rename and point the current one at this copy.
                let legacy = takeover::remove_legacy_login_item();
                let auto = app.autolaunch();
                // Zero-touch (POOL36): the first run turns "Start at login" on,
                // once. An owner who turns it off later keeps it off.
                if legacy || first_run || auto.is_enabled().unwrap_or(false) {
                    let _ = auto.disable();
                    let _ = auto.enable();
                }
            }
            build_tray(app.handle())?;
            #[cfg(not(feature = "store"))]
            update::spawn(app.handle().clone());
            // Store build: the first run also pauses in Low Power Mode /
            // battery saver; collaborating stays off until the owner turns
            // it on (the node starts with it off when there is no config).
            if STORE && first_run {
                tauri::async_runtime::spawn(async {
                    for _ in 0..20 {
                        if post("/control/settings", json!({ "pause_on_low_power": true, "pause_on_battery": true })).await {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                });
            }
            let app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if get_status().await.is_none() {
                    spawn_node(&app);
                }
                // The only place a node is restarted: after its own crash,
                // and when a node this app did not start goes away.
                let mut silent = 0;
                loop {
                    let s = get_status().await;
                    silent = if s.is_some() { 0 } else { silent + 1 };
                    if silent >= SILENT_POLLS && app.state::<Node>().child.lock().unwrap().is_none() {
                        silent = 0;
                        spawn_node(&app);
                    }
                    refresh(&app, s.as_ref());
                    tokio::time::sleep(POLL).await;
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("building the MeshKore LLM app")
        .run(|app, event| {
            // Logout, shutdown or a quit event from the OS: the engines
            // still get their clean stop.
            if let RunEvent::Exit = event {
                tauri::async_runtime::block_on(stop_node(app));
            }
        });
}

/// Marks that the first run already set "Start at login" (POOL36). True
/// only the first time, so the owner's later choice stands.
fn first_login_default(config_dir: &std::path::Path) -> bool {
    let marker = config_dir.join("login-default-set");
    if marker.exists() {
        return false;
    }
    std::fs::create_dir_all(config_dir).is_ok() && std::fs::write(&marker, b"1").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// POOL36: the first run turns login start on once. Negative control:
    /// every later run leaves the owner's choice alone.
    #[test]
    fn login_start_is_set_once() {
        let dir = std::env::temp_dir().join(format!("hyverk-tray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(first_login_default(&dir));
        assert!(!first_login_default(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

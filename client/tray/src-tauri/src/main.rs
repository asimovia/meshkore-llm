//! MeshKore LLM menu bar (macOS) and system tray (Windows) app.
//!
//! It owns one `hyverk-node pool` process, bundled as a sidecar, and talks
//! to it only through the node's loopback API on 127.0.0.1:17080. When a
//! node is already answering there (started by hand or by a service), the
//! app drives that one and leaves it running on quit.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(feature = "store"))]
mod foreign;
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
/// Shares of the whole disk the models may take, in % (5 % steps to 90);
/// 0 leaves only the system's margin (POOL69).
const DISK_STEPS: [u8; 19] = [0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90];
/// Lines under the steps: free space, then what each model needs.
const DISK_INFO_LINES: usize = 4;
const POLL: Duration = Duration::from_secs(3);
/// Polls without an answer before a node is (re)started.
const SILENT_POLLS: u32 = 3;
/// Long enough for the engines to stop; the node gives each one 10 s.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(25);
const LOG_ROTATE_BYTES: u64 = 20 * 1024 * 1024;
/// Polls an alert must last before it shows (about 9 s).
const ALERT_POLLS: u32 = 3;
/// Polls between two balance reads (about a minute).
const BALANCE_EVERY_POLLS: u32 = 20;

struct Items {
    menu: Menu<Wry>,
    /// The alert line (POOL58), in the menu only while there is an alert.
    alert: MenuItem<Wry>,
    /// The alert being shown, and the one seen on the last polls with how
    /// many polls in a row: an alert shows after `ALERT_POLLS`, so a node
    /// still connecting does not flash red.
    alert_state: Mutex<(Option<status::Alert>, Option<status::Alert>, u32)>,
    models_dir: Mutex<Option<String>>,
    /// "MeshKore LLM: On" / "Off" / "Paused": the first thing the owner reads.
    header: MenuItem<Wry>,
    this_machine: MenuItem<Wry>,
    pool: MenuItem<Wry>,
    /// The main switch: "Turn Off" while on, "Turn On" while off.
    power: MenuItem<Wry>,
    updates: MenuItem<Wry>,
    /// Lending as the node last said, for the switch.
    lending: AtomicBool,
    /// The icon now shown (gray, blue, red), so it is set only on a change.
    icon: Mutex<Option<IconState>>,
    pause_on_battery: CheckMenuItem<Wry>,
    pause_on_low_power: CheckMenuItem<Wry>,
    shares: Vec<(u8, CheckMenuItem<Wry>)>,
    /// "Disk: … in models, … free" and the cap submenu (POOL69).
    disk: MenuItem<Wry>,
    disk_caps: Vec<(u8, CheckMenuItem<Wry>)>,
    disk_info: Vec<MenuItem<Wry>>,
    /// "Balance: N credits" and "Earned today: N" (pool-trust-and-balance A3).
    balance: MenuItem<Wry>,
    earned_today: MenuItem<Wry>,
    /// This machine's page on the hub, from the node's `/status`.
    my_dashboard: Mutex<Option<String>>,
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

/// The node's `/balance`: it asks the hub, so it gets more time than a
/// loopback status read.
async fn get_balance() -> Option<Value> {
    let r = http().get(format!("{API}/balance")).timeout(Duration::from_secs(15)).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().await.ok()
}

/// Balance lines in the menu; left as they were when the hub cannot be
/// reached, so a short outage does not blank them.
fn refresh_balance(app: &AppHandle, v: Option<&Value>) {
    let items = app.state::<Items>();
    if let Some((balance, today)) = v.and_then(status::balance_lines) {
        let _ = items.balance.set_text(balance);
        let _ = items.earned_today.set_text(today);
    }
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

/// A line in the node log from the app itself: on Windows its own output
/// goes nowhere, so an update or takeover left no trace.
#[cfg(not(feature = "store"))]
fn note(app: &AppHandle, msg: &str) {
    eprintln!("{msg}");
    if let Some(mut f) = open_log(app) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = writeln!(f, "{} app: {msg}", utc(now));
    }
}

/// Unix seconds as `2026-12-23T15:04:05Z`, like the node's own lines.
#[cfg(not(feature = "store"))]
fn utc(secs: u64) -> String {
    let (days, s) = (secs / 86400, secs % 86400);
    // Days to a civil date, counting years from March (Hinnant).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, mo) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + u64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

fn spawn_node(app: &AppHandle) {
    spawn_node_with(app, false);
}

/// Start the node while another one still holds this machine's identity:
/// it waits up to a minute for it (`HYVERK_RESTARTED`).
#[cfg(not(feature = "store"))]
fn spawn_node_waiting(app: &AppHandle) {
    spawn_node_with(app, true);
}

fn spawn_node_with(app: &AppHandle, wait: bool) {
    let node = app.state::<Node>();
    if node.quitting.load(Ordering::SeqCst) {
        return;
    }
    let spawned = app.shell().sidecar("hyverk-node").and_then(|mut c| {
        c = c.args(["pool"]);
        if let Some(log) = log_path(app) {
            c = c.env("HYVERK_NODE_LOG", log);
        }
        if wait {
            c = c.env("HYVERK_RESTARTED", "1");
        }
        c.spawn()
    });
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
    let alert = if s.is_none() && app.state::<Node>().error.lock().unwrap().is_some() {
        Some(status::Alert {
            level: status::Level::Problem,
            kind: status::AlertKind::Log,
            text: "⚠ The node did not start. Click to open the log".into(),
        })
    } else {
        #[cfg(not(feature = "store"))]
        let foreign = s.and_then(|s| foreign::alert(foreign::of(app, s)?, s));
        #[cfg(feature = "store")]
        let foreign = None;
        view.alert.clone().or(foreign)
    };
    if let Some(url) = s.and_then(|s| s["dashboard"].as_str()).filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
        *items.my_dashboard.lock().unwrap() = Some(url.to_string());
    }
    if let Some(dir) = s.and_then(|s| s["disk"]["models_dir"].as_str()) {
        *items.models_dir.lock().unwrap() = Some(dir.to_string());
    }
    show_alert(app, &items, alert);
    let paused = s.is_some_and(|s| s["paused"].is_string());
    let _ = items.header.set_text(match (s.is_some(), view.lending, paused) {
        (false, _, _) => "MeshKore LLM: starting",
        (true, false, _) => "MeshKore LLM: Off",
        (true, true, true) => "MeshKore LLM: Paused",
        (true, true, false) if s.is_some_and(status::disconnected) => "MeshKore LLM: Disconnected",
        (true, true, false) => "MeshKore LLM: On",
    });
    let _ = items.this_machine.set_text(view.this_machine);
    let _ = items.pool.set_text(view.pool);
    items.lending.store(view.lending, Ordering::SeqCst);
    let _ = items.power.set_enabled(s.is_some());
    let _ = items.power.set_text(if view.lending { "Turn Off" } else { "Turn On" });
    if !STORE {
        let version = &app.package_info().version;
        let label = match s.and_then(|s| s["update"]["state"].as_str()) {
            Some("waiting_for_turn") => "Update downloaded, waiting for restart permission",
            Some("downloading") => "Downloading update",
            Some("restarting") => "Restarting to update",
            Some(state) if state.starts_with("error:") => "Update failed, click to retry",
            Some("node_update_pending") => "Node update pending, click to retry",
            Some("up_to_date") => "Up to date, check again",
            _ => "Check for updates",
        };
        let text = format!("{label} (v{version})");
        // A headless node beside the app has a version and updates of its own.
        #[cfg(not(feature = "store"))]
        let text = match s {
            Some(s) if foreign::of(app, s) == Some(foreign::Foreign::Headless) => {
                format!("App v{version}; the node (v{}) updates itself", s["version"].as_str().unwrap_or("?"))
            }
            _ => text,
        };
        let _ = items.updates.set_text(text);
    }
    let problem = items.alert_state.lock().unwrap().0.as_ref().is_some_and(|a| a.level == status::Level::Problem);
    let state = if problem {
        IconState::Problem
    } else if view.lending && !paused && s.is_some() {
        IconState::On
    } else {
        IconState::Off
    };
    set_icon(app, &items, state);
    let _ = items.pause_on_battery.set_enabled(s.is_some());
    let _ = items.pause_on_battery.set_checked(view.pause_on_battery);
    let _ = items.pause_on_low_power.set_enabled(s.is_some());
    let _ = items.pause_on_low_power.set_checked(view.pause_on_low_power);
    for (pct, item) in &items.shares {
        let _ = item.set_enabled(s.is_some());
        let _ = item.set_checked(view.share_pct == Some(*pct));
    }
    if let Some(line) = s.and_then(status::disk_line) {
        let _ = items.disk.set_text(line);
    }
    let pct = s.and_then(|v| v["disk_pct"].as_u64());
    let total = s.and_then(|v| v["disk"]["total_bytes"].as_u64());
    for (p, item) in &items.disk_caps {
        let _ = item.set_enabled(s.is_some());
        let _ = item.set_text(status::disk_step_label(*p, total));
        let _ = item.set_checked(pct == Some(u64::from(*p)));
    }
    if let Some(v) = s {
        let lines: Vec<String> = status::disk_free_line(v).into_iter().chain(status::need_lines(v)).collect();
        for (i, item) in items.disk_info.iter().enumerate() {
            let _ = item.set_text(lines.get(i).cloned().unwrap_or_default());
        }
    }
}

/// Show `alert` once it has lasted `ALERT_POLLS` polls: the first menu line,
/// and a red icon for a problem. Clears both when it goes.
fn show_alert(app: &AppHandle, items: &Items, alert: Option<status::Alert>) {
    let mut st = items.alert_state.lock().unwrap();
    let (shown, seen, polls) = &mut *st;
    if *seen == alert {
        *polls += 1;
    } else {
        *seen = alert.clone();
        *polls = 1;
    }
    // A cleared alert goes at once; a new one waits.
    let want = if alert.is_none() { None } else if *polls >= ALERT_POLLS { alert } else { return };
    if *shown == want {
        return;
    }
    let was_shown = shown.is_some();
    let red = want.as_ref().is_some_and(|a| a.level == status::Level::Problem);
    match &want {
        Some(a) => {
            let _ = items.alert.set_text(&a.text);
            if !was_shown {
                let _ = items.menu.insert(&items.alert, 0);
            }
        }
        None => {
            let _ = items.menu.remove(&items.alert);
        }
    }
    let _ = red;
    if let Some(tray) = app.tray_by_id("hyverk") {
        let _ = tray.set_tooltip(Some(want.as_ref().map(|a| format!("MeshKore LLM: {}", a.text.trim_start_matches("⚠ "))).unwrap_or_else(|| "MeshKore LLM".into())));
    }
    *shown = want;
}

/// The tray icon's colour (POOL58): pale gray while off or paused, blue
/// while on, red when something keeps the machine out.
#[derive(Debug, Clone, Copy, PartialEq)]
enum IconState {
    Off,
    On,
    Problem,
}

fn icon_image(state: IconState) -> tauri::Result<Image<'static>> {
    Image::from_bytes(match state {
        IconState::Off => include_bytes!("../icons/tray-off.png").as_slice(),
        IconState::On => include_bytes!("../icons/tray-on.png").as_slice(),
        IconState::Problem => include_bytes!("../icons/tray-alert.png").as_slice(),
    })
}

fn set_icon(app: &AppHandle, items: &Items, state: IconState) {
    let mut cur = items.icon.lock().unwrap();
    if *cur == Some(state) {
        return;
    }
    if let (Some(tray), Ok(img)) = (app.tray_by_id("hyverk"), icon_image(state)) {
        let _ = tray.set_icon(Some(img));
        let _ = tray.set_icon_as_template(false);
        *cur = Some(state);
    }
}

fn on_menu(app: &AppHandle, event: MenuEvent) {
    let id = event.id().as_ref().to_string();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let items = app.state::<Items>();
        match id.as_str() {
            "power" => {
                let on = !items.lending.load(Ordering::SeqCst);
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
            "alert" => {
                let kind = items.alert_state.lock().unwrap().0.as_ref().map(|a| a.kind);
                match kind {
                    Some(status::AlertKind::Disk) => {
                        // Where the models live: the owner sees what fills it.
                        let dir = items.models_dir.lock().unwrap().clone();
                        if let Some(d) = dir {
                            let _ = app.opener().open_path(d, None::<&str>);
                        }
                    }
                    Some(status::AlertKind::Network) => {
                        let _ = app.opener().open_url(hub_url(), None::<&str>);
                    }
                    #[cfg(not(feature = "store"))]
                    Some(status::AlertKind::Foreign) => update::take_over(&app, true).await,
                    Some(_) | None => {
                        if let Some(p) = log_path(&app) {
                            let _ = app.opener().reveal_item_in_dir(p);
                        }
                    }
                }
            }
            "my_dashboard" => {
                // Nodes before 0.1.36 do not say their page: the monitor.
                let url = app.state::<Items>().my_dashboard.lock().unwrap().clone().unwrap_or_else(hub_url);
                let _ = app.opener().open_url(url, None::<&str>);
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
                } else if let Some(pct) = other.strip_prefix("disk-").and_then(|g| g.parse::<u8>().ok()) {
                    post("/control/settings", json!({ "disk_pct": pct })).await;
                }
            }
        }
        refresh(&app, get_status().await.as_ref());
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let alert = MenuItem::with_id(app, "alert", "", true, None::<&str>)?;
    let header = MenuItem::with_id(app, "header", "MeshKore LLM: starting", false, None::<&str>)?;
    let this_machine = MenuItem::with_id(app, "this", "Starting the node", false, None::<&str>)?;
    let pool = MenuItem::with_id(app, "pool", "Pool: connecting", false, None::<&str>)?;
    let power = MenuItem::with_id(app, "power", "Turn On", false, None::<&str>)?;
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
    let disk = MenuItem::with_id(app, "disk", "Disk: …", false, None::<&str>)?;
    let disk_caps: Vec<(u8, CheckMenuItem<Wry>)> = DISK_STEPS
        .iter()
        .map(|p| CheckMenuItem::with_id(app, format!("disk-{p}"), status::disk_step_label(*p, None), false, false, None::<&str>).map(|i| (*p, i)))
        .collect::<Result<_, _>>()?;
    let disk_info: Vec<MenuItem<Wry>> =
        (0..DISK_INFO_LINES).map(|i| MenuItem::with_id(app, format!("disk-info-{i}"), "", false, None::<&str>)).collect::<Result<_, _>>()?;
    let disk_sep = PredefinedMenuItem::separator(app)?;
    let mut disk_refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = disk_info.iter().map(|i| i as _).collect();
    disk_refs.push(&disk_sep);
    disk_refs.extend(disk_caps.iter().map(|(_, i)| i as &dyn tauri::menu::IsMenuItem<Wry>));
    let disk_menu = Submenu::with_items(app, "Disk for models", true, &disk_refs)?;
    let login_on = app.autolaunch().is_enabled().unwrap_or(false);
    let login = CheckMenuItem::with_id(app, "login", "Start at login", true, login_on, None::<&str>)?;
    let dashboard = MenuItem::with_id(app, "dashboard", "Open pool dashboard", true, None::<&str>)?;
    let balance = MenuItem::with_id(app, "balance", "Balance: …", false, None::<&str>)?;
    let earned_today = MenuItem::with_id(app, "earned_today", "Earned today: …", false, None::<&str>)?;
    let my_dashboard = MenuItem::with_id(app, "my_dashboard", "Open my dashboard", true, None::<&str>)?;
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
    // The switch first (POOL58): what it is, what it is doing, and the one
    // action that turns it on or off; then the pool; then the settings.
    let mut entries: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = vec![&header, &this_machine, &power];
    if STORE {
        entries.push(&what);
    }
    let (s1, s2, s3, s4, s5) = (sep()?, sep()?, sep()?, sep()?, sep()?);
    entries.extend([&s1 as &dyn tauri::menu::IsMenuItem<Wry>, &pool, &s4]);
    entries.extend([&balance as &dyn tauri::menu::IsMenuItem<Wry>, &earned_today, &my_dashboard, &s5]);
    entries.extend([&disk as &dyn tauri::menu::IsMenuItem<Wry>, &share_menu, &disk_menu, &pause_on_battery, &pause_on_low_power, &s2, &dashboard, &log]);
    if !STORE {
        entries.push(&login);
    }
    entries.extend([&updates as &dyn tauri::menu::IsMenuItem<Wry>, &s3, &quit]);
    let menu = Menu::with_items(app, &entries)?;

    let icon = icon_image(IconState::Off)?;
    TrayIconBuilder::with_id("hyverk")
        .icon(icon)
        .icon_as_template(false)
        .tooltip("MeshKore LLM")
        .menu(&menu.clone())
        .show_menu_on_left_click(true)
        .on_menu_event(on_menu)
        .build(app)?;

    app.manage(Items {
        menu,
        alert,
        alert_state: Mutex::new((None, None, 0)),
        models_dir: Mutex::new(None),
        header,
        this_machine,
        pool,
        power,
        updates,
        lending: AtomicBool::new(false),
        icon: Mutex::new(Some(IconState::Off)),
        pause_on_battery,
        pause_on_low_power,
        shares,
        disk,
        disk_caps,
        disk_info,
        balance,
        earned_today,
        my_dashboard: Mutex::new(None),
    });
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
                .map(|d| first_time(&d, "login-default-set"))
                .unwrap_or(false);
            // Lending starts on: owners install the
            // app to take part and do not look for a switch. Once per
            // machine, also on machines that installed an earlier build
            // with it off; an owner who turns it off later keeps it off.
            // The store builds keep it off and show "Click to turn it on"
            // on the first line (review guidelines want an explicit choice).
            let lend_first = !STORE
                && app.path().app_config_dir().ok().map(|d| first_time(&d, "lend-default-set")).unwrap_or(false);
            if lend_first {
                tauri::async_runtime::spawn(async {
                    for _ in 0..60 {
                        if post("/control/settings", json!({ "lending": true })).await {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                });
            }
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
                let mut polls: u32 = 0;
                loop {
                    let s = get_status().await;
                    // The balance once a minute, from the hub through the node.
                    if s.is_some() && polls % BALANCE_EVERY_POLLS == 0 {
                        refresh_balance(&app, get_balance().await.as_ref());
                    }
                    polls = polls.wrapping_add(1);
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

/// True only the first time it is asked for `marker` on this machine (a
/// file in the app's config folder), so the owner's later choice stands:
/// "Start at login" (POOL36) and lending on (POOL58).
fn first_time(config_dir: &std::path::Path, marker: &str) -> bool {
    let marker = config_dir.join(marker);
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
    #[cfg(not(feature = "store"))]
    #[test]
    fn log_times_are_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(utc(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn login_start_is_set_once() {
        let dir = std::env::temp_dir().join(format!("hyverk-tray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(first_time(&dir, "login-default-set"));
        assert!(!first_time(&dir, "login-default-set"));
        assert!(first_time(&dir, "lend-default-set"), "each default is set once on its own");
        assert!(!first_time(&dir, "lend-default-set"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

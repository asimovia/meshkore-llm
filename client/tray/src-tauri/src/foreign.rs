//! Whose node answers on this machine's port.
//!
//! The app drives whatever node holds 127.0.0.1:17080. When that node is
//! not its own, the app used to wait beside it in silence: it said its own
//! version while an older source build ran. Now the owner sees it, and a
//! source build that holds this machine's identity is replaced
//! (`update::take_over`). A headless install is left alone: our scripts set
//! it up on purpose, and it updates itself.

use serde_json::Value;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Foreign {
    /// Installed by our scripts; updates itself.
    Headless,
    /// The app's node can take its place, with the same identity. `newer`:
    /// it runs a later version than the app, so only the owner decides.
    Replaceable { newer: bool },
    /// It keeps its identity in another folder: replacing it would turn
    /// this machine into another one.
    OtherState,
}

/// The node behind `status`, when it is not this app's.
pub fn of(app: &AppHandle, status: &Value) -> Option<Foreign> {
    let mine = std::env::current_exe().ok()?.with_file_name(if cfg!(windows) { "hyverk-node.exe" } else { "hyverk-node" });
    let state = app.path().home_dir().ok()?.join(".hyverk");
    classify(status, &mine, &state, &app.package_info().version.to_string())
}

fn same(a: &Path, b: &Path) -> bool {
    let full = |p: &Path| p.canonicalize().unwrap_or_else(|_| PathBuf::from(p));
    full(a) == full(b)
}

fn classify(s: &Value, mine: &Path, state: &Path, app_version: &str) -> Option<Foreign> {
    let update = &s["update"];
    // Nodes before 0.1.47 do not say who installed them; one that updates
    // itself does say how.
    let kind = s["install"].as_str().or(if update["enabled"] == true { update["mode"].as_str() } else { None })?;
    match kind {
        "headless" => return Some(Foreign::Headless),
        "app" if s["exe"].as_str().is_none_or(|e| same(Path::new(e), mine)) => return None,
        "app" | "source" => {}
        _ => return None,
    }
    let its_state = s["disk"]["models_dir"].as_str().and_then(|d| Path::new(d).parent());
    if !its_state.is_some_and(|d| same(d, state)) {
        return Some(Foreign::OtherState);
    }
    let v = |v: &str| crate::update::version(v.split('+').next().unwrap_or(v));
    let newer = matches!((s["version"].as_str().and_then(v), v(app_version)), (Some(its), Some(ours)) if its > ours);
    Some(Foreign::Replaceable { newer })
}

/// The menu's alert for it. None for a headless install: nothing is wrong.
pub fn alert(f: Foreign, status: &Value) -> Option<crate::status::Alert> {
    let v = status["version"].as_str().unwrap_or("?");
    let (kind, text) = match f {
        Foreign::Headless => return None,
        Foreign::Replaceable { .. } => {
            (crate::status::AlertKind::Foreign, format!("⚠ Another node (v{v}) runs on this machine. Click to use the app's"))
        }
        Foreign::OtherState => {
            (crate::status::AlertKind::Log, format!("⚠ Another node (v{v}, other folder) runs on this machine. Stop it to use the app's"))
        }
    };
    Some(crate::status::Alert { level: crate::status::Level::Problem, kind, text })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MINE: &str = "/Applications/MeshKore LLM.app/Contents/MacOS/hyverk-node";

    fn read(s: &Value) -> Option<Foreign> {
        classify(s, Path::new(MINE), Path::new("/home/o/.hyverk"), "0.1.47")
    }

    #[test]
    fn tells_its_own_node_from_the_others() {
        let node = |version: &str, install: Value, exe: &str, models: &str| {
            json!({ "version": version, "install": install, "exe": exe, "disk": { "models_dir": models },
                    "update": { "enabled": false, "mode": "app" } })
        };
        let home = "/home/o/.hyverk/models";
        // Negative controls: the app's own node, and an older one it left
        // running that does not say what it is.
        assert_eq!(read(&node("0.1.47", json!("app"), MINE, home)), None);
        assert_eq!(read(&node("0.1.46", Value::Null, "", home)), None);

        let src = "/home/o/meshkore-llm/target/release/hyverk-node";
        assert_eq!(read(&node("0.1.47", json!("source"), src, home)), Some(Foreign::Replaceable { newer: false }));
        assert_eq!(read(&node("0.1.48", json!("source"), src, home)), Some(Foreign::Replaceable { newer: true }));
        assert_eq!(read(&node("0.1.47", json!("source"), src, "/data/other/models")), Some(Foreign::OtherState));
        assert_eq!(read(&node("0.1.40", json!("app"), "/old/hyverk-node", home)), Some(Foreign::Replaceable { newer: false }));
        assert_eq!(read(&node("0.1.47", json!("headless"), src, home)), Some(Foreign::Headless));

        // The case found on the Windows machine: a 0.1.43 source build,
        // which says nothing of `install` or `exe`.
        let old = json!({ "version": "0.1.43", "disk": { "models_dir": home }, "update": { "enabled": true, "mode": "source" } });
        assert_eq!(read(&old), Some(Foreign::Replaceable { newer: false }));
    }

    #[test]
    fn a_headless_install_is_not_an_alert() {
        let s = json!({ "version": "0.1.43" });
        assert_eq!(alert(Foreign::Headless, &s), None);
        let a = alert(Foreign::Replaceable { newer: false }, &s).unwrap();
        assert_eq!(a.kind, crate::status::AlertKind::Foreign);
        assert!(a.text.contains("v0.1.43"));
    }
}

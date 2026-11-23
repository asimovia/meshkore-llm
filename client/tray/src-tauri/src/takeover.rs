//! The copy the owner opens takes over.
//!
//! Two problems this solves:
//!
//! - **Another copy is running** (an older install elsewhere, or the app
//!   from before the rename to "MeshKore LLM"). Every copy shares the bundle
//!   identifier, and the single-instance lock is keyed by it, so a new copy
//!   would just wake the old one and exit. [`quit_other_copies`] runs before
//!   that lock: it stops the other copies and the node they left behind.
//! - **The app was replaced in place** while it ran. The new launch reaches
//!   the running instance through the single-instance callback;
//!   [`binary_changed`] tells it to restart into the new build.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Name of the app's main binary inside any bundle, old or new.
#[cfg(target_os = "macos")]
const MAIN_BINARY: &str = ".app/Contents/MacOS/hyverk";

/// One line of `ps -axo pid=,ppid=,comm=`.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub path: PathBuf,
}

pub fn parse_ps(ps: &str) -> Vec<Proc> {
    ps.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let first = it.next()?;
            // The path may hold spaces ("MeshKore LLM.app"): it is the rest.
            let at = l.find(first)?;
            Some(Proc { pid, ppid, path: PathBuf::from(l[at..].trim_end()) })
        })
        .collect()
}

/// Copies of the app running from a path other than `me`, and the nodes
/// they started.
pub fn other_copies(procs: &[Proc], me: &Path, my_pid: u32) -> (Vec<Proc>, Vec<Proc>) {
    let apps: Vec<Proc> =
        procs.iter().filter(|p| p.pid != my_pid && p.path != me && is_main_binary(&p.path)).cloned().collect();
    let nodes = procs
        .iter()
        .filter(|p| apps.iter().any(|a| a.pid == p.ppid) && p.path.to_string_lossy().ends_with("/hyverk-node"))
        .cloned()
        .collect();
    (apps, nodes)
}

fn is_main_binary(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        path.to_string_lossy().ends_with(MAIN_BINARY)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// Stop every other running copy of the app, then the node it left
/// running. Returns how many copies were stopped. Only macOS for now.
#[cfg(target_os = "macos")]
pub fn quit_other_copies() -> usize {
    use std::process::Command;
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).unwrap_or_default();
    let Ok(out) = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,comm="]).output() else { return 0 };
    let (apps, nodes) = other_copies(&parse_ps(&String::from_utf8_lossy(&out.stdout)), &me, std::process::id());
    if apps.is_empty() {
        return 0;
    }
    let gone = |ps: &[Proc]| ps.iter().all(|p| !alive(p.pid));
    for a in &apps {
        eprintln!("Stopping another copy of the app: pid {}, {}", a.pid, a.path.display());
        // SIGTERM ends the app at once; its node keeps running and is
        // stopped below.
        signal(a.pid, libc::SIGTERM);
    }
    if !wait(|| gone(&apps), Duration::from_secs(5)) {
        apps.iter().for_each(|a| signal(a.pid, libc::SIGKILL));
    }
    // Ask the node to stop its engines, as quitting that copy would have.
    // A node whose app is gone may not finish (its output pipes are dead),
    // so its process is ended after the wait; the next node reaps any
    // engine it left.
    if !nodes.is_empty() {
        stop_node_api();
        if !wait(|| gone(&nodes), Duration::from_secs(25)) {
            nodes.iter().for_each(|n| signal(n.pid, libc::SIGTERM));
            if !wait(|| gone(&nodes), Duration::from_secs(5)) {
                nodes.iter().for_each(|n| signal(n.pid, libc::SIGKILL));
            }
        }
    }
    apps.len()
}

#[cfg(not(target_os = "macos"))]
pub fn quit_other_copies() -> usize {
    0
}

#[cfg(target_os = "macos")]
fn signal(pid: u32, sig: i32) {
    // SAFETY: plain kill(2) on a pid we just read from ps.
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

#[cfg(target_os = "macos")]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn wait(done: impl Fn() -> bool, limit: Duration) -> bool {
    let step = Duration::from_millis(200);
    let mut waited = Duration::ZERO;
    while !done() {
        if waited >= limit {
            return false;
        }
        std::thread::sleep(step);
        waited += step;
    }
    true
}

#[cfg(target_os = "macos")]
fn stop_node_api() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let addr = "127.0.0.1:17080";
    let request = |raw: &str| -> bool {
        let Ok(mut s) = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_secs(1)) else {
            return false;
        };
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let ok = s.write_all(raw.as_bytes()).is_ok();
        let mut buf = [0u8; 64];
        ok && s.read(&mut buf).is_ok_and(|n| n > 0)
    };
    let shutdown = "POST /control/shutdown HTTP/1.1\r\nHost: 127.0.0.1:17080\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    if request(shutdown) {
        eprintln!("Asked the node the other copy left running to stop");
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Modification time of the running binary, taken at start.
pub fn binary_stamp() -> Option<SystemTime> {
    modified(&std::env::current_exe().ok()?)
}

/// The binary on disk is not the one this process started from: the app
/// was updated in place and should restart into the new build.
pub fn binary_changed(stamp: Option<SystemTime>) -> bool {
    let Some(exe) = std::env::current_exe().ok() else { return false };
    match (stamp, modified(&exe)) {
        (Some(then), Some(now)) => then != now,
        _ => false,
    }
}

/// Login items before the rename used the old app name as the LaunchAgent
/// file name. Remove that one, so the old copy no longer starts at login;
/// returns whether it existed.
#[cfg(target_os = "macos")]
pub fn remove_legacy_login_item() -> bool {
    let Some(home) = std::env::var_os("HOME") else { return false };
    let plist = PathBuf::from(home).join("Library/LaunchAgents/Hyverk.plist");
    plist.is_file() && std::fs::remove_file(&plist).is_ok()
}

#[cfg(not(target_os = "macos"))]
pub fn remove_legacy_login_item() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn finds_other_copies_only() {
        let me = Path::new("/Applications/MeshKore LLM.app/Contents/MacOS/hyverk");
        let ps = "    1     0 /sbin/launchd\n\
                   412     1 /Users/x/Applications/Hyverk.app/Contents/MacOS/hyverk\n\
                   413   412 /Users/x/Applications/Hyverk.app/Contents/MacOS/hyverk-node\n\
                   414   413 /Users/x/Applications/Hyverk.app/Contents/Resources/engines/llama-server\n\
                   500     1 /Applications/MeshKore LLM.app/Contents/MacOS/hyverk\n\
                   501     1 /Volumes/MeshKore LLM/MeshKore LLM.app/Contents/MacOS/hyverk\n\
                   600     1 /usr/local/bin/hyverk-node\n\
                   777     1 /Applications/MeshKore LLM.app/Contents/MacOS/hyverk\n";
        let procs = parse_ps(ps);
        assert_eq!(procs[4].path, PathBuf::from("/Applications/MeshKore LLM.app/Contents/MacOS/hyverk"));
        let (apps, nodes) = other_copies(&procs, me, 777);
        let pids = |v: &[Proc]| v.iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(pids(&apps), vec![412, 501], "this very path is not another copy");
        assert_eq!(pids(&nodes), vec![413], "only nodes those copies started; a node run by hand stays");
    }

    #[test]
    fn unchanged_binary_is_not_an_update() {
        let stamp = binary_stamp();
        assert!(stamp.is_some());
        assert!(!binary_changed(stamp));
        assert!(!binary_changed(None));
    }
}

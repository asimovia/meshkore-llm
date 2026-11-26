//! Self-update of a node built from source (POOL44).
//!
//! A machine that runs the node from its own checkout of our repository
//! (the PC: no package for its toolchain on the mirror) keeps itself current
//! without anyone at it, and runs only our own source:
//!
//! 1. Every [`super::update::CHECK_EVERY`] it reads the signed manifest
//!    ([`hyverk_pool::release`]). A newer version names its exact commit
//!    (`source.commit`, covered by the release key's signature).
//! 2. It fetches our repository's `origin` and checks that commit out in a
//!    worktree of its own under `<state>/source/`, leaving the owner's
//!    checkout alone, and builds it there with its own target directory
//!    (Windows cannot overwrite a running executable) for the same target
//!    triple, with `HYVERK_VERSION` set to the release.
//! 3. The built node must report that version. A build that fails keeps
//!    the running binary and shows the error in `/status`; the next check
//!    tries again.
//! 4. It waits for its turn ([`super::update::wait_for_turn`]: one machine
//!    of a copy at a time, never mid-request, at most ~30 min), stops, and
//!    starts the new binary with the same arguments.
//!
//! Only a build from a git checkout whose `origin` is our repository does
//! this; packaged builds (app, headless) never do. `HYVERK_SOURCE_UPDATE=off`
//! turns it off.

use super::update::{fetch_manifest, wait_for_turn, CHECK_EVERY};
use super::Runtime;
use hyverk_pool::release;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Our repository, as `origin` must name it (https or ssh).
const REPO: &str = "asimovia/meshkore-llm";
const EXE: &str = if cfg!(windows) { "hyverk-node.exe" } else { "hyverk-node" };

/// A source checkout this node was built from.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceInstall {
    pub repo: PathBuf,
    /// Target triple the running node was built for.
    pub target: String,
    /// `<state>/source`: worktrees, the build's target dir, built binaries.
    pub work: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {}: {}", args.join(" "), last_lines(&err, 3)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" | ").chars().take(400).collect()
}

/// Whether `url` (a git remote) is our repository.
pub fn is_our_repo(url: &str) -> bool {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git").to_ascii_lowercase();
    u == format!("https://github.com/{REPO}") || u == format!("git@github.com:{REPO}") || u == format!("ssh://git@github.com/{REPO}")
}

/// A 40-hex commit id.
pub fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

impl SourceInstall {
    /// This process, when it is a source build that may update itself.
    pub fn detect(state_root: &Path) -> Option<Self> {
        if option_env!("HYVERK_PACKAGED").is_some_and(|v| !v.is_empty())
            || std::env::var("HYVERK_SOURCE_UPDATE").is_ok_and(|v| v == "off")
        {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        if exe.to_string_lossy().contains(".app/Contents/") {
            return None;
        }
        let repo = PathBuf::from(option_env!("HYVERK_SOURCE_ROOT")?);
        if !repo.join(".git").exists() {
            return None;
        }
        let origin = git(&repo, &["remote", "get-url", "origin"]).ok()?;
        if !is_our_repo(&origin) {
            return None;
        }
        let target = option_env!("HYVERK_BUILD_TARGET")?.to_string();
        Some(Self { repo, target, work: state_root.join("source") })
    }

    fn worktree(&self, version: &str) -> PathBuf {
        self.work.join(format!("src-{version}"))
    }

    fn built(&self, version: &str) -> PathBuf {
        self.work.join("bin").join(version).join(EXE)
    }

    /// Check out `commit` (fetched from origin) in a worktree of its own.
    fn checkout(&self, version: &str, commit: &str) -> Result<PathBuf, String> {
        git(&self.repo, &["fetch", "--quiet", "origin"])?;
        git(&self.repo, &["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .map_err(|_| format!("commit {commit} is not in our repository"))?;
        let wt = self.worktree(version);
        if wt.join(".git").exists() {
            git(&wt, &["checkout", "--quiet", "--detach", "--force", commit])?;
        } else {
            std::fs::create_dir_all(&self.work).map_err(|e| e.to_string())?;
            let _ = git(&self.repo, &["worktree", "prune"]);
            git(&self.repo, &["worktree", "add", "--quiet", "--detach", "--force", &wt.to_string_lossy(), commit])?;
        }
        if git(&wt, &["rev-parse", "HEAD"])? != commit {
            return Err("the worktree is not at the release commit".into());
        }
        Ok(wt)
    }

    /// Build the node in `wt` for this triple, as `version`.
    fn build(&self, wt: &Path, version: &str) -> Result<PathBuf, String> {
        let target_dir = self.work.join("target");
        let out = Command::new(cargo())
            .current_dir(wt)
            .args(["build", "--release", "--locked", "-p", "hyverk-node", "--target", &self.target])
            .env("CARGO_TARGET_DIR", &target_dir)
            .env("HYVERK_VERSION", version)
            .output()
            .map_err(|e| format!("cargo: {e}"))?;
        if !out.status.success() {
            return Err(format!("build failed: {}", last_lines(&String::from_utf8_lossy(&out.stderr), 4)));
        }
        let exe = target_dir.join(&self.target).join("release").join(EXE);
        let reported = Command::new(&exe).arg("version").output().map_err(|e| format!("built node: {e}"))?;
        let reported = String::from_utf8_lossy(&reported.stdout).trim().to_string();
        if reported != version {
            return Err(format!("built node reports {reported:?}, not {version}"));
        }
        let dest = self.built(version);
        std::fs::create_dir_all(dest.parent().expect("has a parent")).map_err(|e| e.to_string())?;
        std::fs::copy(&exe, &dest).map_err(|e| e.to_string())?;
        Ok(dest)
    }

    /// Remove worktrees and binaries of versions other than `keep`.
    fn prune(&self, keep: &[&str]) {
        let Ok(entries) = std::fs::read_dir(&self.work) else { return };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(v) = name.strip_prefix("src-") {
                if !keep.contains(&v) {
                    let _ = git(&self.repo, &["worktree", "remove", "--force", &e.path().to_string_lossy()]);
                }
            }
        }
        if let Ok(bins) = std::fs::read_dir(self.work.join("bin")) {
            for b in bins.flatten() {
                if !keep.contains(&b.file_name().to_string_lossy().as_ref()) {
                    let _ = std::fs::remove_dir_all(b.path());
                }
            }
        }
    }
}

/// `cargo` from PATH, else rustup's default place.
fn cargo() -> PathBuf {
    let on_path = Command::new("cargo").arg("--version").output().is_ok_and(|o| o.status.success());
    if on_path {
        return PathBuf::from("cargo");
    }
    dirs::home_dir().map(|h| h.join(".cargo").join("bin").join(if cfg!(windows) { "cargo.exe" } else { "cargo" })).unwrap_or_else(|| "cargo".into())
}

/// Run the update loop for `src` until `shutdown`.
pub async fn run(rt: Arc<Runtime>, src: SourceInstall, shutdown: CancellationToken) {
    rt.updates.set_mode("source");
    rt.updates.enable();
    let mut wait = Duration::from_secs(5 * 60);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(wait) => {}
            _ = rt.updates.kick.notified() => {}
        }
        wait = CHECK_EVERY;
        match check_and_build(&rt, &src, &shutdown).await {
            Ok(Some(exe)) => {
                info!(exe = %exe.display(), "Restarting into the new build");
                *rt.updates.relaunch.lock().unwrap() = Some(exe);
                rt.shutdown.cancel();
                return;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, "Source update failed; keeping the running build");
                rt.updates.record(None, format!("error: {e}"));
            }
        }
    }
}

async fn check_and_build(rt: &Runtime, src: &SourceInstall, shutdown: &CancellationToken) -> Result<Option<PathBuf>, String> {
    let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(60)).build().map_err(|e| e.to_string())?;
    let m = fetch_manifest(&http).await?;
    let running = crate::VERSION.split('+').next().unwrap_or(crate::VERSION);
    if !release::is_newer(&m.version, running) {
        rt.updates.record(Some(m.version.clone()), "up_to_date".into());
        return Ok(None);
    }
    let Some(commit) = m.source.as_ref().map(|s| s.commit.clone()) else {
        rt.updates.record(Some(m.version.clone()), "up_to_date".into());
        info!(version = %m.version, "A newer release names no source commit");
        return Ok(None);
    };
    rt.updates.record(Some(m.version.clone()), "building".into());
    info!(version = %m.version, %commit, "Building the new release from source");
    let (s, v, c) = (src.clone(), m.version.clone(), commit.clone());
    let exe = tokio::task::spawn_blocking(move || {
        let built = s.built(&v);
        if built.is_file() {
            return Ok(built);
        }
        let wt = s.checkout(&v, &c)?;
        s.build(&wt, &v)
    })
    .await
    .map_err(|e| e.to_string())??;
    rt.updates.record(Some(m.version.clone()), "waiting_for_turn".into());
    wait_for_turn(rt, &m.version, shutdown).await?;
    src.prune(&[&m.version, running]);
    rt.updates.record(Some(m.version.clone()), "restarting".into());
    Ok(Some(exe))
}

/// Hold `<state>/node.lock` for the life of the node. A node another one
/// started (`HYVERK_RESTARTED`) waits up to a minute for it; any other
/// second node refuses to start.
pub async fn single_instance(state_root: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(state_root)?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(state_root.join("node.lock"))?;
    let mut tries = if std::env::var_os("HYVERK_RESTARTED").is_some() { 60 } else { 1 };
    loop {
        tries -= 1;
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::WouldBlock) if tries > 0 => tokio::time::sleep(Duration::from_secs(1)).await,
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::other(format!(
                    "another node runs from {} (node.lock held); not starting a second one",
                    state_root.display()
                )))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Put the new build in place of this one before this process exits.
///
/// Under a supervisor that starts the node again when it exits
/// (`HYVERK_SUPERVISED=1`, e.g. a scheduled task looping on the same
/// path), the new binary replaces the running one at its own path (the
/// running file is renamed aside first, which Windows allows) and nothing
/// else is started: the supervisor brings it up. Without one, the new
/// binary is started detached with this process's arguments.
pub fn relaunch(exe: &Path, log: Option<&Path>) -> std::io::Result<()> {
    if std::env::var("HYVERK_SUPERVISED").is_ok_and(|v| v == "1") {
        let me = std::env::current_exe()?;
        replace_in_place(&me, exe)?;
        return Ok(());
    }
    spawn_detached(exe, log)
}

/// `new` at `path`, the old file kept beside it as `<name>.old`.
pub fn replace_in_place(path: &Path, new: &Path) -> std::io::Result<()> {
    let old = path.with_extension(if cfg!(windows) { "exe.old" } else { "old" });
    let _ = std::fs::remove_file(&old);
    std::fs::rename(path, &old)?;
    if let Err(e) = std::fs::copy(new, path) {
        let _ = std::fs::rename(&old, path);
        return Err(e);
    }
    Ok(())
}

fn spawn_detached(exe: &Path, log: Option<&Path>) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1)).env("HYVERK_RESTARTED", "1").stdin(std::process::Stdio::null());
    match log.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()) {
        Some(f) => {
            let f2 = f.try_clone()?;
            cmd.stdout(f).stderr(f2);
        }
        None => {
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_repository_and_full_commits() {
        assert!(is_our_repo("https://github.com/asimovia/meshkore-llm.git"));
        assert!(is_our_repo("git@github.com:asimovia/meshkore-llm.git"));
        assert!(is_our_repo("https://github.com/asimovia/meshkore-llm/"));
        // Negative controls: a fork, a lookalike, another host.
        assert!(!is_our_repo("https://github.com/someone/meshkore-llm.git"));
        assert!(!is_our_repo("https://github.com/asimovia/meshkore-llm-evil.git"));
        assert!(!is_our_repo("https://gitlab.com/asimovia/meshkore-llm.git"));
        assert!(is_commit(&"a".repeat(40)));
        assert!(!is_commit("abc123"), "a short id could name another commit");
        assert!(!is_commit(&"A".repeat(40)));
        assert!(!is_commit("main"));
    }

    /// The whole path on a real repository: a clone whose origin is a local
    /// bare repo cannot pass for ours (negative control), and a commit that
    /// is not in the repository is refused before anything is built.
    #[test]
    fn checkout_refuses_a_commit_that_is_not_ours() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        let run = |dir: &Path, args: &[&str]| {
            assert!(Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success(), "{args:?}");
        };
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q"]);
        run(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        run(&repo, &["remote", "add", "origin", &repo.to_string_lossy()]);
        let src = SourceInstall { repo: repo.clone(), target: "x".into(), work: d.path().join("work") };
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        assert!(!is_our_repo(&git(&repo, &["remote", "get-url", "origin"]).unwrap()));
        let wt = src.checkout("0.1.99", &head).unwrap();
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).unwrap(), head);
        let err = src.checkout("0.1.98", &"0".repeat(40)).unwrap_err();
        assert!(err.contains("not in our repository"), "{err}");
        src.prune(&[]);
        assert!(!wt.exists());
    }

    /// A second node on the same state dir refuses to start while the
    /// first holds the lock (negative control: once it lets go, it starts).
    #[tokio::test]
    async fn one_node_per_state_dir() {
        let d = tempfile::tempdir().unwrap();
        let first = single_instance(d.path()).await.unwrap();
        let err = single_instance(d.path()).await.unwrap_err();
        assert!(err.to_string().contains("another node"), "{err}");
        drop(first);
        // The lock is released when the file closes; give the OS a moment
        // under a loaded test run (this assertion flaked in full suites).
        let mut again = None;
        for _ in 0..20 {
            if let Ok(f) = single_instance(d.path()).await {
                again = Some(f);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(again.is_some(), "free again once the first node is gone");
    }

    #[test]
    fn replace_in_place_keeps_the_old_beside() {
        let d = tempfile::tempdir().unwrap();
        let cur = d.path().join(EXE);
        let new = d.path().join("new");
        std::fs::write(&cur, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        replace_in_place(&cur, &new).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"new");
        assert_eq!(std::fs::read(cur.with_extension(if cfg!(windows) { "exe.old" } else { "old" })).unwrap(), b"old");
    }
}

//! Files a pool node keeps between runs: its key and the owner's settings.
//!
//! `identity.key` holds the 32-byte Ed25519 secret and is created with mode
//! 0600. Losing it means a new node id (and, once credits exist, starting
//! from zero), so it is written atomically and never rewritten.

use hyverk_pool::identity::NodeKey;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct StateDir {
    root: PathBuf,
}

/// What the owner can change at runtime from the tray app or local API.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub lending: bool,
    pub memory_fraction: f32,
    /// Stop lending while on battery (POOL25). Files written before this
    /// setting existed read as on.
    #[serde(default = "on")]
    pub pause_on_battery: bool,
    /// Also stop lending in Low Power Mode or battery saver. Off unless the
    /// owner turns it on: a machine on mains power keeps lending.
    #[serde(default)]
    pub pause_on_low_power: bool,
    /// Share of the system RAM free at start lent next to a discrete GPU
    /// (POOL28). 0 is off. Ignored on Apple Silicon, whose GPU budget is
    /// already system memory.
    #[serde(default = "default_ram_fraction")]
    pub ram_fraction: f32,
    /// Share of the whole disk the models may take, in %, set in the app
    /// (5 % steps up to 90). 0: pool.toml's `max_disk_gb`, else only the
    /// system's margin bounds it (POOL69).
    #[serde(default)]
    pub disk_pct: u8,
}

fn on() -> bool {
    true
}

fn default_ram_fraction() -> f32 {
    hyverk_pool::budget::DEFAULT_RAM_FRACTION
}

impl StateDir {
    pub fn new(root: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(root.join("logs"))?;
        Ok(Self { root })
    }

    pub fn default_root() -> PathBuf {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".hyverk")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn models(&self) -> PathBuf {
        self.root.join("models")
    }

    pub fn load_or_create_key(&self) -> std::io::Result<NodeKey> {
        let path = self.root.join("identity.key");
        match std::fs::read(&path) {
            Ok(bytes) => NodeKey::from_secret(&bytes).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = NodeKey::generate();
                write_private_atomic(&path, &key.secret_bytes())?;
                Ok(key)
            }
            Err(e) => Err(e),
        }
    }

    /// Saved settings, or `defaults` on first run or unreadable file.
    /// The owner's settings, saved on every change. Missing file: the
    /// defaults. A file that cannot be read is logged, never silently reset.
    pub fn load_settings(&self, defaults: Settings) -> Settings {
        let path = self.settings_path();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(path = %path.display(), "No saved settings yet; using the defaults");
                return defaults;
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "Cannot read the saved settings; using the defaults");
                return defaults;
            }
        };
        match serde_json::from_slice::<Settings>(&bytes) {
            Ok(s) => {
                tracing::info!(path = %path.display(), lending = s.lending, memory_fraction = s.memory_fraction, "Settings loaded");
                s
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "Saved settings are not valid; using the defaults");
                defaults
            }
        }
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?;
        write_atomic(&self.settings_path(), &json)
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("pool_settings.json")
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_created_once_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDir::new(dir.path().to_path_buf()).unwrap();
        let a = s.load_or_create_key().unwrap();
        let b = s.load_or_create_key().unwrap();
        assert_eq!(a.node_id(), b.node_id());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("identity.key")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn settings_round_trip_and_default_on_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDir::new(dir.path().to_path_buf()).unwrap();
        let d = Settings { lending: true, memory_fraction: 0.5, pause_on_battery: true, pause_on_low_power: false, ram_fraction: 0.5, disk_pct: 0 };
        assert_eq!(s.load_settings(d), d);
        let changed = Settings { lending: false, memory_fraction: 0.3, pause_on_battery: false, pause_on_low_power: false, ram_fraction: 0.0, disk_pct: 0 };
        s.save_settings(&changed).unwrap();
        assert_eq!(s.load_settings(d), changed);
        std::fs::write(dir.path().join("pool_settings.json"), b"{not json").unwrap();
        assert_eq!(s.load_settings(d), d);
    }

    #[test]
    fn old_settings_file_pauses_on_battery() {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDir::new(dir.path().to_path_buf()).unwrap();
        std::fs::write(dir.path().join("pool_settings.json"), br#"{"lending":true,"memory_fraction":0.5}"#).unwrap();
        let d = Settings { lending: false, memory_fraction: 0.2, pause_on_battery: false, pause_on_low_power: false, ram_fraction: 0.0, disk_pct: 0 };
        assert_eq!(
            s.load_settings(d),
            Settings { lending: true, memory_fraction: 0.5, pause_on_battery: true, pause_on_low_power: false, ram_fraction: 0.5, disk_pct: 0 },
            "a file written before RAM lending lends half the free RAM"
        );
    }
}

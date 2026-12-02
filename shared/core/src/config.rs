// @llm-context: .meshkore/docs/architecture/overview.md
// @llm-depends: hyverk-coordinator/src/main.rs, hyverk-node/src/main.rs

use serde::Deserialize;
use std::path::PathBuf;

/// Every table and key is optional; a pool node needs only `[node.pool]
/// enabled = true` and `node.coordinator_url`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct HyverkConfig {
    pub mode: Mode,
    pub node: NodeConfig,
    pub coordinator: CoordinatorConfig,
    pub synthesis: SynthesisConfig,
}

/// Synthesis configuration — opt-in, node contributes to dataset generation
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SynthesisConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_target_per_hour")]
    pub target_per_hour: u32,
    #[serde(default)]
    pub enable_refinement: bool,
    #[serde(default)]
    pub coordinator_url: String,
    #[serde(default)]
    pub providers: Vec<SynthesisProviderConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SynthesisProviderConfig {
    pub name: String,
    pub api_key: String,
    #[serde(default)]
    pub model: String,
    pub rpm_limit: Option<u32>,
    pub rpd_limit: Option<u32>,
}

fn default_target_per_hour() -> u32 { 50 }

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Node,
    Coordinator,
    Both,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    pub name: String,
    pub coordinator_url: String,
    pub models_dir: PathBuf,
    pub max_concurrent_tasks: u32,
    pub poll_interval_ms: u64,
    pub hardware_info: String,
    #[serde(default)]
    pub pool: NodePoolConfig,
}

/// `[node.pool]`: run the node as a member of the shared LLM pool.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NodePoolConfig {
    /// Pool mode replaces the legacy Qwen2 worker when enabled.
    pub enabled: bool,
    /// Lend memory and compute at start-up. Spending credits only needs the
    /// node running, not lending.
    pub lend: bool,
    /// Lending set on the command line (`--lend`, `--no-lend`). It wins over
    /// the choice saved in `pool_settings.json` and is saved in its place;
    /// unset, the saved choice stands and `lend` only applies on a first
    /// start. Not read from `pool.toml`.
    #[serde(skip)]
    pub lend_flag: Option<bool>,
    /// Share of accelerator memory lent to the pool, 0.1 to 0.9.
    pub memory_fraction: f32,
    /// Stop lending on battery or in a power-saving mode. Unset keeps the
    /// saved setting, which starts on; set, it overrides it at start.
    pub pause_on_battery: Option<bool>,
    /// Also pause in Low Power Mode / battery saver. `None` keeps the saved
    /// choice (off by default).
    #[serde(default)]
    pub pause_on_low_power: Option<bool>,
    /// Local OpenAI-compatible endpoint, bound to 127.0.0.1 only.
    pub local_api_port: u16,
    /// Directory with `llama-server` and `ggml-rpc-server`. Defaults to PATH.
    pub engine_dir: Option<PathBuf>,
    /// How other members reach this machine's engine. `relay` (default):
    /// engines listen on loopback and traffic goes through signed links via
    /// the hub, which works anywhere. `direct`: the RPC server listens on
    /// `advertise_host` in plain text, for a trusted LAN only.
    pub transport: PoolTransport,
    /// Address for `direct` transport. Detected from the route to the hub
    /// when unset.
    pub advertise_host: Option<String>,
    /// Local engine ports. Loopback only unless `transport = "direct"`.
    pub rpc_port: u16,
    pub head_port: u16,
    /// Use an existing file for a catalog entry, keyed by catalog file name.
    pub model_files: std::collections::HashMap<String, PathBuf>,
    /// Identity, settings and engine logs. Defaults to `~/.hyverk`; set it to
    /// run two nodes on one machine.
    pub state_dir: Option<PathBuf>,
    /// Download models only from data.meshkore.com, never from a fallback
    /// (on by default since POOL36: a fresh node fetches from our mirror
    /// only). `false` lets a node fall back to the catalog's other sources
    /// when the mirror cannot be reached.
    pub own_sources_only: bool,
    /// The wallet this node earns credits into (POOL47): `mkw_` and the
    /// wallet's public key. Unset, the node earns into its own key. Only
    /// the public id goes here; a wallet's secret never belongs on a
    /// machine that lends.
    pub wallet: Option<String>,
    /// Most disk the models may take, in GB (`max_disk_gb` in pool.toml).
    /// Unset: no cap but the disk's own free space. The app's setting, when
    /// the owner sets one, wins over this.
    pub max_disk_gb: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PoolTransport {
    #[default]
    Relay,
    Direct,
}

impl Default for NodePoolConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            lend: true,
            lend_flag: None,
            memory_fraction: 0.5,
            pause_on_battery: None,
            pause_on_low_power: None,
            local_api_port: 17080,
            engine_dir: None,
            transport: PoolTransport::Relay,
            advertise_host: None,
            rpc_port: 50052,
            head_port: 18200,
            model_files: Default::default(),
            state_dir: None,
            own_sources_only: true,
            wallet: None,
            max_disk_gb: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CoordinatorConfig {
    pub grpc_port: u16,
    pub http_port: u16,
    pub bind_addr: String,
    pub heartbeat_timeout_secs: u64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            name: "hyverk-node".to_string(),
            coordinator_url: "http://127.0.0.1:17001".to_string(),
            models_dir: default_models_dir(),
            max_concurrent_tasks: 1,
            poll_interval_ms: 1000,
            hardware_info: String::new(),
            pool: NodePoolConfig::default(),
        }
    }
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            grpc_port: 17001,
            http_port: 17000,
            bind_addr: "0.0.0.0".to_string(),
            heartbeat_timeout_secs: 30,
        }
    }
}

impl Default for HyverkConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Node,
            node: NodeConfig::default(),
            coordinator: CoordinatorConfig::default(),
            synthesis: SynthesisConfig::default(),
        }
    }
}

fn default_models_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".hyverk")
        .join("models")
}

/// Return a stable node identity for this machine.
///
/// Reads `~/.hyverk/node_id` if it exists; otherwise derives one from the
/// OS hostname, sanitises it, writes it to that file, and returns it.
/// The config.toml `node.name` field is ignored for identity purposes —
/// this prevents duplicate registrations when operators run multiple sessions
/// or change their config name.
pub fn stable_node_id() -> String {
    let id_path = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".hyverk")
        .join("node_id");

    if let Ok(contents) = std::fs::read_to_string(&id_path) {
        let id = contents.trim().to_string();
        if !id.is_empty() {
            return id;
        }
    }

    // Derive from hostname: lowercase, non-alphanumeric → '-', collapse runs, strip edges.
    let raw = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "node".to_string());
    let mut id: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    // Collapse consecutive dashes and trim them
    while id.contains("--") {
        id = id.replace("--", "-");
    }
    let id = id.trim_matches('-').to_string();
    let id = if id.is_empty() { "node".to_string() } else { id };

    if let Some(parent) = id_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&id_path, &id);
    id
}

/// Expand ~ to home directory in paths.
fn expand_tilde(path: &PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if s.starts_with("~/") || s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.join(s.strip_prefix("~/").unwrap_or(""));
        }
    }
    path.clone()
}

pub fn load_config(path: &str) -> Result<HyverkConfig, crate::error::HyverkError> {
    load(path, false)
}

/// Same as [`load_config`] with `node.pool.enabled` forced on, for
/// `hyverk-node pool`, where a settings file need not repeat it.
pub fn load_pool_config(path: &str) -> Result<HyverkConfig, crate::error::HyverkError> {
    load(path, true)
}

fn load(path: &str, pool_mode: bool) -> Result<HyverkConfig, crate::error::HyverkError> {
    let contents = std::fs::read_to_string(path)
        .map_err(|e| crate::error::HyverkError::Config(format!("Failed to read {path}: {e}")))?;
    let mut config: HyverkConfig = toml::from_str(&contents)
        .map_err(|e| crate::error::HyverkError::Config(format!("Failed to parse config: {e}")))?;
    config.node.pool.enabled |= pool_mode;

    // Expand tilde in paths
    config.node.models_dir = expand_tilde(&config.node.models_dir);
    let pool = &mut config.node.pool;
    pool.engine_dir = pool.engine_dir.as_ref().map(expand_tilde);
    pool.state_dir = pool.state_dir.as_ref().map(expand_tilde);
    for path in pool.model_files.values_mut() {
        *path = expand_tilde(path);
    }

    // Legacy mode keys registrations on the name, so it is pinned to the stable
    // machine ID (~/.hyverk/node_id). Pool mode keys on the Ed25519 identity and
    // keeps the configured name as a display label.
    if !config.node.pool.enabled {
        config.node.name = stable_node_id();
    }

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_pool_config_parses() {
        let c: HyverkConfig = toml::from_str(
            "[node]\nname = \"studio\"\ncoordinator_url = \"https://llm.meshkore.com\"\n\
             [node.pool]\nenabled = true\nmemory_fraction = 0.6\n",
        )
        .unwrap();
        assert_eq!(c.mode, Mode::Node);
        assert!(c.node.pool.enabled);
        assert_eq!(c.node.pool.transport, PoolTransport::Relay);
        assert_eq!(c.node.pool.local_api_port, 17080);
        assert_eq!(c.node.max_concurrent_tasks, 1);
        assert_eq!(c.coordinator.http_port, 17000);
        assert!(toml::from_str::<HyverkConfig>("[node.pool]\ntransport = \"udp\"\n").is_err());
    }
}

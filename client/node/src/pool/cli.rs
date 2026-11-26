//! `hyverk-node pool`: start a pool node with no config file.
//!
//! This is what the desktop app and the installers run. Settings come from,
//! highest first: flags, `HYVERK_HUB`, `<state dir>/pool.toml` when present,
//! then defaults (public hub, host name as label, engines beside the
//! executable). Lending and the memory share live in `pool_settings.json`
//! and are changed through the local API, not here.

use super::state::StateDir;
use hyverk_core::config::{load_pool_config, NodeConfig};
use std::path::PathBuf;

pub const DEFAULT_HUB: &str = "https://llm.meshkore.com";

pub const USAGE: &str = "\
Usage: hyverk-node pool [options]

Join the Hyverk LLM pool. Lends memory and serves the local API on
http://127.0.0.1:17080.

Options:
  --hub URL          Pool hub (default https://llm.meshkore.com, or HYVERK_HUB)
  --name NAME        Label on the dashboard (default: host name)
  --state-dir DIR    Identity key, settings, models, logs (default ~/.hyverk,
                     or HYVERK_STATE_DIR)
  --engine-dir DIR   Folder with llama-server and ggml-rpc-server
  --api-port PORT    Local API port (default 17080)
  --wallet ID        Wallet this node earns credits into: mkw_ and 64 hex
                     characters, a public id (or HYVERK_WALLET). Without
                     it the node earns into its own key
  --lend, --no-lend  Switch lending on or off now (saved). Without either,
                     the saved choice stands; a first start does not lend
  --pause-on-battery on|off
                     Stop lending while on battery (default on; saved)
  --pause-on-low-power on|off
                     Also stop in Low Power Mode or battery saver
                     (default off; saved)
  -h, --help         Show this help

A <state-dir>/pool.toml, when present, is read first; flags override it.
pool_settings.json keeps the last lending choice; a flag on the command line
replaces it, a pool.toml `lend` only sets the first start.";

#[derive(Debug, Default, PartialEq)]
pub struct PoolArgs {
    pub hub: Option<String>,
    pub name: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub engine_dir: Option<PathBuf>,
    pub api_port: Option<u16>,
    pub wallet: Option<String>,
    /// `--lend` / `--no-lend`: `None` keeps the saved choice.
    pub lend: Option<bool>,
    pub pause_on_battery: Option<bool>,
    pub pause_on_low_power: Option<bool>,
    pub help: bool,
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<PoolArgs, String> {
    let mut out = PoolArgs::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next()).ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--hub" => out.hub = Some(value()?),
            "--name" => out.name = Some(value()?),
            "--state-dir" => out.state_dir = Some(PathBuf::from(value()?)),
            "--engine-dir" => out.engine_dir = Some(PathBuf::from(value()?)),
            "--wallet" => out.wallet = Some(value()?),
            "--api-port" => out.api_port = Some(value()?.parse().map_err(|_| "--api-port must be a port number")?),
            "--lend" => {
                out.lend = Some(match inline.as_deref() {
                    None | Some("on" | "true" | "yes" | "1") => true,
                    Some("off" | "false" | "no" | "0") => false,
                    _ => return Err("--lend takes on or off".into()),
                })
            }
            "--no-lend" => out.lend = Some(false),
            "--pause-on-battery" => {
                out.pause_on_battery = Some(match value()?.as_str() {
                    "on" | "true" | "yes" | "1" => true,
                    "off" | "false" | "no" | "0" => false,
                    _ => return Err("--pause-on-battery takes on or off".into()),
                })
            }
            "--pause-on-low-power" => {
                out.pause_on_low_power = Some(match value()?.as_str() {
                    "on" | "true" | "yes" | "1" => true,
                    "off" | "false" | "no" | "0" => false,
                    _ => return Err("--pause-on-low-power takes on or off".into()),
                })
            }
            "-h" | "--help" => out.help = true,
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    Ok(out)
}

/// Build the node config for `hyverk-node pool`. `env_hub` and `env_state`
/// are `HYVERK_HUB` and `HYVERK_STATE_DIR`, which reach the node through the
/// desktop app, where there are no flags to pass.
pub fn node_config(args: &PoolArgs, env_hub: Option<String>, env_state: Option<String>) -> Result<NodeConfig, String> {
    let state_root = args
        .state_dir
        .clone()
        .or_else(|| env_state.filter(|s| !s.is_empty()).map(PathBuf::from))
        .unwrap_or_else(StateDir::default_root);
    let file = state_root.join("pool.toml");
    // An installed app must not start lending memory, and downloading
    // models, before its owner says so.
    let mut node = if file.is_file() {
        load_pool_config(&file.to_string_lossy()).map_err(|e| e.to_string())?.node
    } else {
        let mut n = NodeConfig::default();
        n.pool.lend = false;
        n
    };
    if let Some(l) = args.lend {
        node.pool.lend = l;
        node.pool.lend_flag = Some(l);
    }
    let file_hub = (node.coordinator_url != NodeConfig::default().coordinator_url).then(|| node.coordinator_url.clone());
    node.coordinator_url = args
        .hub
        .clone()
        .or(env_hub.filter(|h| !h.is_empty()))
        .or(file_hub)
        .unwrap_or_else(|| DEFAULT_HUB.to_string());
    if let Some(name) = &args.name {
        node.name = name.clone();
    } else if node.name == NodeConfig::default().name {
        node.name = host_label();
    }
    node.pool.enabled = true;
    node.pool.state_dir = Some(state_root);
    if let Some(d) = &args.engine_dir {
        node.pool.engine_dir = Some(d.clone());
    }
    if let Some(p) = args.api_port {
        node.pool.local_api_port = p;
    }
    // Flag, then HYVERK_WALLET (the desktop app has no flags), then pool.toml.
    let wallet = args.wallet.clone().or_else(|| std::env::var("HYVERK_WALLET").ok().filter(|w| !w.trim().is_empty())).or(node.pool.wallet.take());
    node.pool.wallet = match wallet {
        Some(w) => Some(wallet_id(&w)?),
        None => None,
    };
    if args.pause_on_low_power.is_some() {
        node.pool.pause_on_low_power = args.pause_on_low_power;
    }
    if args.pause_on_battery.is_some() {
        node.pool.pause_on_battery = args.pause_on_battery;
    }
    Ok(node)
}

/// A wallet setting as the hub wants it: `mkw_` and the public key in hex.
/// A secret pasted here by mistake is refused with a message that says so,
/// instead of being sent to the hub in a hello.
pub fn wallet_id(s: &str) -> Result<String, String> {
    let s = s.trim();
    if s.starts_with("mkwsec_") {
        return Err("wallet: that is a wallet SECRET. A node only needs the public id (mkw_...). Remove the secret from this machine.".into());
    }
    let hex_part = s.strip_prefix("mkw_").ok_or("wallet must be a public wallet id: mkw_ and 64 hex characters")?;
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("wallet must be a public wallet id: mkw_ and 64 hex characters".into());
    }
    Ok(format!("mkw_{}", hex_part.to_ascii_lowercase()))
}

/// Host name cut to the hub's 48 character limit.
fn host_label() -> String {
    let name = sysinfo::System::host_name().unwrap_or_default();
    let name: String = name.trim_end_matches(".local").chars().filter(|c| !c.is_control()).take(48).collect();
    if name.is_empty() {
        "hyverk-node".into()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// POOL47: only a public wallet id is ever taken. Negative controls: a
    /// secret, a bare key and a short id are refused.
    #[test]
    fn wallet_setting_takes_a_public_id_and_refuses_a_secret() {
        let hex64 = "AB".repeat(32);
        assert_eq!(wallet_id(&format!(" mkw_{hex64} ")), Ok(format!("mkw_{}", hex64.to_lowercase())));
        assert!(wallet_id(&format!("mkwsec_{hex64}")).unwrap_err().contains("SECRET"));
        assert!(wallet_id(&hex64).is_err(), "a bare key could be a secret: refused");
        assert!(wallet_id("mkw_abcd").is_err());
        let a = parse_args(["--wallet".to_string(), format!("mkw_{hex64}")]).unwrap();
        let c = node_config(&a, None, Some(std::env::temp_dir().join("hyverk-wallet-test").to_string_lossy().into())).unwrap();
        assert_eq!(c.pool.wallet, Some(format!("mkw_{}", hex64.to_lowercase())));
        let bad = parse_args(["--wallet".to_string(), format!("mkwsec_{hex64}")]).unwrap();
        assert!(node_config(&bad, None, Some(std::env::temp_dir().join("hyverk-wallet-test").to_string_lossy().into())).is_err());
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_flags_in_both_forms() {
        let a = parse_args(args(&["--hub", "http://h:8080", "--name=studio", "--api-port", "17081"])).unwrap();
        assert_eq!(a.hub.as_deref(), Some("http://h:8080"));
        assert_eq!(a.name.as_deref(), Some("studio"));
        assert_eq!(a.api_port, Some(17081));
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--hub"])).is_err());
        assert!(parse_args(args(&["--help"])).unwrap().help);
        assert_eq!(parse_args(args(&[])).unwrap().pause_on_battery, None);
        assert_eq!(parse_args(args(&["--pause-on-battery", "off"])).unwrap().pause_on_battery, Some(false));
        assert_eq!(parse_args(args(&["--pause-on-battery=on"])).unwrap().pause_on_battery, Some(true));
        assert_eq!(parse_args(args(&["--pause-on-low-power", "on"])).unwrap().pause_on_low_power, Some(true));
        assert!(parse_args(args(&["--pause-on-low-power", "maybe"])).is_err());
        assert!(parse_args(args(&["--pause-on-battery", "maybe"])).is_err());
        assert_eq!(parse_args(args(&[])).unwrap().lend, None);
        assert_eq!(parse_args(args(&["--lend"])).unwrap().lend, Some(true));
        assert_eq!(parse_args(args(&["--lend=off"])).unwrap().lend, Some(false));
        assert_eq!(parse_args(args(&["--no-lend"])).unwrap().lend, Some(false));
        assert!(parse_args(args(&["--lend=maybe"])).is_err());
    }

    #[test]
    fn defaults_then_file_then_env_then_flags() {
        let dir = tempfile::tempdir().unwrap();
        let base = PoolArgs { state_dir: Some(dir.path().to_path_buf()), ..Default::default() };

        let c = node_config(&base, None, None).unwrap();
        assert!(c.pool.enabled);
        assert!(!c.pool.lend);
        assert_eq!(c.pool.pause_on_battery, None, "no flag keeps the saved choice");
        let keep = PoolArgs { pause_on_battery: Some(false), state_dir: base.state_dir.clone(), ..Default::default() };
        assert_eq!(node_config(&keep, None, None).unwrap().pool.pause_on_battery, Some(false));
        assert_eq!(c.pool.lend_flag, None, "no flag keeps the saved lending choice");
        let lend = PoolArgs { lend: Some(true), state_dir: base.state_dir.clone(), ..Default::default() };
        let c2 = node_config(&lend, None, None).unwrap();
        assert!(c2.pool.lend && c2.pool.lend_flag == Some(true));
        let off = PoolArgs { lend: Some(false), state_dir: base.state_dir.clone(), ..Default::default() };
        assert_eq!(node_config(&off, None, None).unwrap().pool.lend_flag, Some(false));
        let from_env = node_config(&PoolArgs::default(), None, Some(dir.path().display().to_string())).unwrap();
        assert_eq!(from_env.pool.state_dir.as_deref(), Some(dir.path()));
        assert_eq!(c.coordinator_url, DEFAULT_HUB);
        assert!(!c.name.is_empty() && c.name.chars().count() <= 48);
        assert_eq!(c.pool.state_dir.as_deref(), Some(dir.path()));

        std::fs::write(
            dir.path().join("pool.toml"),
            "[node]\nname = \"from-file\"\ncoordinator_url = \"http://file:1\"\n[node.pool]\nmemory_fraction = 0.8\nown_sources_only = true\n",
        )
        .unwrap();
        let c = node_config(&base, None, None).unwrap();
        assert_eq!((c.name.as_str(), c.coordinator_url.as_str()), ("from-file", "http://file:1"));
        assert_eq!(c.pool.memory_fraction, 0.8);
        assert!(c.pool.own_sources_only, "a managed machine opts out of fallbacks in pool.toml");
        assert_eq!(node_config(&base, Some("http://env:2".into()), None).unwrap().coordinator_url, "http://env:2");

        let flags = PoolArgs { hub: Some("http://flag:3".into()), name: Some("flag".into()), ..base };
        let c = node_config(&flags, Some("http://env:2".into()), None).unwrap();
        assert_eq!((c.name.as_str(), c.coordinator_url.as_str()), ("flag", "http://flag:3"));
    }
}

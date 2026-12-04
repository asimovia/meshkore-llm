//! What this machine has: memory, accelerator, and the address other pool
//! members can reach it on.

use hyverk_pool::budget::{Accelerator, HostMemory};
use hyverk_pool::MIB;
use std::net::IpAddr;

pub fn detect() -> HostMemory {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let total_ram_bytes = sys.total_memory();
    HostMemory { total_ram_bytes, accelerator: detect_accelerator() }
}

/// What the machine is, for the public monitor: chip or GPU model, CPU,
/// cores and OS version. No host name, user name or path is read.
pub fn caps(disk_free_bytes: Option<u64>, free_ram_bytes: Option<u64>) -> hyverk_pool::protocol::HostCaps {
    let mut sys = sysinfo::System::new();
    sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
    let cpu = sys.cpus().first().map(|c| c.brand().trim().to_string()).filter(|b| !b.is_empty());
    let gpu = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // On Apple silicon the CPU brand is the chip: "Apple M5 Pro".
        cpu.clone()
    } else {
        nvidia_gpu_name()
    };
    hyverk_pool::protocol::HostCaps {
        gpu,
        cpu,
        cpu_cores: sys.physical_core_count().map(|c| c as u32),
        os_version: sysinfo::System::long_os_version(),
        disk_free_bytes,
        free_ram_bytes,
        share_only_head: None,
        engine_build: None,
    }
    .sanitized()
}

/// Name of the first NVIDIA GPU, from `nvidia-smi`.
fn nvidia_gpu_name() -> Option<String> {
    let out = std::process::Command::new("nvidia-smi").args(["--query-gpu=name", "--format=csv,noheader"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).lines().next().map(|l| l.trim().to_string()).filter(|l| !l.is_empty())
}

/// System RAM free right now (what the OS could hand out without swapping).
pub fn free_ram_bytes() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.available_memory()
}

fn detect_accelerator() -> Accelerator {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Accelerator::AppleUnified;
    }
    nvidia_vram_bytes().map_or(Accelerator::None, |vram_bytes| Accelerator::Cuda { vram_bytes })
}

/// Memory of the first NVIDIA GPU, from `nvidia-smi`. Only device 0 is used:
/// the engine is started on `CUDA0`.
fn nvidia_vram_bytes() -> Option<u64> {
    let out = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_nvidia_smi_mib(&String::from_utf8_lossy(&out.stdout))
}

fn parse_nvidia_smi_mib(stdout: &str) -> Option<u64> {
    stdout.lines().next()?.trim().parse::<u64>().ok().map(|mib| mib * MIB)
}

/// A device as the bundled llama.cpp build reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineDevice {
    pub name: String,
    pub total_bytes: u64,
}

/// Ask the engine build which devices it can drive. This is what decides
/// the device name (`MTL0`, `CUDA0`, `Vulkan0`) and, for GPUs that
/// `nvidia-smi` does not cover, their memory.
pub async fn probe_devices(server: &std::path::Path) -> Vec<EngineDevice> {
    let mut cmd = tokio::process::Command::new(server);
    cmd.arg("--list-devices").stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    match tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await {
        Ok(Ok(out)) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            parse_devices(&text)
        }
        _ => Vec::new(),
    }
}

/// Parse `llama-server --list-devices`: lines like
/// `  MTL0: Apple M5 Pro (38338 MiB, 38337 MiB free)`.
pub fn parse_devices(text: &str) -> Vec<EngineDevice> {
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(": ")?;
            if name.is_empty() || name.contains(char::is_whitespace) {
                return None;
            }
            let mib = rest.rsplit_once('(')?.1.split_whitespace().next()?.parse::<u64>().ok()?;
            Some(EngineDevice { name: name.to_string(), total_bytes: mib * MIB })
        })
        .collect()
}

/// First GPU in the list; CPU and BLAS entries do not count.
pub fn pick_gpu(devices: Vec<EngineDevice>) -> Option<EngineDevice> {
    devices
        .into_iter()
        .find(|d| d.total_bytes > 0 && !d.name.to_ascii_uppercase().starts_with("CPU") && d.name != "BLAS")
}

/// llama.cpp name of the device the engine runs on, when the engine could
/// not be asked.
pub fn engine_device(acc: Accelerator) -> Option<&'static str> {
    match acc {
        Accelerator::AppleUnified => Some("MTL0"),
        Accelerator::Cuda { .. } => Some("CUDA0"),
        Accelerator::None => None,
    }
}

/// The local address the OS would use to reach the coordinator. On a LAN
/// that is the interface the other members share with us. No packet is
/// sent: connecting a UDP socket only selects a route.
pub async fn detect_advertise_host(coordinator_url: &str) -> Option<IpAddr> {
    let url = reqwest::Url::parse(coordinator_url).ok()?;
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    let target = tokio::net::lookup_host((host, port)).await.ok()?.next()?;
    let bind = if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let sock = tokio::net::UdpSocket::bind(bind).await.ok()?;
    sock.connect(target).await.ok()?;
    Some(sock.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// POOL42: what this machine tells the monitor is short text and no
    /// path. Negative control: the free disk passed in comes back as is.
    #[test]
    fn caps_are_short_and_carry_no_path() {
        let c = caps(Some(42), Some(7));
        assert_eq!(c.disk_free_bytes, Some(42));
        for v in [&c.gpu, &c.cpu, &c.os_version].into_iter().flatten() {
            assert!(v.chars().count() <= 64, "{v}");
            assert!(!v.contains('/') && !v.contains('\\'), "no path: {v}");
        }
    }

    #[test]
    fn parses_nvidia_smi_output() {
        assert_eq!(parse_nvidia_smi_mib("8188\n"), Some(8188 * MIB));
        assert_eq!(parse_nvidia_smi_mib(" 24576 \n8188\n"), Some(24576 * MIB));
        assert_eq!(parse_nvidia_smi_mib("[N/A]"), None);
        assert_eq!(parse_nvidia_smi_mib(""), None);
    }

    #[test]
    fn parses_engine_device_list() {
        let mac = "Available devices:\n  MTL0: Apple M5 Pro (38338 MiB, 38337 MiB free)\n  BLAS: Accelerate (0 MiB, 0 MiB free)\n";
        let devs = parse_devices(mac);
        assert_eq!(devs.len(), 2);
        assert_eq!(pick_gpu(devs), Some(EngineDevice { name: "MTL0".into(), total_bytes: 38338 * MIB }));
        let win = "ggml_vulkan: Found 1 Vulkan devices:\nAvailable devices:\n  Vulkan0: NVIDIA GeForce RTX 4060 (8188 MiB, 7900 MiB free)\n";
        assert_eq!(pick_gpu(parse_devices(win)).unwrap().name, "Vulkan0");
        assert_eq!(pick_gpu(parse_devices("Available devices:\n  CPU: x (32000 MiB, 1 MiB free)\n")), None);
    }

    #[test]
    fn detects_some_memory() {
        assert!(detect().total_ram_bytes > 0);
    }

    #[tokio::test]
    async fn loopback_coordinator_advertises_loopback() {
        let ip = detect_advertise_host("http://127.0.0.1:17000").await.unwrap();
        assert!(ip.is_loopback());
    }
}

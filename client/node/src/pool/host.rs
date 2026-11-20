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

/// llama.cpp name of the device the engine runs on.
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

    #[test]
    fn parses_nvidia_smi_output() {
        assert_eq!(parse_nvidia_smi_mib("8188\n"), Some(8188 * MIB));
        assert_eq!(parse_nvidia_smi_mib(" 24576 \n8188\n"), Some(24576 * MIB));
        assert_eq!(parse_nvidia_smi_mib("[N/A]"), None);
        assert_eq!(parse_nvidia_smi_mib(""), None);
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

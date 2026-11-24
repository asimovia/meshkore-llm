//! How much memory a host lends to the pool.
//!
//! The owner picks a fraction (default 50%). The budget is that fraction of
//! the memory the accelerator can address, minus a fixed allowance for the
//! engine's own buffers, and never above what the driver lets one process
//! wire. The result is what placement may put on the node; the engine is
//! started with the same number as its hard limit.

use serde::{Deserialize, Serialize};

use crate::{GIB, MIB};

pub const DEFAULT_FRACTION: f32 = 0.5;
pub const MIN_FRACTION: f32 = 0.1;
pub const MAX_FRACTION: f32 = 0.9;

/// macOS lets one process wire roughly three quarters of unified memory for
/// Metal on machines with more than 36 GB; smaller machines get less.
const APPLE_WIRED_NUM: u64 = 3;
const APPLE_WIRED_DEN: u64 = 4;
/// Command buffers, compute graph scratch and the engine process itself.
const APPLE_ENGINE_OVERHEAD: u64 = GIB;
/// CUDA context, cuBLAS workspace and graph scratch.
const CUDA_ENGINE_OVERHEAD: u64 = 512 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Accelerator {
    /// Apple Silicon: GPU and CPU share `total_ram`.
    AppleUnified,
    /// Discrete NVIDIA GPU with its own memory.
    Cuda { vram_bytes: u64 },
    /// No supported accelerator. CPU-only nodes do not hold layers: one
    /// CPU stage would set the speed of every request routed through it.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMemory {
    pub total_ram_bytes: u64,
    pub accelerator: Accelerator,
}

/// Clamp a user-supplied fraction into the supported range. NaN falls back to
/// the default so a corrupt config never lends everything.
pub fn clamp_fraction(fraction: f32) -> f32 {
    if fraction.is_nan() {
        return DEFAULT_FRACTION;
    }
    fraction.clamp(MIN_FRACTION, MAX_FRACTION)
}

/// Bytes of model weights and KV cache this host may hold.
pub fn lend_budget(host: &HostMemory, fraction: f32) -> u64 {
    let fraction = clamp_fraction(fraction) as f64;
    match host.accelerator {
        Accelerator::AppleUnified => {
            let wired_cap = host.total_ram_bytes / APPLE_WIRED_DEN * APPLE_WIRED_NUM;
            let wanted = (host.total_ram_bytes as f64 * fraction) as u64;
            wanted.min(wired_cap).saturating_sub(APPLE_ENGINE_OVERHEAD)
        }
        Accelerator::Cuda { vram_bytes } => {
            let wanted = (vram_bytes as f64 * fraction) as u64;
            wanted.saturating_sub(CUDA_ENGINE_OVERHEAD)
        }
        Accelerator::None => 0,
    }
}

/// Default share of free system RAM a discrete-GPU machine lends on top of
/// its video memory (POOL28). 0 turns RAM lending off.
pub const DEFAULT_RAM_FRACTION: f32 = 0.5;
pub const MAX_RAM_FRACTION: f32 = 0.9;
/// RAM the owner keeps free whatever the fraction: the OS and the apps
/// they open after the node started.
pub const RAM_KEEP_FREE: u64 = 8 * GIB;
/// CPU compute buffers of the RPC server for its share.
const CPU_ENGINE_OVERHEAD: u64 = 512 * MIB;
/// Below this a CPU share is not worth one more device on the route.
pub const MIN_RAM_LEND: u64 = 2 * GIB;

/// RAM fraction from a user setting: NaN or negative is off, never more
/// than [`MAX_RAM_FRACTION`].
pub fn clamp_ram_fraction(fraction: f32) -> f32 {
    if fraction.is_nan() || fraction <= 0.0 {
        return 0.0;
    }
    fraction.min(MAX_RAM_FRACTION)
}

/// System RAM a host lends next to its GPU (POOL28). Only machines with a
/// discrete GPU: on Apple Silicon the GPU budget already is system memory,
/// and a CPU-only machine does not hold layers. `free_ram_bytes` is what
/// was free when the node started, so the owner's open apps are never
/// counted; whatever the fraction, [`RAM_KEEP_FREE`] stays free.
pub fn ram_lend_budget(host: &HostMemory, free_ram_bytes: u64, fraction: f32) -> u64 {
    if !matches!(host.accelerator, Accelerator::Cuda { .. }) {
        return 0;
    }
    let fraction = clamp_ram_fraction(fraction) as f64;
    let free = free_ram_bytes.min(host.total_ram_bytes);
    let wanted = (free as f64 * fraction) as u64;
    let lend = wanted.min(free.saturating_sub(RAM_KEEP_FREE)).saturating_sub(CPU_ENGINE_OVERHEAD);
    if lend < MIN_RAM_LEND {
        0
    } else {
        lend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(gib: u64) -> HostMemory {
        HostMemory { total_ram_bytes: gib * GIB, accelerator: Accelerator::AppleUnified }
    }

    #[test]
    fn mac_48_at_half_lends_23_gib() {
        assert_eq!(lend_budget(&mac(48), 0.5), 23 * GIB);
    }

    #[test]
    fn mac_fraction_is_capped_by_wired_limit() {
        // 90% asked, 75% is what Metal can wire.
        assert_eq!(lend_budget(&mac(48), 0.9), 36 * GIB - GIB);
    }

    #[test]
    fn rtx_4060_at_half() {
        let host = HostMemory {
            total_ram_bytes: 32 * GIB,
            accelerator: Accelerator::Cuda { vram_bytes: 8 * GIB },
        };
        assert_eq!(lend_budget(&host, 0.5), 4 * GIB - 512 * MIB);
    }

    #[test]
    fn cpu_only_lends_nothing() {
        let host = HostMemory { total_ram_bytes: 64 * GIB, accelerator: Accelerator::None };
        assert_eq!(lend_budget(&host, 0.9), 0);
    }

    fn rtx_4060_pc() -> HostMemory {
        HostMemory { total_ram_bytes: 32 * GIB, accelerator: Accelerator::Cuda { vram_bytes: 8 * GIB } }
    }

    #[test]
    fn discrete_gpu_lends_half_the_free_ram() {
        // 24 GiB free at start: half is 12, minus the CPU buffers.
        assert_eq!(ram_lend_budget(&rtx_4060_pc(), 24 * GIB, 0.5), 12 * GIB - 512 * MIB);
    }

    #[test]
    fn ram_lending_always_leaves_8_gib_free() {
        // 90% of 12 GiB would leave 1.2 GiB; the cap keeps 8 GiB free.
        assert_eq!(ram_lend_budget(&rtx_4060_pc(), 12 * GIB, 0.9), 4 * GIB - 512 * MIB);
        // Little free memory: nothing, not a sliver.
        assert_eq!(ram_lend_budget(&rtx_4060_pc(), 9 * GIB, 0.9), 0);
        // Free memory above the total (a bad reading) is capped at the total.
        assert!(ram_lend_budget(&rtx_4060_pc(), 64 * GIB, 0.9) <= 24 * GIB);
    }

    #[test]
    fn ram_lending_is_off_where_it_does_not_apply() {
        // Negative control: unified memory and CPU-only lend no extra RAM.
        assert_eq!(ram_lend_budget(&mac(48), 40 * GIB, 0.9), 0);
        let cpu = HostMemory { total_ram_bytes: 64 * GIB, accelerator: Accelerator::None };
        assert_eq!(ram_lend_budget(&cpu, 60 * GIB, 0.9), 0);
        // Fraction 0, negative or NaN is off.
        for f in [0.0, -1.0, f32::NAN] {
            assert_eq!(ram_lend_budget(&rtx_4060_pc(), 24 * GIB, f), 0, "{f}");
        }
        assert_eq!(clamp_ram_fraction(5.0), MAX_RAM_FRACTION);
    }

    #[test]
    fn fraction_is_clamped_and_nan_safe() {
        assert_eq!(clamp_fraction(2.0), MAX_FRACTION);
        assert_eq!(clamp_fraction(0.0), MIN_FRACTION);
        assert_eq!(clamp_fraction(f32::NAN), DEFAULT_FRACTION);
    }
}

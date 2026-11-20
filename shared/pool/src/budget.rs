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

    #[test]
    fn fraction_is_clamped_and_nan_safe() {
        assert_eq!(clamp_fraction(2.0), MAX_FRACTION);
        assert_eq!(clamp_fraction(0.0), MIN_FRACTION);
        assert_eq!(clamp_fraction(f32::NAN), DEFAULT_FRACTION);
    }
}

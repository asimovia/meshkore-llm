//! Pool logic shared by the coordinator and `hyverk-node`.
//!
//! Everything here is pure (no I/O beyond what the caller hands in) so the
//! scheduling and security rules can be tested without a network or a GPU.
//!
//! - [`catalog`]: which models the pool can serve and how big they are.
//! - [`budget`]: how much memory a host lends, from its hardware and setting.
//! - [`placement`]: which nodes hold which share of the active model.
//! - [`identity`]: node key pairs and signed requests.
//! - [`protocol`]: messages on the coordinator to node WebSocket.

pub mod budget;
pub mod catalog;
pub mod identity;
pub mod order;
pub mod placement;
pub mod protocol;
pub mod release;

pub const GIB: u64 = 1024 * 1024 * 1024;
/// "No limit" for a wait the operator does not want bounded (2026-11-26:
/// no self-imposed timeouts on loads, downloads, uploads or answers). Ten
/// years: arithmetic on it stays safe; only a dead process or a lost
/// connection ends such a wait.
pub const NO_LIMIT: std::time::Duration = std::time::Duration::from_secs(10 * 365 * 24 * 3600);
pub const MIB: u64 = 1024 * 1024;

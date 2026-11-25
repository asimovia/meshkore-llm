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
pub mod placement;
pub mod protocol;
pub mod release;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;

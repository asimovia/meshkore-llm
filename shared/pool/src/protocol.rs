//! Messages between the coordinator and a node on `/pool/v1/ws`, plus the
//! HTTP bodies of the pool API.
//!
//! The WebSocket only carries control traffic (a few messages per minute).
//! Model traffic goes straight between nodes and never through the
//! coordinator.
//!
//! Session:
//!
//! 1. Coordinator sends [`ToNode::Challenge`].
//! 2. Node answers [`ToCoordinator::Hello`] signed over the nonce.
//! 3. Coordinator answers [`ToNode::Welcome`] or [`ToNode::Reject`].
//! 4. From then on: [`ToNode::Assign`] / [`ToNode::Release`] one way,
//!    [`ToCoordinator::Lending`] / [`ToCoordinator::Engine`] the other.

use serde::{Deserialize, Serialize};

use crate::budget::HostMemory;
use crate::catalog::ModelSpec;

pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToNode {
    Challenge { protocol: u16, nonce: String },
    Welcome { node_id: String },
    Reject { reason: String },
    Assign(Assignment),
    /// Stop the engine for this generation and free its memory.
    Release { generation: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToCoordinator {
    Hello(Hello),
    /// The owner switched lending on or off, or moved the resource slider.
    Lending { lending: bool, budget_bytes: u64 },
    Engine { generation: u64, state: EngineState },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub node_id: String,
    /// Signature over the challenge nonce, see [`crate::identity`].
    pub sig: String,
    pub name: String,
    pub version: String,
    pub os: String,
    pub host: HostMemory,
    pub budget_bytes: u64,
    pub lending: bool,
    /// Address other nodes use to reach this one (LAN IP or hostname).
    pub advertise_host: String,
    pub rpc_port: u16,
    pub head_port: u16,
    /// Model ids already complete on disk; placement prefers these as heads.
    #[serde(default)]
    pub cached_models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub generation: u64,
    pub model: ModelSpec,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Role {
    /// Expose this node's accelerator to the head over llama.cpp RPC.
    Worker { port: u16, mem_limit_bytes: u64 },
    /// Load the model, spread it across the local device and `peers`, and
    /// serve the OpenAI-compatible API.
    Head {
        port: u16,
        /// Required on every call to the head's HTTP API.
        api_key: String,
        peers: Vec<RpcPeer>,
        /// Share of the model per device: this node first, then `peers` in
        /// order. Bytes, not fractions, so rounding stays on the node.
        split_bytes: Vec<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcPeer {
    pub node_id: String,
    pub addr: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EngineState {
    Downloading { done_bytes: u64, total_bytes: u64 },
    Starting,
    Ready,
    Failed { detail: String },
    Stopped,
}

/// `POST /pool/v1/route` response: where to send one request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub generation: u64,
    pub model_id: String,
    pub model_name: String,
    pub base_url: String,
    pub api_key: String,
    pub context: u32,
}

/// `GET /pool/v1/status`: aggregate view, no addresses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolStatus {
    pub state: PoolState,
    pub generation: Option<u64>,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub members: usize,
    pub nodes_online: usize,
    pub nodes_lending: usize,
    pub lent_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolState {
    /// Nothing fits the lending nodes.
    Idle,
    /// A generation is loading.
    Forming,
    /// A generation is answering requests.
    Serving,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Accelerator;

    #[test]
    fn messages_round_trip_with_stable_tags() {
        let hello = ToCoordinator::Hello(Hello {
            protocol: PROTOCOL_VERSION,
            node_id: "ab".into(),
            sig: "cd".into(),
            name: "m5".into(),
            version: "0.1.0".into(),
            os: "macos".into(),
            host: HostMemory { total_ram_bytes: 1, accelerator: Accelerator::AppleUnified },
            budget_bytes: 1,
            lending: true,
            advertise_host: "10.0.0.2".into(),
            rpc_port: 50052,
            head_port: 18200,
            cached_models: vec![],
        });
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains("\"type\":\"hello\""));
        assert_eq!(serde_json::from_str::<ToCoordinator>(&json).unwrap(), hello);

        let engine = ToCoordinator::Engine { generation: 3, state: EngineState::Ready };
        let json = serde_json::to_string(&engine).unwrap();
        assert_eq!(json, r#"{"type":"engine","generation":3,"state":{"state":"ready"}}"#);
    }
}

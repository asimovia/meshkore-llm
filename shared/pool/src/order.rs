//! Hub orders, signed (POOL73).
//!
//! Every order the hub gives a node (assign, release, prefetch, link,
//! update lease) travels inside [`SignedOrder`], signed with the hub's
//! Ed25519 key, whose public half is built into the node. The envelope
//! names the node, the session (the nonce of the challenge the node signed
//! on joining), a counter that only goes up within the session, and an
//! expiry. A node refuses an order that is unsigned, signed by another
//! key, for another node or session, replayed, or expired: a third party
//! that reaches the node's connection cannot order anything.

use crate::protocol::ToNode;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

/// The hub's order key, public half, 64 hex characters (or `UNSET` in a
/// build that trusts unsigned orders: tests and private pools).
pub const HUB_KEY_HEX: &str = crate::release::trim(include_str!("../hub-key.pub"));
/// How long a signed order stays valid, and the clock difference allowed
/// between hub and node on top.
pub const ORDER_TTL_SECS: u64 = 300;
pub const CLOCK_SKEW_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedOrder {
    pub node_id: String,
    /// The challenge nonce of the session the order belongs to.
    pub session: String,
    /// Goes up by one per order within the session.
    pub counter: u64,
    /// Unix seconds after which the order is void.
    pub expires: u64,
    pub order: ToNode,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum OrderError {
    #[error("this order must be signed by the hub")]
    Unsigned,
    #[error("the order's signature does not verify")]
    BadSignature,
    #[error("the order is malformed: {0}")]
    Malformed(String),
    #[error("the order is for another node or session")]
    NotOurs,
    #[error("the order is replayed")]
    Replayed,
    #[error("the order has expired")]
    Expired,
}

/// Orders that act on the node; only the handshake travels unsigned.
pub fn must_be_signed(m: &ToNode) -> bool {
    matches!(
        m,
        ToNode::Assign(_) | ToNode::Release { .. } | ToNode::Link(_) | ToNode::UpdateLease { .. } | ToNode::Prefetch { .. } | ToNode::Keep { .. }
    )
}

pub fn sign(secret: &[u8; 32], o: &SignedOrder) -> ToNode {
    let body = serde_json::to_string(o).expect("an order serializes");
    let sig = hex::encode(SigningKey::from_bytes(secret).sign(body.as_bytes()).to_bytes());
    ToNode::Signed { body, sig }
}

/// The order inside `body`, when it is signed by `key_hex`, for `node_id`
/// in `session`, newer than `last_counter` and not expired at `now`.
pub fn open(
    body: &str,
    sig: &str,
    key_hex: &str,
    node_id: &str,
    session: &str,
    last_counter: u64,
    now: u64,
) -> Result<SignedOrder, OrderError> {
    let key: [u8; 32] = hex::decode(key_hex).ok().and_then(|b| b.try_into().ok()).ok_or(OrderError::BadSignature)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| OrderError::BadSignature)?;
    let sig: [u8; 64] = hex::decode(sig.trim()).ok().and_then(|b| b.try_into().ok()).ok_or(OrderError::BadSignature)?;
    key.verify_strict(body.as_bytes(), &Signature::from_bytes(&sig)).map_err(|_| OrderError::BadSignature)?;
    let o: SignedOrder = serde_json::from_str(body).map_err(|e| OrderError::Malformed(e.to_string()))?;
    if o.node_id != node_id || o.session != session {
        return Err(OrderError::NotOurs);
    }
    if o.counter <= last_counter {
        return Err(OrderError::Replayed);
    }
    if now > o.expires + CLOCK_SKEW_SECS {
        return Err(OrderError::Expired);
    }
    if !must_be_signed(&o.order) {
        return Err(OrderError::Malformed("not an order".into()));
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(counter: u64, expires: u64) -> SignedOrder {
        SignedOrder { node_id: "n".into(), session: "s".into(), counter, expires, order: ToNode::Release { generation: 7 } }
    }

    /// A signed order opens; every way of forging, redirecting, replaying
    /// or delaying one is refused (each a negative control).
    #[test]
    fn only_fresh_orders_signed_by_the_hub_for_this_session_open() {
        let secret = [7u8; 32];
        let public = hex::encode(SigningKey::from_bytes(&secret).verifying_key().to_bytes());
        let ToNode::Signed { body, sig } = sign(&secret, &order(1, 1000)) else { unreachable!() };
        assert_eq!(open(&body, &sig, &public, "n", "s", 0, 900).unwrap().order, ToNode::Release { generation: 7 });
        let other = hex::encode(SigningKey::from_bytes(&[8u8; 32]).verifying_key().to_bytes());
        assert_eq!(open(&body, &sig, &other, "n", "s", 0, 900), Err(OrderError::BadSignature), "another key");
        let tampered = body.replace("\"generation\":7", "\"generation\":8");
        assert_eq!(open(&tampered, &sig, &public, "n", "s", 0, 900), Err(OrderError::BadSignature), "edited");
        assert_eq!(open(&body, &sig, &public, "m", "s", 0, 900), Err(OrderError::NotOurs), "another node");
        assert_eq!(open(&body, &sig, &public, "n", "t", 0, 900), Err(OrderError::NotOurs), "another session");
        assert_eq!(open(&body, &sig, &public, "n", "s", 1, 900), Err(OrderError::Replayed), "replayed");
        assert_eq!(open(&body, &sig, &public, "n", "s", 0, 1000 + CLOCK_SKEW_SECS + 1), Err(OrderError::Expired));
        assert!(open(&body, &sig, &public, "n", "s", 0, 1000 + CLOCK_SKEW_SECS).is_ok(), "within the skew");
        assert!(must_be_signed(&ToNode::Release { generation: 1 }));
        assert!(!must_be_signed(&ToNode::Welcome { node_id: "n".into() }), "the handshake is not an order");
    }

    #[test]
    fn the_hub_key_is_built_in() {
        assert!(HUB_KEY_HEX == "UNSET" || HUB_KEY_HEX.len() == 64, "{HUB_KEY_HEX}");
    }
}

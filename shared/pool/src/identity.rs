//! Node identity and signed requests.
//!
//! A node is its Ed25519 key pair, created on first run and kept on the
//! node's disk. The node id is the hex public key, so the coordinator needs
//! no account database to check who is talking.
//!
//! Two things are signed:
//!
//! - The WebSocket hello, over a nonce the coordinator just sent. Proves the
//!   connection belongs to the key holder and cannot be replayed.
//! - Every HTTP call a node makes on behalf of its owner (route lookups now,
//!   credit spends later), over method, path, timestamp, a random nonce and
//!   the body hash. The coordinator rejects stale timestamps and nonces it
//!   has already seen inside the skew window.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

pub const HEADER_NODE: &str = "x-hyverk-node";
pub const HEADER_TS: &str = "x-hyverk-ts";
pub const HEADER_NONCE: &str = "x-hyverk-nonce";
pub const HEADER_SIG: &str = "x-hyverk-sig";

/// Accepted clock difference between node and coordinator.
pub const MAX_SKEW_SECS: u64 = 120;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IdentityError {
    #[error("malformed node id")]
    BadNodeId,
    #[error("malformed signature")]
    BadSignature,
    #[error("signature does not verify")]
    Mismatch,
    #[error("timestamp outside the accepted window")]
    Stale,
    #[error("malformed key file")]
    BadKey,
}

pub struct NodeKey {
    signing: SigningKey,
}

/// The X25519 public key of a node id (hex Ed25519 key), the counterpart of
/// [`NodeKey::x25519_secret`]. `None` for a malformed id.
pub fn x25519_public(node_id: &str) -> Option<[u8; 32]> {
    let bytes: [u8; 32] = hex::decode(node_id).ok()?.try_into().ok()?;
    let key = VerifyingKey::from_bytes(&bytes).ok()?;
    // A small-order key gives a DH result anyone can predict.
    if key.is_weak() {
        return None;
    }
    Some(key.to_montgomery().to_bytes())
}

impl NodeKey {
    pub fn generate() -> Self {
        Self { signing: SigningKey::generate(&mut OsRng) }
    }

    pub fn from_secret(bytes: &[u8]) -> Result<Self, IdentityError> {
        let arr: [u8; 32] = bytes.try_into().map_err(|_| IdentityError::BadKey)?;
        Ok(Self { signing: SigningKey::from_bytes(&arr) })
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    /// This node's X25519 secret for end-to-end links (POOL65), derived
    /// from its Ed25519 key, so a peer's link key follows from its node id
    /// and no second registry exists. X25519 clamps it.
    pub fn x25519_secret(&self) -> [u8; 32] {
        self.signing.to_scalar_bytes()
    }

    /// Hex-encoded public key, 64 characters.
    pub fn node_id(&self) -> String {
        hex::encode(self.signing.verifying_key().to_bytes())
    }

    pub fn sign(&self, msg: &[u8]) -> String {
        hex::encode(self.signing.sign(msg).to_bytes())
    }

    pub fn sign_hello(&self, nonce: &str) -> String {
        self.sign(&hello_message(nonce, &self.node_id()))
    }

    /// The value of a `MeshKore-Sig` header for this request: the identity
    /// header of the MeshKore network, which the hub's agent surface takes
    /// (POOL46). A node signs with the same key it joins the pool with, so
    /// the credits it earned are the ones it spends.
    pub fn meshkore_sig(&self, method: &str, path: &str, body: &[u8], ts: u64) -> String {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let nonce = random_nonce();
        let sig = self.signing.sign(meshkore_canonical(method, path, body, ts, &nonce).as_bytes());
        format!("v1 {} {ts} {nonce} {}", b64.encode(self.signing.verifying_key().to_bytes()), b64.encode(sig.to_bytes()))
    }

    pub fn sign_request(&self, method: &str, path: &str, body: &[u8], ts: u64) -> SignedRequest {
        let nonce = random_nonce();
        let node = self.node_id();
        let sig = self.sign(&request_message(method, path, ts, &nonce, body));
        SignedRequest { node, ts, nonce, sig }
    }
}

/// The four headers that authenticate one HTTP call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedRequest {
    pub node: String,
    pub ts: u64,
    pub nonce: String,
    pub sig: String,
}

pub fn verify(node_id: &str, msg: &[u8], sig_hex: &str) -> Result<(), IdentityError> {
    let key_bytes: [u8; 32] = hex::decode(node_id)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(IdentityError::BadNodeId)?;
    let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| IdentityError::BadNodeId)?;
    let sig_bytes: [u8; 64] = hex::decode(sig_hex)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(IdentityError::BadSignature)?;
    key.verify(msg, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| IdentityError::Mismatch)
}

pub fn verify_hello(node_id: &str, nonce: &str, sig_hex: &str) -> Result<(), IdentityError> {
    verify(node_id, &hello_message(nonce, node_id), sig_hex)
}

/// Check signature and freshness. Replay inside the window is the caller's
/// job: it must remember `(node, nonce)` pairs for `MAX_SKEW_SECS * 2`.
pub fn verify_request(
    req: &SignedRequest,
    method: &str,
    path: &str,
    body: &[u8],
    now: u64,
) -> Result<(), IdentityError> {
    if req.ts.abs_diff(now) > MAX_SKEW_SECS {
        return Err(IdentityError::Stale);
    }
    verify(&req.node, &request_message(method, path, req.ts, &req.nonce, body), &req.sig)
}

pub fn random_nonce() -> String {
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

/// 32 random bytes, hex. Used for per-generation engine API keys.
pub fn random_secret() -> String {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

fn hello_message(nonce: &str, node_id: &str) -> Vec<u8> {
    format!("hyverk-hello-v1\n{nonce}\n{node_id}").into_bytes()
}

/// What a `MeshKore-Sig` signs: `MK1`, method, path, body hash, time, nonce.
pub fn meshkore_canonical(method: &str, path: &str, body: &[u8], ts: u64, nonce: &str) -> String {
    format!("MK1\n{method}\n{path}\n{}\n{ts}\n{nonce}", hex::encode(Sha256::digest(body)))
}

fn request_message(method: &str, path: &str, ts: u64, nonce: &str, body: &[u8]) -> Vec<u8> {
    let body_hash = hex::encode(Sha256::digest(body));
    format!("hyverk-req-v1\n{}\n{path}\n{ts}\n{nonce}\n{body_hash}", method.to_ascii_uppercase())
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_round_trips_through_secret_bytes() {
        let k = NodeKey::generate();
        let k2 = NodeKey::from_secret(&k.secret_bytes()).unwrap();
        assert_eq!(k.node_id(), k2.node_id());
        assert_eq!(k.node_id().len(), 64);
    }

    #[test]
    fn hello_verifies_only_for_same_nonce_and_key() {
        let k = NodeKey::generate();
        let sig = k.sign_hello("n1");
        assert_eq!(verify_hello(&k.node_id(), "n1", &sig), Ok(()));
        assert_eq!(verify_hello(&k.node_id(), "n2", &sig), Err(IdentityError::Mismatch));
        let other = NodeKey::generate();
        assert_eq!(verify_hello(&other.node_id(), "n1", &sig), Err(IdentityError::Mismatch));
    }

    #[test]
    fn request_signature_covers_method_path_and_body() {
        let k = NodeKey::generate();
        let req = k.sign_request("post", "/pool/v1/route", b"{}", 1_000);
        assert_eq!(verify_request(&req, "POST", "/pool/v1/route", b"{}", 1_010), Ok(()));
        assert_eq!(
            verify_request(&req, "POST", "/pool/v1/route", b"{\"x\":1}", 1_010),
            Err(IdentityError::Mismatch)
        );
        assert_eq!(
            verify_request(&req, "POST", "/pool/v1/other", b"{}", 1_010),
            Err(IdentityError::Mismatch)
        );
        assert_eq!(
            verify_request(&req, "GET", "/pool/v1/route", b"{}", 1_010),
            Err(IdentityError::Mismatch)
        );
    }

    #[test]
    fn stale_timestamp_is_rejected_both_directions() {
        let k = NodeKey::generate();
        let req = k.sign_request("POST", "/p", b"", 10_000);
        assert_eq!(
            verify_request(&req, "POST", "/p", b"", 10_000 + MAX_SKEW_SECS + 1),
            Err(IdentityError::Stale)
        );
        assert_eq!(
            verify_request(&req, "POST", "/p", b"", 10_000 - MAX_SKEW_SECS - 1),
            Err(IdentityError::Stale)
        );
    }

    #[test]
    fn garbage_inputs_do_not_panic() {
        assert_eq!(verify("zz", b"m", "00"), Err(IdentityError::BadNodeId));
        let k = NodeKey::generate();
        assert_eq!(verify(&k.node_id(), b"m", "nothex"), Err(IdentityError::BadSignature));
        assert!(NodeKey::from_secret(&[1, 2, 3]).is_err());
    }
}

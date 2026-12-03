//! End-to-end encryption for links the hub relays (POOL65).
//!
//! A link the hub relays (an RPC link that fell back from the direct path,
//! or a node's own API request to its head) carries a Noise `IK` handshake
//! first and then only ciphertext, so the hub copies bytes it cannot read
//! or change unnoticed.
//!
//! - Keys: each node's X25519 key comes from its Ed25519 identity
//!   ([`NodeKey::x25519_secret`], [`identity::x25519_public`]), so a peer's
//!   key follows from its node id. No second registry.
//! - The dialer knows whom it dials (its route or assignment names the
//!   node), so it is the `IK` initiator and checks the responder by its
//!   key. The responder checks the initiator's key is the node the hub named
//!   in the link offer.
//! - The prologue binds the link's purpose and generation: a link cannot be
//!   replayed as another purpose or into another copy.
//! - Transport: ChaCha20-Poly1305 with the keys the handshake splits, a
//!   64-bit counter as nonce, one sealed frame per WebSocket message. The
//!   relay is ordered and reliable, so a dropped, reordered, replayed or
//!   changed frame fails to open and ends the link.

use crate::identity::{self, NodeKey};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

pub const NOISE_PARAMS: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
/// Bytes a sealed frame adds to its plaintext.
pub const TAG_LEN: usize = 16;
/// Upper bound of a handshake message (`IK`: 96 and 48 bytes).
pub const MAX_HANDSHAKE: usize = 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum E2eError {
    #[error("malformed node id")]
    BadPeer,
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("the peer is not the node the hub named")]
    WrongPeer,
    #[error("frame failed to authenticate")]
    Auth,
    #[error("frame counter exhausted")]
    Exhausted,
}

fn prologue(purpose: &str, generation: u64) -> Vec<u8> {
    format!("meshkore-pool-link/1 {purpose} {generation}").into_bytes()
}

fn hs_err(e: snow::Error) -> E2eError {
    E2eError::Handshake(e.to_string())
}

/// The dialer's side, between its first and second handshake message.
pub struct Initiator {
    hs: snow::HandshakeState,
}

/// Start a handshake to `peer_id`. Send the returned message first.
pub fn initiate(local: &NodeKey, peer_id: &str, purpose: &str, generation: u64) -> Result<(Initiator, Vec<u8>), E2eError> {
    let remote = identity::x25519_public(peer_id).ok_or(E2eError::BadPeer)?;
    let secret = local.x25519_secret();
    let pro = prologue(purpose, generation);
    let mut hs = snow::Builder::new(NOISE_PARAMS.parse().expect("valid noise params"))
        .local_private_key(&secret)
        .remote_public_key(&remote)
        .prologue(&pro)
        .build_initiator()
        .map_err(hs_err)?;
    let mut msg = vec![0u8; MAX_HANDSHAKE];
    let n = hs.write_message(&[], &mut msg).map_err(hs_err)?;
    msg.truncate(n);
    Ok((Initiator { hs }, msg))
}

impl Initiator {
    /// Read the responder's answer. Fails unless it holds `peer_id`'s key.
    pub fn finish(mut self, answer: &[u8]) -> Result<Session, E2eError> {
        let mut buf = vec![0u8; MAX_HANDSHAKE];
        self.hs.read_message(answer, &mut buf).map_err(hs_err)?;
        if !self.hs.is_handshake_finished() {
            return Err(E2eError::Handshake("not finished".into()));
        }
        let (i2r, r2i) = self.hs.dangerously_get_raw_split();
        Ok(Session::new(r2i, i2r))
    }
}

/// Answer a dialer's first message. `expected_peer` is the node the hub
/// named in the link offer; any other initiator is refused.
pub fn respond(
    local: &NodeKey,
    expected_peer: &str,
    purpose: &str,
    generation: u64,
    first: &[u8],
) -> Result<(Session, Vec<u8>), E2eError> {
    let expected = identity::x25519_public(expected_peer).ok_or(E2eError::BadPeer)?;
    let secret = local.x25519_secret();
    let pro = prologue(purpose, generation);
    let mut hs = snow::Builder::new(NOISE_PARAMS.parse().expect("valid noise params"))
        .local_private_key(&secret)
        .prologue(&pro)
        .build_responder()
        .map_err(hs_err)?;
    let mut buf = vec![0u8; MAX_HANDSHAKE];
    hs.read_message(first, &mut buf).map_err(hs_err)?;
    if hs.get_remote_static() != Some(&expected[..]) {
        return Err(E2eError::WrongPeer);
    }
    let mut answer = vec![0u8; MAX_HANDSHAKE];
    let n = hs.write_message(&[], &mut answer).map_err(hs_err)?;
    answer.truncate(n);
    let (i2r, r2i) = hs.dangerously_get_raw_split();
    Ok((Session::new(i2r, r2i), answer))
}

/// Both directions of an established link.
pub struct Session {
    pub sealer: Sealer,
    pub opener: Opener,
}

impl Session {
    /// `send` seals what this side writes, `recv` opens what it reads.
    fn new(recv: [u8; 32], send: [u8; 32]) -> Self {
        Self { sealer: Sealer(Cipher::new(send)), opener: Opener(Cipher::new(recv)) }
    }
}

struct Cipher {
    aead: ChaCha20Poly1305,
    n: u64,
}

impl Cipher {
    fn new(key: [u8; 32]) -> Self {
        Self { aead: ChaCha20Poly1305::new(Key::from_slice(&key)), n: 0 }
    }

    fn next_nonce(&mut self) -> Result<Nonce, E2eError> {
        if self.n == u64::MAX {
            return Err(E2eError::Exhausted);
        }
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&self.n.to_le_bytes());
        self.n += 1;
        Ok(*Nonce::from_slice(&nonce))
    }
}

/// Seals the frames one side writes, in order.
pub struct Sealer(Cipher);

impl Sealer {
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, E2eError> {
        let nonce = self.0.next_nonce()?;
        self.0.aead.encrypt(&nonce, plain).map_err(|_| E2eError::Auth)
    }
}

/// Opens the frames one side reads, in order.
pub struct Opener(Cipher);

impl Opener {
    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, E2eError> {
        let nonce = self.0.next_nonce()?;
        self.0.aead.decrypt(&nonce, sealed).map_err(|_| E2eError::Auth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (NodeKey, NodeKey) {
        (NodeKey::generate(), NodeKey::generate())
    }

    fn link(a: &NodeKey, b: &NodeKey) -> (Session, Session) {
        let (i, m1) = initiate(a, &b.node_id(), "rpc", 7).unwrap();
        let (rs, m2) = respond(b, &a.node_id(), "rpc", 7, &m1).unwrap();
        (i.finish(&m2).unwrap(), rs)
    }

    #[test]
    fn frames_cross_both_ways() {
        let (a, b) = pair();
        let (mut sa, mut sb) = link(&a, &b);
        for i in 0..3u8 {
            let c = sa.sealer.seal(&[i; 100]).unwrap();
            assert_eq!(c.len(), 100 + TAG_LEN);
            assert_ne!(&c[..100], &[i; 100][..], "sealed frames must not carry plaintext");
            assert_eq!(sb.opener.open(&c).unwrap(), vec![i; 100]);
            let back = sb.sealer.seal(b"pong").unwrap();
            assert_eq!(sa.opener.open(&back).unwrap(), b"pong");
        }
        // Large frames, as the link writes (256 KiB).
        let big = vec![9u8; 256 * 1024];
        assert_eq!(sb.opener.open(&sa.sealer.seal(&big).unwrap()).unwrap(), big);
    }

    #[test]
    fn dialing_a_node_reaches_only_that_node() {
        let (a, b) = pair();
        let impostor = NodeKey::generate();
        // a dials b, the relay hands the link to someone else.
        let (_, m1) = initiate(&a, &b.node_id(), "rpc", 7).unwrap();
        assert!(respond(&impostor, &a.node_id(), "rpc", 7, &m1).is_err());
        // Negative control: b itself answers.
        assert!(respond(&b, &a.node_id(), "rpc", 7, &m1).is_ok());
    }

    #[test]
    fn responder_refuses_an_initiator_the_hub_did_not_name() {
        let (a, b) = pair();
        let other = NodeKey::generate();
        let (_, m1) = initiate(&other, &b.node_id(), "api", 3).unwrap();
        assert_eq!(respond(&b, &a.node_id(), "api", 3, &m1).err(), Some(E2eError::WrongPeer));
    }

    #[test]
    fn an_answer_not_from_the_dialed_node_fails() {
        let (a, b) = pair();
        let impostor = NodeKey::generate();
        let (i, _) = initiate(&a, &b.node_id(), "rpc", 7).unwrap();
        // The impostor runs its own handshake with a and forwards its answer.
        let (_, m1_fake) = initiate(&a, &impostor.node_id(), "rpc", 7).unwrap();
        let (_, m2_fake) = respond(&impostor, &a.node_id(), "rpc", 7, &m1_fake).unwrap();
        assert!(i.finish(&m2_fake).is_err());
    }

    #[test]
    fn purpose_and_generation_are_bound() {
        let (a, b) = pair();
        let (_, m1) = initiate(&a, &b.node_id(), "rpc", 7).unwrap();
        assert!(respond(&b, &a.node_id(), "api", 7, &m1).is_err(), "other purpose");
        assert!(respond(&b, &a.node_id(), "rpc", 8, &m1).is_err(), "other generation");
    }

    #[test]
    fn changed_dropped_or_replayed_frames_fail() {
        let (a, b) = pair();
        let (mut sa, mut sb) = link(&a, &b);
        let mut c = sa.sealer.seal(b"hello").unwrap();
        c[0] ^= 1;
        assert_eq!(sb.opener.open(&c), Err(E2eError::Auth), "changed");

        let (mut sa, mut sb) = link(&a, &b);
        let c1 = sa.sealer.seal(b"one").unwrap();
        let c2 = sa.sealer.seal(b"two").unwrap();
        assert_eq!(sb.opener.open(&c2), Err(E2eError::Auth), "dropped or reordered");
        drop(c1);

        let (mut sa, mut sb) = link(&a, &b);
        let c1 = sa.sealer.seal(b"one").unwrap();
        assert_eq!(sb.opener.open(&c1).unwrap(), b"one");
        assert_eq!(sb.opener.open(&c1), Err(E2eError::Auth), "replayed");
    }

    #[test]
    fn each_direction_has_its_own_key() {
        let (a, b) = pair();
        let (mut sa, mut sb) = link(&a, &b);
        // Same counter, same plaintext, both directions: different bytes.
        let ab = sa.sealer.seal(b"same").unwrap();
        let ba = sb.sealer.seal(b"same").unwrap();
        assert_ne!(ab, ba);
        // A frame cannot be reflected back to its sender.
        assert!(sa.opener.open(&ab).is_err());
    }

    #[test]
    fn weak_node_ids_have_no_link_key() {
        // The identity point is a small-order key: anyone could match it.
        let identity_point = format!("01{}", "00".repeat(31));
        assert!(identity::x25519_public(&identity_point).is_none());
        let (a, _) = pair();
        assert_eq!(initiate(&a, &identity_point, "rpc", 1).err(), Some(E2eError::BadPeer));
    }

    #[test]
    fn each_link_has_its_own_keys() {
        let (a, b) = pair();
        let (mut s1, _) = link(&a, &b);
        let (_, mut r2) = link(&a, &b);
        let c = s1.sealer.seal(b"secret").unwrap();
        assert!(r2.opener.open(&c).is_err(), "a frame of one link opens on another");
    }

    #[test]
    fn link_key_follows_from_the_node_id() {
        let k = NodeKey::generate();
        let derived = identity::x25519_public(&k.node_id()).unwrap();
        // X25519 base-point multiplication of the clamped secret.
        let mut s = k.x25519_secret();
        s[0] &= 248;
        s[31] &= 127;
        s[31] |= 64;
        let public = curve25519_basepoint(s);
        assert_eq!(derived, public);
        assert!(identity::x25519_public("zz").is_none());
    }

    /// The X25519 public key snow computes for a secret.
    fn curve25519_basepoint(clamped: [u8; 32]) -> [u8; 32] {
        use snow::resolvers::{CryptoResolver, DefaultResolver};
        use snow::params::DHChoice;
        let mut dh = DefaultResolver.resolve_dh(&DHChoice::Curve25519).unwrap();
        dh.set(&clamped);
        dh.pubkey().try_into().unwrap()
    }
}

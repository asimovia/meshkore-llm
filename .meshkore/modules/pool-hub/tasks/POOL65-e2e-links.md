---
id: POOL65
title: "End-to-end encryption on node links and caller to head"
status: in_progress
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-03
tags: [trust, credits]
depends_on: []
blocks: []
---

Noise/X25519 keys derived from each Ed25519 identity; the hub relays ciphertext only and leaves the trust set.

## Where it stands, 2026-12-01

- **Already end to end:** head→worker RPC over direct links (POOL20, iroh
  QUIC keyed by each node's `p2p.key`, worker accepts only its head's id).
  Our iroh relay carries those bytes encrypted.
- **Not end to end:** (a) RPC that falls back to the hub link; (b) API
  links from a member to its head (a node's own request), always through
  the hub's WebSocket relay; (c) the front door, where the hub itself is
  the caller: an HTTPS endpoint must see the request to serve it.

## Design

1. Static keys: each node's X25519 key derived from its Ed25519 identity
   (birational map), so a peer's key follows from its node id; no new
   registry.
2. Over every hub-relayed link: Noise `IK` (initiator knows the
   responder's id from the route/assign message the hub signed), then
   ChaCha20-Poly1305 frames. Each side checks the peer id equals the one
   the hub authorised for that link; the hub only copies ciphertext.
3. Front door: stays as is (the hub terminates HTTPS and runs only on
   trusted copies). An E2E caller would need a client that speaks Noise to
   the head; offer it later as a signed-caller option, not for
   OpenAI-compatible clients.
4. Rollout: version flag in the hello; a link between two nodes that both
   speak it is encrypted, otherwise plain as today (and the balance page
   and monitor show which).
5. Cost check: one handshake per link, AEAD per frame; measure tokens/s on
   the 3-machine copy before and after (must stay within noise).

## Built, 2026-12-03 (not released)

- `shared/pool/src/e2e.rs`: Noise `Noise_IK_25519_ChaChaPoly_BLAKE2s`
  handshake (snow), X25519 keys from each Ed25519 identity
  (`NodeKey::x25519_secret`, `identity::x25519_public`), prologue binds
  purpose and generation; transport ChaCha20-Poly1305 with the split keys
  and a 64-bit counter nonce, one sealed frame per WebSocket message, up to
  256 KiB. 8 tests: round trip, impostor responder, initiator the hub did
  not name, purpose and generation bound, changed/dropped/replayed frames,
  per-link keys, key derivation.
- Protocol: `e2e` on `Hello` (the node speaks it), `RpcPeer` and `Route`
  (the hub says both ends speak it), `LinkOffer` (the dialer opens with a
  handshake). All default false and absent on the wire when false: older
  nodes and hubs see the same messages.
- Hub: `open_link_with(.., e2e)`; a dial with `e2e=1` is refused unless
  both ends said they speak it, so a handshake never reaches an engine
  that does not expect it. The front door and Try it stay plain (the hub
  is the caller). Test `e2e_links_only_when_both_ends_speak_it` with a
  mixed-version negative control.
- Node: `WsIo` seals and opens frames when the link is secure; `dial`
  runs the initiator side, `accept` the responder side (20 s timeout,
  handshake messages capped at 1 KiB). The RPC link keeps `path = "hub"`
  (placement reads it). Tests in `link.rs`: only ciphertext on the wire
  (plain-link negative control), dialer refuses a node it did not dial,
  acceptor refuses a dialer the hub did not name.
- Cost: handshake about 0.6 ms per link; seal+open about 3 us for a small
  RPC frame and about 775 MB/s on 256 KiB frames (release build, one x64
  core). Far under the hub path's network time. Still to measure on the
  live 3-machine copy (tokens/s before and after).
- Docs: `site/docs/security.md` says links are end to end from node 0.1.39
  when both ends run it.

## Rollout

1. Hub first (announced deploy): it only adds fields and the dial flag;
   with no 0.1.39 node connected nothing changes.
2. Node 0.1.39, canary first (W1). Links become end to end pair by pair
   as both ends update.
3. Verify on the live copy: the node logs `e2e=true` on its RPC link;
   tokens/s within noise of 0.1.38.

## Independent review, 2026-12-03

Nothing critical. Fixed before commit: weak (small-order) node ids get no
link key; the acceptor's answer is sent within the handshake timeout; a
worker accepts and finishes the handshake before taking the engine's
socket; split keys follow Noise's order (test that each direction has its
own key and a frame cannot be reflected). Docs now say the protection holds
against a relay, not an active hostile hub.

Follow-ups (open):
- **Downgrade by an active hub:** whether a peer speaks e2e comes from the
  hub. Next: a node setting `require_e2e` that refuses plain hub-relayed
  links, default on once every node is on 0.1.39+; or peer-signed
  capability statements.
- A worker checks the dialer is whom the hub named, not that it is its own
  head for the generation: add the head id to `Role::Worker` and compare.
- Truncation by an injected Close reads as a clean end: send a sealed
  end-of-stream frame.
- Handshake frames are size-checked after tungstenite buffered them (up to
  4 MiB per link within the timeout): use a small message limit until the
  handshake ends.
- A node that reconnects older within a generation gets its e2e dials
  refused until reassignment (availability only): re-fetch the route on
  `NotAllowed`.
- Same key for signing and DH (accepted per eprint 2021/509; noted).


## Release (2026-12-03)

Code on main; ships with node 0.1.39 (version bumped, built and signed from the Mac) and the next hub deploy. Plan and checks: `.meshkore/context/live-state.md`, "Release 0.1.39". Close this task once the canary and the live checks pass.

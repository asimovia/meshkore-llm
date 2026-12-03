---
id: POOL65
title: "End-to-end encryption on node links and caller to head"
status: todo
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-01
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

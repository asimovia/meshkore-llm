---
id: POOL20
title: "Direct node-to-node links (iroh QUIC), hub as fallback relay"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, p2p, quic, nat]
depends_on: [POOL9]
blocks: [POOL18]
---

## What

- `client/node/src/pool/p2p.rs` binds an iroh endpoint with these
  settings:
  - preset `N0`;
  - ALPN `meshkore-llm/rpc/1`;
  - key in `p2p.key`.
- Each node sends its address in the hello. The hub passes the addresses
  on, opaque: the head's id goes to the worker (`head_peer`), and the
  worker's address to the head (`RpcPeer.peer`).
- A worker accepts streams only from its current head. Each stream goes
  through the same tensor seeding as a hub link.
- The head tries the direct link first and falls back to the hub link.
  The logs label the path (direct or relay) and the RTT.

## Measured

On one machine: `path=direct`, 0 relay bytes, 36 tok/s on `/try`. A
measurement over the internet is POOL18.

## Resolution (2026-11-27)

Built: direct node-to-node iroh QUIC links, with the hub as the fallback.
In production the Macs link directly over the LAN.
Check: `Direct link up path=... rtt_ms=...` in `~/Library/Logs/com.meshkore.hyverk/node.log`.

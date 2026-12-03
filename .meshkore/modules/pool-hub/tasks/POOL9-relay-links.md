---
id: POOL9
title: "Pool over the internet: hub relay links, engines on loopback"
status: done
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, relay, security, wan]
depends_on: [POOL2, POOL3, POOL4]
blocks: [POOL11]
---

## Scope

Machines on different networks, behind NAT, form one split.

- Protocol v2 (`shared/pool/src/protocol.rs`): `link` offers, head `stats`,
  route without engine address or key, `direct` LAN opt-in.
- `server/pool-hub`: the hub moved out of the coordinator into its own crate
  and binary. Links are signed WebSockets paired by the hub and spliced as
  binary frames. Authorization per generation (RPC head to member, API any
  node to head), per-node rate limit and API link cap, per-IP and total node
  caps, hello validation, frame caps.
- `client/node`: `link.rs` (WebSocket byte tunnel, local forwarders),
  `head.rs` (the only gate to the engine: two endpoints, `max_tokens` cap,
  counters, metrics), engines bound to `127.0.0.1`, engine key generated on
  the head and never sent, SIGTERM stops engines.
- The coordinator keeps the hub routes for local runs through the crate.

## Done when

Two nodes serve a split model with every byte between them going through
the hub, and the attack probes are refused.

Met on 2026-11-21, two nodes on one M5 Pro, Qwen3.6-35B-A3B Q4_K_M split in
two: relay 40 to 41 tok/s, direct 49 to 52 tok/s, ready about 30 s after
the engine starts. Probes refused: unsigned, stranger key, bad signature,
stale timestamp, replayed nonce, worker to worker RPC, API to a non-head,
head to itself, wrong generation, signed path swapped; 80 rapid link opens
gave 37 accepted and 43 `429`.

## Resolution (2026-11-27)

Built: hub relay links with engines on loopback. Direct links (POOL20) and
our own iroh relay (POOL27) took over the hot path; the hub relay stays the
fallback. Check: `/pool/v1/stats` `traffic.relay_bytes` and `rpc_through_hub`.

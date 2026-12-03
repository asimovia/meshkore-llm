---
id: POOL1
title: "Pool crate: catalog, placement, identity, protocol"
status: done
priority: high
owner: code-agent
category: shared
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, placement, identity]
depends_on: []
blocks: [POOL2, POOL3]
---

## Scope

New crate `shared/pool` (`hyverk-pool`) shared by coordinator and node.

- `catalog`: models ranked by capability, with files, sizes, sha256 and
  footprint (weights plus a KV and buffer overhead).
- `budget`: memory a host lends from its fraction and accelerator.
- `placement`: strongest model that fits, fewest machines, shares sized to
  each budget, cached model preferred for the head, keep or switch decision
  with upgrade hysteresis.
- `identity`: Ed25519 node key, signed hello and signed HTTP requests with
  clock skew and nonce checks.
- `protocol`: WebSocket messages between node and coordinator.

## Done when

Unit tests cover placement edge cases, signature tampering and catalog
validation. Met: 23 tests.

## Resolution (2026-11-27)

Built: `shared/pool` (catalog, placement, identity, signed protocol). It is
the crate every hub and node build links today (hub v87, node 0.1.32).
Check: `cargo test -q -p hyverk-pool`.

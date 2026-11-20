---
id: POOL1
title: "Pool crate: catalog, placement, identity, protocol"
status: done
priority: high
owner: code-agent
category: shared
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-20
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

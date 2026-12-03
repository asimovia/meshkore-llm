---
id: POOL73
title: "Node ↔ hub only: signed orders, closed command set, full telemetry"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [security, telemetry, control]
depends_on: []
blocks: []
---

Rule (2026-12-02): pool machines are not on the MeshKore agent
cluster. Everything about a node, and every order to it, goes only through
the node ↔ hub channel. It ships in the same frozen release as POOL71 and
POOL72.

## Already in place

- **Closed set of hub → node commands:** Assign (catalog model + role),
  Release, Prefetch, Link, UpdateLease. There is no shell, no path and no
  executable.
- **Catalog check:** the node refuses any model whose files (name, size,
  sha256) differ from its built-in catalog.
- **Downloads:** only from data.meshkore.com (`own_sources_only`), sha256
  checked.
- **Engines:** only inside the signed app or update (sha256 pins). The node
  installs nothing.
- **Transport and identity:** TLS to llm.meshkore.com with host
  verification; the node proves its identity (signed challenge).
- **Telemetry:** version, OS and GPU, lent memory, engine state and error
  detail, role and generation, download bytes, tok/s, uptime, update
  state, disk (DiskUse).

## To do

1. Hub orders signed with the hub's ed25519 key, built into the node:
   - each order carries a nonce, an expiry and a schema check;
   - anything unsigned, expired or replayed is refused;
   - old nodes keep getting unsigned orders until they update.
2. The node downloads from its own catalog entry's URLs, never the hub's
   copy.
3. Telemetry additions:
   - models and tensors on disk with their verification state;
   - download speed and ETA;
   - free memory over time;
   - the engine's last log lines (no request content, POOL68);
   - the reason behind the node's state.
4. An admin view on the hub, behind a token.
5. security.md § "What the hub can make your machine do".

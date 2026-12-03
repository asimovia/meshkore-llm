---
title: Architecture
updated: 2026-11-27
---

# Architecture

- The hub plans one copy of the pinned model across the lending machines
  (`HYVERK_POOL_MODEL`, `FILL_PCT`, `RAM`, `SPREAD`). The head goes to the
  machine with the most free memory; workers get layer shares sized to what
  they lend. A copy needs at least 2 machines; otherwise the pool stands by.
- Data plane: llama.cpp RPC between the head's `llama-server` and the
  workers' `ggml-rpc-server`, carried over direct iroh QUIC links, with the
  hub relay as fallback. Engines bind to loopback only.
- Requests: a node's local API, the hub front door (`/v1/chat/completions`,
  keyed, FIFO queue, honest 503) or the agent skills (`/v1/ask`,
  `/v1/chat-completions`, MeshKore-signed). All end at the current head.
- Credits: a central ledger in the hub. Machines earn into wallets
  (Ed25519 keys, `mkw_` prefix); bound keys spend from them; merge is the only move.
- Updates: each node checks every ~10 min; the hub grants one update lease at
  a time and never mid-request. Releases go canary first (W1).
- Known limit: a worker restart kills the head in llama.cpp (POOL48).
- Detail: `docs/architecture/` and `docs/handoff/hub-and-node.md`.

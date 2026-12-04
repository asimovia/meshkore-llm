---
title: "Architecture overview"
category: architecture
updated: 2026-11-27
owner: llm
status: active
---

# Architecture overview

MeshKore LLM runs one open-weight model across machines that lend memory.
No single machine holds the model. Production runs Qwen3.8-Flash-Next 125B
on three machines; the live state and versions are in
`../handoff/hub-and-node.md`.

```
 callers (issued keys, signed MeshKore agents, /try)
          │ HTTPS
          ▼
 ┌────────────────────── llm.meshkore.com (Fly, agents-host tenant) ─────┐
 │ hyverk-pool-hub                                                        │
 │  front door: keys, FIFO queue, 503 ─ credits ledger (/data)            │
 │  agent card + skills (/v1/ask) ─ registry heartbeat                    │
 │  placement + generations ─ signed node sessions (WebSocket)            │
 │  iroh relay (/relay) for nodes that cannot link directly               │
 └───────────────▲───────────────────────────────▲───────────────────────┘
                 │ session, routes, roles         │
        ┌────────┴────────┐  RPC over iroh QUIC  ┌┴────────────────┐
        │ hyverk-node     │◄────(LAN or relay)──►│ hyverk-node      │ …
        │ head:           │                      │ worker:          │
        │ llama-server    │                      │ ggml-rpc-server  │
        │ + local API     │                      │ (its layer share)│
        └─────────────────┘                      └──────────────────┘
```

## Pieces

- **Hub** (`server/pool-hub`).
  - Admits trusted nodes and plans one copy across every lending machine
    (spread policy). It picks the head and the per-machine shares and hands
    out signed roles in a generation.
  - It routes requests to the serving head and keeps the credits ledger.
  - It holds state in memory, except the ledger. After a restart it adopts
    the copy the nodes still run.
- **Node** (`client/node`, the `hyverk-node` binary, packaged in "MeshKore
  LLM.app" on macOS).
  - Measures the machine and lends a share of GPU or unified memory.
  - Downloads only from `data.meshkore.com` and verifies sha256.
  - Runs pinned llama.cpp b12977 engines: `llama-server` as head and
    `ggml-rpc-server` as worker.
  - Serves the owner a free OpenAI API on `127.0.0.1:17080`.
  - Updates itself from signed releases.
- **Shared** (`shared/pool`): catalog, placement, budget, signed protocol,
  identity and release manifest, used by both sides.
- **Links.** Nodes link directly over iroh QUIC: on the LAN when they share
  one, or hole-punched over the internet. Our own relay at
  `llm.meshkore.com/relay` is the fallback. No third-party network service
  is used.

## One request

1. A caller hits the front door with a key or a `MeshKore-Sig` signature.
   The hub checks the plan or credits and queues the request in FIFO order.
2. The hub sends it to the head's `llama-server`. The head computes its own
   layers and calls each worker's RPC server for theirs, once per token, in
   order.
3. The answer streams back. The head reports tokens, the hub books them in
   the ledger, and the machines earn in proportion to their shares.

Decode is bound by per-stage compute and the RPC round trips per token, not
by bandwidth. The 2026-11-24 decision kept llama.cpp RPC over a stage
pipeline (POOL22).

## Legacy code in the repo

`server/coordinator`, `server/rag`, `server/sandbox`, `inference/`,
`training/` and `client/cli` are the earlier Hyverk system (LoRA training,
Python layer forward). They are not built into the pool and nothing deploys
them. Their old docs are in `../archive/`.

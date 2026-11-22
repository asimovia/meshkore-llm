---
title: Overview
updated: 2026-11-22
---

# Overview

- MeshKore LLM is a collaborative pool. Volunteer machines lend memory (50%
  by default) to serve one open-weights LLM too big for any one of them.
  Owners use the pool through their own node.
- Hub: `hyverk-pool-hub`, at https://llm.meshkore.com. It is a tenant of
  Fly app `meshkore-agents-host`. It plans clusters, authorizes links,
  relays when there is no direct path, and serves the dashboard, docs and
  `/try`.
- Node: `hyverk-node` (CLI), or the desktop app (Tauri) on macOS. It runs
  llama.cpp b12606 (`llama-server` head, `ggml-rpc-server` workers) on
  loopback and serves an OpenAI-compatible API on `127.0.0.1:17080`.
- Data plane:
  - llama.cpp RPC split by layers, carried by direct iroh QUIC links
    between nodes;
  - the hub relays when no direct link can be made;
  - workers load weights from their own GGUF;
  - nodes download the model from our R2 mirror (`data.meshkore.com`).
- Pool model: `qwen3.6-27b-q8`, fixed. More machines make more clusters.
- Project page: https://meshkore.com/llm.
- Roadmap: `roadmap/initiatives/open-llm-pool.md`. Latest handoff:
  `docs/handoff/2026-11-22.md`.
- The legacy coordinator and training code are still in the tree, frozen.
- MeshKore (`.meshkore/`) is the collaboration layout, pinned to edition 40
  (`STANDARD_VERSION`). It is not the inference runtime.

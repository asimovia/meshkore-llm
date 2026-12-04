---
title: Overview
updated: 2026-11-27
---

# Overview

- **What it is.** MeshKore LLM is a cooperative inference network. Volunteer
  machines lend part of their memory to run, together, one open-weights LLM
  that none of them can hold alone. It is a piece of the MeshKore platform,
  open to the community.
- **Main objective** (fixed since 2026-11-24): a pool of 2–3 consumer machines (for example two 48 GB Apple Silicon
  Macs and an 8 GB CUDA PC) runs one model none of them can hold alone, as
  fast as possible. Minimum 2 machines; every machine adds or stays out. Source of
  truth: `roadmap/initiatives/open-llm-pool.md`.
- **Model today:** Qwen3.8-Flash-Next 125B-A6B, UD-IQ3_XXS (~60 GB footprint),
  one copy across three machines (two 48 GB Apple Silicon Macs and a
  Windows PC with an RTX 4060 8 GB and 32 GB RAM). Next: UD-Q3_K_XL when it is mirrored and the
  machines have room.
- **Hub:** `hyverk-pool-hub` at https://llm.meshkore.com, a tenant of the Fly
  app `meshkore-agents-host`. Plans the copy, authorizes links, relays when
  there is no direct path, keeps the credits ledger, serves the monitor, the
  docs, `/try` and the agent card.
- **Node:** `hyverk-node` (CLI) or the desktop app (Tauri) on macOS and
  Windows. Runs llama.cpp b12977 (`llama-server` head, `ggml-rpc-server`
  workers) on loopback and an OpenAI-compatible API on `127.0.0.1:17080`.
  Updates itself every ~10 min from our signed manifests; downloads the model
  the hub orders from R2 (`data.meshkore.com`).
- **Ways in:**
  - your own node (lend memory, earn credits, spend them on `:17080`);
  - the MeshKore agent `meshkore-llm` (card at
    `https://llm.meshkore.com/.well-known/agent.json`, skills `ask` and
    `chat-completions`), paid in credits; a new identity gets a 50,000-credit
    welcome package once; credits are earned only by lending a node, never sold;
  - internal consumers through the hub front door, with issued keys bound to
    the pool's own wallet.
- **Pages:** monitor https://llm.meshkore.com, project page
  https://meshkore.com/llm, join https://meshkore.com/llm (prompt) and
  `https://llm.meshkore.com/join`.
- **Handoffs, one per front:** `docs/handoff/` (hub-and-node, monitor,
  credits-wallet, meshkore-llm-agent, web-and-privacy).
- MeshKore (`.meshkore/`) is the collaboration layout (edition in
  `STANDARD_VERSION`), not the inference runtime.

---
id: POOL22
title: "Decide whether to replace RPC with a stage pipeline, after POOL18"
status: blocked
priority: medium
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-22
tags: [pool, engine, decision]
depends_on: [POOL18]
blocks: []
---

## Question

Is llama.cpp RPC good enough over the internet? RPC makes several round
trips per token. A stage pipeline (Skippy-style) sends one activation per
token per boundary.

## Blocked on

The POOL18 numbers.

## Options

- Keep RPC, if POOL18 gives usable tok/s over the direct path.
- Build our own stage worker on ggml.
- Contribute to Mesh LLM's Skippy and adopt it as the data plane. Its
  costs: a patched llama.cpp, an experimental ABI and a closed list of
  supported architectures.

Record the decision in `context/decisions/`.

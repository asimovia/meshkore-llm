---
id: POOL3
title: "Node pool mode: budget, engine supervisor, model store"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-20
tags: [pool, llama.cpp]
depends_on: [POOL1]
blocks: [POOL4, POOL5]
---

## Scope

`client/node/src/pool/`, enabled with `[node.pool] enabled = true`.

- Host detection (RAM, Apple unified memory, NVIDIA VRAM) and budget.
- Identity key and settings under the state dir, key file mode 0600.
- Engine supervisor for `llama-server` (head) and `ggml-rpc-server`
  (worker): low process priority, logs to file, clean stop, exit reported.
- Model store: config override, own cache, Ollama blobs by sha256; size and
  hash check cached; resumable download with a disk space check.
- Session with reconnect and backoff; lending switch and budget changes
  applied live.

## Done when

A node joins, serves as worker or head, and leaves without orphan
processes. Met on the local run of 2026-11-20.

---
id: POOL48
title: "A worker that restarts does not take its head down"
status: todo
priority: medium
owner: llm
category: inference
initiative: open-llm-pool
created: 2026-11-26
updated: 2026-11-26
tags: [pool, llama.cpp, rpc, stability]
depends_on: [POOL41]
blocks: []
---

## Why

In llama.cpp (b12606) a head whose RPC server goes away aborts:
`ggml-rpc.cpp:696: Remote RPC server crashed or returned malformed
response`. So any worker restart (a node update, a crash, the owner
quitting the app) takes the whole copy down, and Qwen3.8 reloads for about
fifteen minutes. A single canary install therefore costs a full reload,
which is why node releases have to go out in one quiet window (W1).

## What

The head survives a worker that comes back:

- When an RPC connection drops, the head does not abort: it marks the
  device lost, fails the requests in flight with a clear error, and waits
  for the worker to accept connections again.
- On reconnect it re-sends the tensors that device held (the worker's
  RPC cache, `-c`, and the node's local seeding make that a read from the
  worker's own disk, not the link) and resumes serving.
- The hub keeps routing to the copy once the head says it is whole again.

## How (sketch)

- A patch on our pinned llama.cpp build (ggml-rpc client side): reconnect
  with backoff instead of `GGML_ABORT`, keep the tensor list per device and
  replay `set_tensor` / `set_tensor_hash` on reconnect.
- Build and pin it like the current engines (SHA256SUMS, signed packages).
- Offer the patch upstream.

## Done when

- A worker's `ggml-rpc-server` killed and restarted under a serving head:
  the head keeps running, the copy serves again within a minute, no
  reload of the head's own weights. Negative control: the unpatched
  engine aborts in the same test.
- W1's "one quiet window" rule for node releases can be relaxed.

Not started: waits for approval.

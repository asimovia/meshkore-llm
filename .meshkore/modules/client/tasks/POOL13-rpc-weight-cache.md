---
id: POOL13
title: "Load worker weights from the local GGUF instead of the relay"
status: todo
priority: medium
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-21
tags: [pool, relay, performance]
depends_on: [POOL9]
blocks: []
---

## Scope

Today the head streams each worker's share of the weights over llama.cpp
RPC: through the hub, about 12 GB per worker for the 35B model split in two,
once per generation. Over a home uplink that is the slowest step of a
replan, and it is the hub's main egress cost.

`ggml-rpc-server -c` caches received tensors by hash on the worker's disk,
so a worker that already has the model file could seed that cache from
its own GGUF before the head connects. Check the cache format at the pinned
llama.cpp commit, write the seeding step in the node, and measure the load
with and without it.

## Done when

A replan with a worker that has the GGUF locally moves less than 1% of the
share through the relay, measured on the hub's `relay_bytes`.

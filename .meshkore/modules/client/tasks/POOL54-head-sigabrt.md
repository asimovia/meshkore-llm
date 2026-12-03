---
id: POOL54
title: "Head llama-server aborts (SIGABRT): find the cause"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-30
updated: 2026-11-30
tags: [pool, engine, llama.cpp, reliability]
depends_on: []
blocks: []
---

## Symptom

The head's `llama-server` (Qwen3.8-Flash-Next 125B UD-IQ3_XXS, a copy on 3
machines) exits with `head exited: signal: 6 (SIGABRT)`. Front-door requests
fail with "connection error" shortly before. The aborts lined up with hub
deploys (e.g. v92, v95).

## Finding

Every crash report has the same backtrace: `ggml_abort` ←
`rpc_dispatcher::work()` (libggml-rpc). llama.cpp's RPC client aborts by
design when a worker's connection fails (`ggml-rpc.cpp:696`, `GGML_ABORT`).
So the head did not run out of memory and Metal did not fail: **a
head↔worker RPC link dropped**.

## Cause

A hub deploy restarts the iroh relay, which runs on the same host. The relay
asks the hub who may use it, and until each node had said hello again it
refused them ("not authorized" in the relay log). Their relay clients backed
off, the head-to-worker RPC link that rode the relay closed about a minute
later (`LastOpenPath`), and llama.cpp aborted the head on the lost RPC peer.
Links of machines behind proxies or VPNs are the ones most likely relayed.

## Fix (hub only, commits e120788 + 61ad49f)

- The link history keeps the relay endpoint ids of the pool's nodes; a
  restarted hub admits them on the relay for 10 min. A hub with no such
  history keeps the relay open for 2 min after it starts.
- A head SIGABRT is not benched the first time in 30 min: the copy reforms
  at once. (POOL56 later replaced the "second abort benches the head" rule
  with worker strikes.)

Not patched: llama.cpp's abort itself. We ship upstream builds, and a worker
that loses its link also loses the tensors it held, so the copy must reform
anyway.

## Verified

- A hub deploy (v96) with the copy serving kept the same generation and all
  members, with no relay refusals.
- Kill test: killing a worker's `ggml-rpc-server` mid-answer ends the request
  with a clean error and benches the worker, as expected for a real crash.

## Follow-ups

- Stepping down to a model the head must download, while the benched
  machine returns in 5 min, costs more than it saves.
- A member that cannot hold its share on disk gets it pushed over the link
  on each reform (about 20 min over Wi-Fi): see POOL56 and POOL69.
- A member behind a VPN tunnel whose hub session drops every few minutes
  destabilises the copy: see POOL56.

## Done when

The cause is named from a backtrace, and fixed or worked around with a
test, or a llama.cpp upstream issue is filed and linked here. Met.

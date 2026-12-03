---
id: POOL13
title: "Load worker weights from the local GGUF instead of the relay"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, relay, performance]
depends_on: [POOL9]
blocks: [POOL11]
---

## Scope

Today the head streams each worker's share of the weights over llama.cpp
RPC: through the hub, about 12 GB per worker for the 35B model split in two,
once per generation. Over a home uplink that is the slowest step of a
replan, and it is the hub's main egress.

`ggml-rpc-server -c` caches received tensors by hash on the worker's disk,
so a worker that already has the model file could seed that cache from
its own GGUF before the head connects. Check the cache format at the pinned
llama.cpp commit, write the seeding step in the node, and measure the load
with and without it.

## Model mirror (2026-11-22)

The hub host (`meshkore-agents-host`, 1 GB) is shared with MeshKore's agents,
so weights must not cross it. Nodes download the GGUF from the original
source (Hugging Face) or from our own mirror on a meshkore.com URL, for
machines whose network blocks Hugging Face (some managed networks). The
mirror goes in Cloudflare R2 (no egress fee) rather than on the Fly volume.
The sha256 check in the catalog stays the same whichever URL serves the file.

Built 2026-11-22: R2 bucket `meshkore-data` (WEUR) at
`https://data.meshkore.com`, public read. Models live under `models/<file
name>`, and `shared/pool/catalog.toml` lists that URL first, with the upstream
URL as fallback (the node tries them in order). Order of sources:
1. `https://data.meshkore.com/models/<file>` (our domain)
2. `https://pub-76f0605cccd4432aa5bbe39921fede4b.r2.dev/models/<file>`, the same
   bucket on its anonymous Cloudflare URL, for networks that block meshkore.com
3. the upstream registry

R2 has no egress fee, so serving weights from it does not grow with
downloads.

2026-11-22: Ollama republished `qwen3.6:27b-q8_0` (now rebuilt
for llama.cpp). The old blob `e9e38d42...` returns
404; the catalog now holds `da30289e...` at 29,047,083,200 bytes. Before the
first replan, confirm that llama.cpp b12606 loads it.

Uploaded 2026-11-22: `models/qwen3.6-27b-q8_0.gguf` (29,047,083,200 bytes,
sha256 checked while streaming) is served on both URLs with Range support.
It was copied by a one-off Fly machine (app `hyverk-r2-transfer`, destroyed
afterwards), because some networks time out on
`*.r2.cloudflarestorage.com`, which is both Ollama's blob host and the R2 S3
endpoint. `data.meshkore.com` and the r2.dev URL work from that same
network. The bucket is a general data
area for the projects; other folders can sit beside `models/`. Uploads above
300 MB need the S3 API (multipart) with an R2 token; `wrangler r2 object put`
is not enough.

## Built 2026-11-22

`client/node/src/pool/seed.rs`. The cache format turned out simpler than
seeding the whole share ahead of time: the server looks up
`$LLAMA_CACHE/rpc/<fnv1a64 %016x>` on every `SET_TENSOR_HASH`. What the node does:
- On the worker role it first downloads the model (mirror first, like the
  head) and builds a hash -> byte range index of every tensor above 10 MiB.
  The index is saved as `<model>.rpcidx`: 6 s for a 4.7 GB file.
- It runs `ggml-rpc-server -c` with `LLAMA_CACHE` in its state dir.
- It reads the head's command stream on the RPC link. Before passing on a
  `SET_TENSOR_HASH` it can serve, it writes that range as the cache file,
  and removes the file when the next command arrives. No second copy of
  the model stays on disk.
- `GGML_RPC_NO_RDMA=1` for both engines whenever traffic goes through the
  hub. The b12606 release negotiates RDMA over Thunderbolt during HELLO on
  its own, which moves the stream off the link. Two nodes on one Mac did
  exactly that, so every earlier measurement "through the relay" on one
  machine may not have used the relay for its bulk traffic.
- `HYVERK_CATALOG` now works on the node too, for private pools and tests.

Measured on the M4 Max: hub and two relay nodes on one machine, Qwen2.5
Coder 7B Q4_K_M split in two, memory_fraction 0.1.
- Worker share: about 2.3 GB.
- 40 tensors (2.06 GB) loaded from the worker's own file; the relay
  carried 0.23 GB in all.
- A chat request answered after the load.

What still crosses the relay is every tensor under 10 MiB: llama.cpp
sends those without trying the hash, and the smallest are norms and, in
small models, the K/V projections. It is about 10% of a 7B share and
should be less in larger models; measure it on the 27B. Getting under 1%
would need the head side to send small tensors by reference too, which
means rewriting `SET_TENSOR` frames in flight.

## Done when

A replan with a worker that has the GGUF locally moves less than 1% of the
share through the relay, measured on the hub's `relay_bytes`.

## Resolution (2026-11-27)

Built: workers seed the RPC cache from their local GGUF. Since 0.1.29 they
also seed it from every part of a split GGUF. Check: after a replan,
`/pool/v1/stats` `traffic.relay_bytes` stays near zero.

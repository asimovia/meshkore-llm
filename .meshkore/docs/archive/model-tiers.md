---
title: "Model tiers by pool size"
category: architecture
updated: 2026-11-20
owner: hyverk-lead
status: draft
---

> Archived 2026-11-27: a draft ladder and the 2026-11-20..24 measurements on Qwen3.6. Production pins Qwen3.8-Flash-Next 125B (POOL41); current speed and limits are in `handoff/hub-and-node.md`, the ladder plan in `roadmap/initiatives/model-ladder.md`.


# Model tiers by pool size

Which open-weight reasoning model the pool can serve, given how many machines
are online and how much memory each one lends. The pool always serves the
strongest model that fits under the host budget with replication. When the
pool grows past the next row, the model moves up.

Figures are estimates from public model cards (November 2026). Every row is
validated with a measured run before it goes live.

## Assumptions

- **Host budget:** a node lends at most 50% of its memory by default. A Mac
  with 48 GB lends about 22 GB to weights after OS overhead. An RTX 4060 lends
  4 GB of VRAM.
- **Footprint:** weights in the format below, plus 15% for KV cache (32K
  context, a few concurrent requests) and buffers.
- **Replication:** every layer range lives on at least two nodes, so one
  machine going offline does not stop the model. The "with replication"
  column is the real target for the open pool. The "minimum" column is for a
  trusted LAN cluster that accepts downtime.
- **Machine unit:** "Mac 48" means a 48 GB Apple Silicon machine at the
  default budget. Larger machines count for more (a 128 GB Mac at 50% is about
  three units).

## Tiers

| Tier | Model | Params (total / active) | Weights | Footprint | Mac 48 min | Mac 48 with replication | License |
|------|-------|-------------------------|---------|-----------|-----------:|------------------------:|---------|
| T0 | Qwen3.8-27B | 27B dense | 31 GB FP8 | ~36 GB | 2 | 4 | Apache 2.0 |
| T1 | DeepSeek-V4-Flash-0731 | 284B / 13B | 167 GB FP8 + FP4 experts | ~192 GB | 9 | 18 | MIT |
| T2 | GLM-5.3-Flash | 320B / 18B | 328 GB FP8 | ~377 GB | 18 | 36 | MIT |
| T3 | DeepSeek-V4.1-Flash | 552B / 16B decode | 510 GB FP8 + FP4 experts | ~587 GB | 27 | 54 | MIT |
| T4 | GLM-5.3 | 753B | 756 GB FP8 | ~870 GB | 40 | 80 | GLM-5.3 License |
| T5 | Kimi K3 | 2.8T / 104B | 1,561 GB MXFP4 (QAT) | ~1,795 GB | 82 | 164 | Kimi K3 License |

Reference points that are not on the ladder:

- **gpt-oss-120b** (65 GB, Apache 2.0) fits four Mac 48 units but scores below
  Qwen3.8-27B on reasoning benchmarks (GPQA Diamond 80.1 against 89.2). It
  is not an upgrade over T0.
- **Qwen3.8-Flash-Next** (125B / 6B) scores well, but its license needs a
  separate agreement for model-as-a-service use, which is what a public pool
  is.
- **Community 4-bit builds** (GGUF Q4) roughly halve the FP8 footprint, so
  GLM-5.3-Flash at Q4 is about 10 Mac 48 units. Quality of a post-training
  quantization is unknown until measured. Kimi K3 and gpt-oss were trained at
  MXFP4, so their published scores already are the quantized scores.

## Licenses

MIT and Apache 2.0 allow a free shared service with no extra terms. The GLM-5.3
and Kimi K3 licenses add conditions for model-as-a-service businesses above a
revenue threshold. A tier with a custom license goes live only after the terms
are read against how `llm.meshkore.com` is run.

## Speed

Tokens pass through every layer range in order, so one request runs on one
node at a time. Splitting a model does not make one request faster than a
single machine that could hold it; what it buys is the ability to hold the
model at all, and more total throughput when many requests run at once.

Decode speed for a mixture-of-experts model is bound by memory bandwidth of
the active experts, so each stage is fast. The cost that grows with the pool
is network latency: every hop between nodes adds one round trip per generated
token.

| Hops per token | Round trip per hop | Network cost per token | Ceiling from network alone |
|---------------:|-------------------:|-----------------------:|---------------------------:|
| 2 (LAN) | 1 ms | 2 ms | ~500 tok/s |
| 9 (same city) | 10 ms | 90 ms | ~11 tok/s |
| 27 (same region) | 20 ms | 540 ms | ~2 tok/s |
| 27 (cross continent) | 80 ms | 2.2 s | ~0.5 tok/s |

A reasoning model writes thousands of thinking tokens before the answer, so
the bottom rows mean answers in tens of minutes. The scheduler keeps hops low:
fewer and larger nodes per route, and routes built from nodes close to each
other.

## Measured

> 2026-11-22: the "through the relay" runs below were on one machine. The
> b12606 RPC client negotiates RDMA over Thunderbolt on its own, so bulk
> traffic may have skipped the relay. Nodes now set `GGML_RPC_NO_RDMA` on
> hub links (POOL13). Repeat these numbers on two machines.

Phase 1 runs on llama.cpp (`llama-server` head plus `ggml-rpc-server`
workers) at commit `8e78624`, flash attention on, KV cache at q8_0, 32K
context per slot, two slots. Generation speed is the llama.cpp `timings`
figure for a reply of about 400 tokens.

| Date | Model | Machines | Split | Prompt tok/s | Generation tok/s | Ready after assignment |
|------|-------|----------|-------|-------------:|-----------------:|-----------------------:|
| 2026-11-20 | Qwen3.6-35B-A3B Q4_K_M | 1 x M5 Pro 48 GB, fraction 0.55 | none | 54 to 180 | 25.3 | 5 s (file in page cache) |
| 2026-11-20 | Qwen3.6-35B-A3B Q4_K_M | 2 nodes on the same M5 Pro, fraction 0.3 each | layers over loopback RPC | 24 | 22.6 | 68 s |
| 2026-11-21 | Qwen3.6-35B-A3B Q4_K_M | 2 nodes on the same M5 Pro, fraction 0.3 each | layers, direct RPC on loopback | 23 to 143 | 49 to 52 | 26 s after serving starts |
| 2026-11-21 | Qwen3.6-35B-A3B Q4_K_M | 2 nodes on the same M5 Pro, fraction 0.3 each | layers, RPC through hub links on loopback | 23 to 143 | 40 to 41 | 31 to 35 s |
| 2026-11-24 | Qwen3.6-35B-A3B Q8_0 | M5 Pro 48 GB (head, 0.5) + M4 48 GB behind a corporate proxy (worker, 0.9), different networks | layers, iroh via number 0's relay, RTT 109 ms (rate-limited) | 2.8 to 3.3 | 4.6 to 5.4 (one request stalled 11 min) | about 4 min |
| 2026-11-24 | Qwen3.6-35B-A3B Q8_0 | same pair, head on the M4 | layers, direct QUIC path (hole punched through our relay), RTT 21 ms | 2.8 to 3.3 | 1.5 to 2.4: both hosts swapping (94-95 % swap used) | about 3 min |

The two-node rows run both halves on one GPU, so they measure what the RPC
layer costs and not what a second machine adds. The 2026-11-20 run was
slower for reasons not isolated (thinking was on in some requests, and the
GPU was shared with other work); the 2026-11-21 direct and relay rows ran
back to back with thinking off and are the ones to compare: the relay costs
about 20% on loopback. Over the internet each RPC call per token also pays
the round trip to the hub, which these rows do not include. Time to first
streamed byte through an API link was 162 ms for a short prompt. The next
2026-11-24 rows are the first over the internet. Invariant from this: no host may swap. With both
hosts swapping the network is not the bottleneck: a direct 21 ms path was slower
than a 109 ms relay with less memory pressure. A thinking request ("explain
Tetris theory") took 9 s to the first token, 309 s of reasoning (533
tokens) and 510 s in all (1,124 tokens, 2.2 tok/s). The floor model moved
to Q6_K (decision 2026-11-24-pool-floor-q6); the next rows are Q6_K on the
two Macs plus the RTX 4060 PC, then the PC lending RAM too (POOL28).

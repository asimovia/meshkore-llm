---
id: POOL22
title: "Decide whether to replace RPC with a stage pipeline, after POOL18"
status: done
priority: medium
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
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

## Measurements 2026-11-24 (main objective: three machines, one model none holds alone, max speed)

Local, on the second Mac (M4 Max), both halves on its GPU, RPC through a proxy adding
50 ms each way (100 ms RTT), b12606, thinking off, 200 tokens:

| Setup | tok/s | RPC waits per token |
|---|---|---|
| Qwen3.5-0.8B, plain RPC | 8.6 | 1 `GET_TENSOR` (plus ~7 fire-and-forget sends) |
| Qwen3.6-35B-A3B Q6_K, plain RPC | 8.0 | 1 |
| 0.8B, `--spec-type draft-mtp`, n_max 3 / 6 | 1.65 / 0.93 | MTP head sits on the remote last layer: one wait per drafted token; 35 % accepted |
| 0.8B, `draft-simple` with itself as draft on the head (100 % accepted), n_max 4 / 8 | 2.7 / 4.7 | verifying a batch on this hybrid (SSM) model costs more waits than it saves |

Findings:
- RPC itself costs one round trip per token, for the MoE too. At 100 ms
  RTT that alone allows ~8 tok/s.
- Speculative decoding through RPC loses on this architecture. It belongs
  in the stage pipeline, where a verification pass is one trip around the
  ring and recurrent state rolls back locally in each stage.
- The real pool runs at 2.0-2.2 tok/s whether the path is 13 ms direct or
  103 ms: the network is not what limits it today. The common factor of all
  slow runs was the head host.

Root cause of the slow real pool: a head under host memory pressure
decoded at 733 ms per token with 2.4 GB/s of page-ins. llama-server mapped
the GGUF, and macOS evicted the mapped weights and read them back on every
token. Rule since 0.1.11: the head starts with `--load-mode none` (weights
resident in engine buffers), and a host under memory pressure must not
hold the head.
Links measured: head-capable Mac ↔ worker PC direct 13-18 ms; second Mac ↔
head-capable Mac direct 103-127 ms; second Mac ↔ worker PC relay only, 272 ms. The pipeline must place
consecutive stages by RTT, and the far machine at one end.

## Bake-off 2026-11-24 night: Mesh LLM v0.80.0 (Skippy stages) vs our RPC

- Mesh LLM on the second Mac (M4 Max, on battery + Low Power Mode, 31 GB
  cap) and the worker PC (RTX 4060, 7 GB), our same Q6_K GGUF, through our own relay
  (relay-guest invites, `3c95572`, hub v57), direct path 8-10 ms. Split
  certified for qwen35moe. Planner insists on 64k context minimum; it ran
  with `--ctx-size 16384`, 1 lane.
- Skippy, 2 stages: 4.4-4.9 tok/s, first token 1.3-1.4 s (warm).
- Our RPC, head-capable Mac as head (0.1.11, memory pressure cleared) +
  worker PC GPU-only,
  same evening: 4.0-4.4 tok/s, first token 4.8-6.4 s.
- Reading: on links this short, one stream is bound by per-stage compute,
  not by RPC round trips; Skippy wins on prompt processing (first token ~4x
  faster), not on decode. Its 64k-context minimum costs memory we do not
  have to spare. Managed hosts cannot run third-party binaries, so
  adopting it means building Skippy into our own app.
- Biggest levers left for one stream: no throttled host (plugged in, no
  Low Power Mode, no memory pressure), the fastest GPU holding the largest
  share, and speculative decoding inside a stage pipeline (Skippy has native
  MTP for Qwen MoE; our MTP GGUF is staged at ~/.cache/hyverk/mtp-staging).

Worker PC stage check (2026-11-25, Qwen3.5-0.8B Q8_0, b12606 CUDA,
RTX 4060 PCIe 4.0 x8): GPU direct 208.7 tok/s; through a local
ggml-rpc-server 170.0; half and half 163.6. RPC on Windows costs ~20 %,
not the 3-5x the pool shows with the worker PC in a copy. The loss is on the
path between machines (link layer, path choice direct/relay, or our
forwarders on Windows), not in the GPU or llama.cpp. Next: per-link timing on the
real RPC stream and per-node stage speed reported to the hub (POOL21), so
placement keeps a node out while it slows a copy.

## Resolution (2026-11-27)

Decided 2026-11-24: keep llama.cpp RPC. The Skippy bake-off (numbers above)
showed decode bound by per-stage compute on short links, not by RPC
round trips. A stage pipeline would also need a third-party engine in our
signed app. Revisit only if POOL48 or speed work shows RPC round trips dominate.

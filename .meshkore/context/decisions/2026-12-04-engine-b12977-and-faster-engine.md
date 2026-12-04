---
title: "Engine: llama.cpp b12977, copies by engine build, no engine swap yet"
date: 2026-12-04
status: accepted (engine pin, build groups); open (speed bake-off)
initiative: qwen4-and-faster-engine
task: POOL76, POOL15
---

# Engine: llama.cpp b12977, copies by engine build, no engine swap yet

## Decision

1. **Pin llama.cpp b12977** (= v1.1.1, 2026-12-04; Qwen4 support landed in
   b12969). `v1.1.1` itself has no binaries; the `bNNNNN` tags still do,
   with the same asset names, so the packaging scripts only change the tag.
   Our patch is `packaging/llama.cpp/meshkore-b12977.patch`: the RPC hash
   path is now one helper (`rpc_set_tensor_from_cache`), so the head-side
   hash index hooks in there; the loader check is unchanged.
2. **A copy forms only from nodes on one engine build (POOL15).** b12977
   speaks RPC protocol 11, b12606 protocol 10: a mixed copy never loads.
   Nodes report `caps.engine_build` (0.1.40+); a node that does not report
   it is taken as b12606. The hub plans each (trust, build) group apart and
   offers a group only the models its build loads (`min_engine_build` in
   the catalog; Qwen4 needs 12969). A group whose engine cannot load the
   fixed model steps down at once.
3. **No engine swap.** No engine outside the llama.cpp family meets all
   hard constraints (mixed macOS/Windows/Linux in one copy, layer split
   over WAN links, each node storing only its layers, sandboxed child
   process, `qwen4exp`):
   - MLX distributed / exo: macOS and Linux only, no Windows; LAN or
     Thunderbolt peers.
   - vLLM, SGLang: no native Windows or Apple Silicon pipeline parallel.
   - mistral.rs: multi-machine mode is tensor parallel, Linux only.
   - Parallax: WAN-minded, but GPU backends are Linux only and no
     `qwen4exp`.
   - prima.cpp, Petals, distributed-llama: no Qwen4; Petals and
     distributed-llama are not maintained for our case.
   - Mesh LLM: the closest match (Metal, CUDA, Vulkan; layer-range stages
     over iroh QUIC; `qwen4exp`; MTP on splits). It is itself a patched
     llama.cpp, so it is a bake-off candidate, not a different engine.

## What was checked against b12977 (not assumed)

- RPC framing `cmd:u8 | size:u64 | body` is the same; `SUPPORTS_OP` is
  added at the end of the command enum, so `SET_TENSOR_HASH` is still 7
  and the node's relay and seeding (`seed.rs`) work unchanged.
- `rpc_tensor` and the hash request layout are identical.
- The layer split in `llama_model::load_tensors` is identical (the node's
  `layers_for` mirrors it), device names are still `RPC<n>[endpoint]`,
  and `GGML_RPC_NO_RDMA` / `LLAMA_CACHE` still exist.
- `llama-server --version` now prints `version: 1.1.1-dev (build 12977,
  commit ...)`; the node parses it (test `reads_the_engine_build`).

## Open: the speed bake-off (needs the real pool)

The initiative asks for tokens/s measured on our machines. Not done yet:
it needs the two Macs and the worker PC on one build. To run, in order:

1. **b12606 vs b12977, same model (Qwen3.6 35B Q8_0), same layout.**
   Decode tok/s single stream and with 2 slots, time to first token.
   Must not regress.
2. **b12977 with MTP on vs off** on Qwen4-35B-A3B (`--spec-type
   draft-mtp`, `-md mtp-Qwen4-35B-A3B-Q8_0.gguf`, draft depth 2; vendor
   and Unsloth report ~1.3x on one machine). Over a split every verified
   token costs a round trip to each worker, so several tokens per trip
   should pay off more than on one machine. Record acceptance rate.
3. **Mesh LLM** (v0.80+) on the same three machines and model: tok/s,
   time to first token, per-node disk and RAM, whether each node stores
   only its stage, and whether it runs sandboxed as a child process.

Switching engines, or turning MTP on in the head, is a separate task,
created only if these numbers say so.

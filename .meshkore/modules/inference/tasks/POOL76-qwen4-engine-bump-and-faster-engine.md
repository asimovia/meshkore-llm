---
id: POOL76
title: "Qwen4: bump llama.cpp, add Qwen4-35B-A3B, study a faster engine"
status: in_progress
priority: high
owner: llm
category: inference
initiative: qwen4-and-faster-engine
created: 2026-12-04
updated: 2026-12-04
tags: [engine, model, catalog, qwen4, performance]
depends_on: []
blocks: []
---

Read the initiative `qwen4-and-faster-engine` first: it has the state as of
2026-12-04 and the four lines of work.

To do, in order:
- Re-check Hugging Face (`Qwen` org), the Ollama library and llama.cpp
  releases for the newest Qwen4 sizes and qwen4 support. Record what is
  out.
- Bump the llama.cpp pin from b12606 to a release with `qwen4`. Rebase
  `packaging/llama.cpp/meshkore-b12606.patch` onto it, and update the
  build scripts, `scripts/POOL.md`, the join docs and the packaging
  scripts that name the build.
- Regression: the 125B (`qwen4exp`) and Qwen3.6 35B still load, split
  and answer at least as fast as before.
- Add Qwen4-35B-A3B GGUF rung(s) to `shared/pool/catalog.toml` (and the
  seed in `client/node/src/pool/seed.rs` if needed). Measure the
  footprint, tokens/s and quality, then decide whether it replaces
  Qwen3.6 as the fallback. Update `model-ladder.md`.
- Faster-engine study (MLX distributed/exo, vLLM, SGLang, mistral.rs,
  llama.cpp MTP/speculative). Measure on the real pool and write a
  decision record. Swapping engines is a separate task, created only if
  the record says so.

Acceptance: the pool serves Qwen4-35B-A3B on the new engine, or a decision
says why not. The ladder and the engine decision are recorded. The
existing rungs show no regression.

## Progress (2026-12-04)

Done in code, all tested:
- **What is out:** Qwen4-35B-A3B and its FP8 are public, with official
  GGUFs from ggml-org. Qwen4-27B is not (401). No Qwen4 MoE above 35B is
  announced. llama.cpp gained qwen4 in b12969; the latest is b12977
  (= v1.1.1). The ladder records each size with its verdict.
- **Engine pin b12977:** the patch is rebased
  (`packaging/llama.cpp/meshkore-b12977.patch`) and the scripts and docs
  are moved. The RPC framing, layer split, device names and every CLI flag
  the node passes were checked against b12977. Node app goes to 0.1.40
  (0.1.39 was built but never published).
- **POOL15**, a prerequisite: copies form per engine build (see POOL15).
- **Qwen4-35B-A3B Q8_0 / Q6_K** are in `catalog-pending.toml` with exact
  sizes, sha256, head reserve and the mapped n-gram table. Q8_0 fits the two
  Macs under 85 % (placement test).
- **MTP opt-in:** a head that finds `<model id>.mtp.gguf` beside the model
  drafts with it (`--spec-type draft-mtp`, on its own device, depth 2), for
  the bake-off.
- **Engine study:** decision
  `context/decisions/2026-12-04-engine-b12977-and-faster-engine.md`. No
  engine outside llama.cpp meets the constraints; the bake-off is defined.

Left, all needing the real pool or the Mac:
1. Mirror the two GGUFs to R2 (`models/qwen4-35b-a3b-q8_0.gguf`,
   `models/qwen4-35b-a3b-q6_k.gguf`) through the S3 multipart path, check
   their sha256, then move both entries into `catalog.toml`. This machine's
   link (~1 MB/s) cannot carry 110 GB.
2. Build the patched macOS engine (`scripts/build-llama-macos.sh`, now
   b12977) and node 0.1.40 for every platform (W1).
3. Deploy the hub before any 0.1.40 node: the grouping must be live first.
4. Bake-off and regression numbers, as listed in the decision record.

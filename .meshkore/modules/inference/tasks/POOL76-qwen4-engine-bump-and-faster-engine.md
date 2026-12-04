---
id: POOL76
title: "Qwen4: bump llama.cpp, add Qwen4-35B-A3B, study a faster engine"
status: todo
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

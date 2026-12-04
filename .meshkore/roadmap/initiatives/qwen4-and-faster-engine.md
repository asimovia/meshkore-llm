---
id: qwen4-and-faster-engine
title: "Qwen4 in the pool, and a faster engine than llama.cpp"
status: active
owner: llm
created: 2026-12-04
updated: 2026-12-04
---

# Qwen4 in the pool, and a faster engine than llama.cpp

Direction only. The executing agent researches, decides and records each
decision under `context/decisions/`.

## Why

The pool must always run the newest open model that fits (main objective,
`open-llm-pool.md`; order of rungs in `model-ladder.md`). Qwen4 started
shipping on 2026-12-03. Separately, llama.cpp is reported to be slow, and
nobody has checked whether a faster engine can serve a model split across
several machines.

## State on 2026-12-04 (verify again, it moves daily)

- **Hugging Face, org `Qwen`:** `Qwen4-35B-A3B` and `Qwen4-35B-A3B-FP8`
  are public (2026-12-03). `Qwen4-27B` (dense) is not public: the API
  returns 401. Transformers 5.26.0 is out; check that it includes `qwen4`.
- **Ollama library:** `qwen4:35b-a3b` with q4, nvfp4, bf16, gguf-bf16 and
  mlx-bf16 tags. The GGUF blob is a possible source for the catalog,
  like the Qwen3.6 entry.
- **llama.cpp:** PR "model: qwen4" was merged on 2026-12-03. The project's
  numbering changed (latest release `v1.1.1`, 2026-12-04). The pool pins
  **b12606** plus `packaging/llama.cpp/meshkore-b12606.patch`, which does
  not have qwen4. There are open PRs about qwen4/qwen4exp quantisation and
  NextN (MTP) heads.
- **Pool today:** Qwen3.8-Flash-Next 125B-A6B (arch `qwen4exp`) is the
  pinned model, and Qwen3.6 35B-A3B is the fallback rung.

## Lines of work

1. **Bump the engine.** Move the pin from b12606 to a llama.cpp release
   that includes `qwen4`. Rebase the meshkore patch onto it. Rebuild the
   engines for macOS, Linux and Windows. Check that the 125B and the 35B
   still load and split as they do now.
2. **Add Qwen4-35B-A3B to the catalog** as the new small rung, replacing
   Qwen3.6 35B as the fallback if it beats it. Use the same quant sizes as
   today (Q8_0 / Q6_K), measure `footprint_bytes`, and compare tokens/s
   and quality against Qwen3.6.
3. **Watch the big rung.** Is there a Qwen4 MoE larger than 35B, the
   `qwen4_moe` successor to Flash-Next? If one appears and fits, it goes
   on the ladder above the 125B, following the usual rule (it must beat
   the rung below). The dense 27B is only worth adding if it beats the
   35B-A3B for the pool. Look again once its weights are public.
4. **Faster engine study.** Is there something faster than llama.cpp for
   a model split across heterogeneous home machines (Macs, CUDA PCs,
   WAN)? Candidates to evaluate, not to adopt blindly: MLX distributed /
   exo (Apple Silicon), vLLM and SGLang (pipeline parallel, CUDA),
   mistral.rs, and the prior art already named in the main objective
   (Mesh LLM, Parallax, Petals, prima.cpp). Also check llama.cpp's own speedups (MTP/speculative
   decoding, the RPC path, flash attention). Hard constraints: mixed
   macOS/Windows/Linux, layers split over the WAN, each node stores only
   its layers (POOL71), the engine sandbox (POOL68). Output: a decision
   record with measured tokens/s on the real pool, not vendor numbers.

## Done when

- The pool runs on an engine version that loads Qwen4, and Qwen4-35B-A3B is
  a catalog rung, or a decision records why not.
- The ladder lists every Qwen4 size checked, with a fits / beats verdict.
- A decision record answers "faster than llama.cpp?" with measurements.

Tasks: POOL76.

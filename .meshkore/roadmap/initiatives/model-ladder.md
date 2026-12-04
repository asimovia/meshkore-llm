---
id: model-ladder
title: "Model ladder: which model the pool runs as it grows"
status: active
owner: llm
created: 2026-11-25
updated: 2026-12-04
---

# Model ladder

> **Running since 2026-11-26:** Qwen3.8-Flash-Next 125B-A6B UD-IQ3_XXS
> (~60 GB footprint) on all three machines, chosen as the smartest model
> that fits (decision 2026-11-26-smartest-model-that-fits). Next on the same
> model: UD-Q3_K_XL. Rung 0 below (Qwen3.6 35B) is the **fallback** (since
> 2026-11-28): when a machine leaves and the pinned model no longer fits for
> 3 min, the pool steps down to the strongest model that does, and climbs
> back once it fits again.

The pool runs the strongest open-weights model it can hold as **one copy**
at a speed worth using (main objective, `open-llm-pool.md`). This page fixes
the order in which we climb. A rung is added to the catalog only when the
pool can hold it **and** it beats the rung below. Never sideways, never down.

Source: a published benchmark chart (2026-11-25), identified as **HLE-Full with
tools** (Humanity's Last Exam), lab-reported scores, high confidence. Specs
from Hugging Face cards and quant listings, researched the same day. Sizes
are GGUF file sizes; the pool needs about **+15 %** on top (KV cache,
buffers: `footprint_bytes`).

## How many machines

Unit: one 48 GB Mac lending **25 GB** (50 %) or **36 GB** (75 %). An 8 GB
CUDA PC (RTX 4060) adds about 7–14 GB. Today the pool lends about **60–70 GB** (FILL_PCT 85, PC on GPU only).

## The ladder (only rungs that beat the one below)

| # | Model | HLE | Total / active | Quant used | File | Pool needs | Macs @25 / @36 GB | llama.cpp | State |
|---|---|---|---|---|---|---|---|---|---|
| 0 | Qwen3.6 35B-A3B | – | 35B / 3B | Q6_K | 29 GB | 34 GB | 2 / 1* | yes | retired 11-26 |
| 1 | Qwen3.5 122B-A10B | – | 122B / 10B | Q4_K_M | 77 GB | 88 GB | 4 / 3 | yes | next rung |
| 2 | DeepSeek V4 Flash (0420) | 45.1 | 284B / 13B | UD-IQ2_XXS / Q4_K_XL | 91 / 155 GB | 105 / 178 GB | 5 / 3 (IQ2); 8 / 5 (Q4) | probably | candidate |
| 3 | GLM-5.3-Flash | 55.3 | 321B / 18B | UD-Q4_K_XL | 200 GB | 230 GB | 10 / 7 | PR #27754 | candidate |
| 4 | GLM-5.3 | 62.5 | 753B / ~40B | UD-Q4_K_XL | 467 GB | 537 GB | 22 / 15 | yes | candidate |
| 5 | DeepSeek V4.1 Flash | 63.9 | 552B+196B / 8–16B | none published | ~500 GB† | ~575 GB | 23 / 16 | not mainline | watch |
| 6 | Kimi K3.1 Pro | 70.0 | 2.8T / 104B | UD-IQ1_S / MXFP4 | 593 / 1,509 GB | 680 / 1,735 GB | 28 / 19 (IQ1) | yes (#31779) | top |

\* One Mac never serves a copy (min 2 machines): rung 0 runs on two.
† Size of the 1017 build's Q4 (501 GB); no quant of the base Flash yet.

Skipped because a smaller rung scores higher: MiniMax M3.1 Flash (48.0,
249 GB), Inkling 2 Small (44.1, 369 GB), DeepSeek V3.2 (40.8, 405 GB),
GLM-5.2 (54.7, 466 GB), Muse Spark Open (43.9, 470 GB, gated), MiMo-V2.6-Pro
(49.4, 554 GB), Kimi K2.5 / K2.6 / K2 Thinking (50–54, 584–624 GB),
DeepSeek V4 Pro (48.2–60.0, ~850–900 GB), Kimi K3 (59.8, same size as
K3.1 Pro). Inkling-Small (47.8, 163 GB) would be a rung but llama.cpp
support is a draft PR; Step 5 Preview (46.5) runs only on a fork.

Rungs 1 and 0 have no HLE-with-tools number on the chart. Measure them on
the same benchmark (or a proxy we can run) before rung 1 replaces rung 0.

## Qwen4 sizes checked (2026-12-04, POOL76)

Qwen4 runs on the same llama.cpp graph as Qwen3.8-Flash-Next (`qwen4exp`)
and needs engine **b12969 or later** (the pool moves to b12977). Scores
below are the vendor's (Qwen's chart on the model card), not measured by us.

| Model | Open weights | Fits the pool | Beats the rung below | Verdict |
|---|---|---|---|---|
| Qwen4-35B-A3B Q8_0 (59.4 GB file, ~34 GB resident + 21.8 GB n-gram table mapped on the head) | yes, 2026-12-03 | yes: two 48 GB Macs, each under 85 % (placement test `qwen4_35b_q8_fits_the_two_macs_with_slack`) | vendor: GPQA 86.9 vs 86.0 and NL2Repo 51.7 vs 29.4 against Qwen3.6-35B-A3B; ties Flash-Next BF16 (6 wins, 6 losses) | **replaces Qwen3.6 as the fallback** once on R2 and measured on the pool (catalog-pending, rank 32) |
| Qwen4-35B-A3B Q6_K (51.0 GB file) | yes | yes | KLD vs BF16 0.048 (Q8_0: 0.036), so close to Q8_0 | floor rung below the Q8_0 (rank 27), replaces the Qwen3.6 Q6_K |
| Qwen4-27B (dense) | no (Hugging Face answers 401) | – | – | look again when public; only worth adding if it beats the 35B-A3B |
| Qwen4 MoE larger than 35B (Flash-Next successor) | none announced | – | – | watch; Qwen4-Max is API only |
| Qwen3.8-Flash-Next 125B (UD-IQ3_XXS) | yes | three machines only | vendor ties the 35B-A3B at BF16; at 3 bits not measured | **stays the top rung**; the Qwen4-35B-A3B Q8_0 vs the 125B IQ3_XXS is to be measured on our prompts |

The Qwen4 rungs carry `min_engine_build = 12969` in the catalog: the hub
plans them only on nodes whose engine loads them (POOL15).

## Rule to climb one rung (POOL35)

All of these, checked by the hub, not by hand:

1. **Better:** the rung's score beats the running model's, on one benchmark.
2. **Supported:** mainline llama.cpp at the build we pin runs it over RPC
   (a draft PR or a fork does not count).
3. **Mirrored:** the GGUF is on R2 (`meshkore-data/models/`) with its
   sha256 in `shared/pool/catalog.toml`.
4. **Fits with margin:** lent memory ≥ footprint × 1.1, stable for 24 h,
   with at least 2 machines and no machine a bottleneck (ESC-2).
5. **Fast enough:** a trial copy measures ≥ 5 tok/s single-stream (the
   current floor); otherwise stay and add machines.
6. **Demand:** with spare capacity and a queue, a second copy of the
   current rung comes before a bigger model (POOL35).

Below rung 1 the pool keeps rung 0. Going down a rung happens only when
machines leave and the bigger model no longer fits (`decide_clusters`).

## Why quality first, then size

At low bits (IQ1/IQ2) large MoE models keep more than a smaller model at
Q4. That is why rung 2 and rung 6 list an aggressive quant. Each one is
benchmarked against the rung below before it is added. If it does not
beat it, the next quant up waits for more machines.

## Open

- Run the benchmark (HLE subset or a cheaper proxy) on rungs 0 and 1 in our
  pool.
- DeepSeek V4.1 Flash: watch for a quant and mainline support.
- Re-check this table when new open models ship. Add a rung only if it beats
  the one below at its size.

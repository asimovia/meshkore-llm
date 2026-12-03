# Hand-over: Qwen3.8-Flash-Next into the catalog (2026-11-25)

Goal: the strongest model that fits in production across the three pool
machines (two 48 GB Apple Silicon Macs, one 8 GB CUDA GPU worker PC; a
fourth Mac may join).

## Choice

Qwen3.8-Flash-Next (Qwen, Aug 2026): 125B total, **6B active**, hybrid
Gated DeltaNet (small KV), plus a 51B n-gram lookup table (the 28.8 GB
shard 4, shared byte-for-byte across quants), 262K context. HLE 35.9 (no
tools), GPQA-D 91.7, LCB v6 91.9 (HF card). llama.cpp arch `qwen4exp`; our
pinned b12606 `libllama.1.dylib` contains `llama_model_qwen4exp`.

Repo: `unsloth/Qwen3.8-Flash-Next-GGUF` (not gated). Split GGUFs, 4 shards.

| id (proposed) | rank | files (bytes, sha256) |
|---|---|---|
| qwen3.8-flash-next-q3kxl | 45 | 00001 10946618 7666000b…; 00002 49742117248 e954cb30…; 00003 10911746208 fcce26b1…; 00004 28800138432 5de8b5db… (total 89.46 GB) |
| qwen3.8-flash-next-iq3xxs | 40 | 00001 10946618 9d5644b3…; 00002 49946027488 aacaff3b…; 00003 4869325888 ef8f14e7…; 00004 28800138432 5de8b5db… (83.63 GB) |
| qwen3.8-flash-next-q2kxl | 35 | 00001 10946618 297e174d…; 00002 49732486272 a4782511…; 00003 1037181344 4dffc4a1…; 00004 28800138432 5de8b5db… (79.58 GB) |

Full sha256 values: `curl -s "https://huggingface.co/api/models/unsloth/Qwen3.8-Flash-Next-GGUF/tree/main?recursive=1"` (field `lfs.oid`).

R2 keys: `models/<lowercased file name>`. Shard 00004 is uploaded once, as
`models/qwen3.8-flash-next-ud-iq3_xxs-00004-of-00004.gguf`; the other two
quants point their shard-4 URL at that object (local file name keeps its
own prefix so llama.cpp's split loader finds it).

## Questions the code must answer before deploy

1. Split GGUF end to end: store (`models.rs`), head engine (`engine.rs`
   passes shard 1), worker `TensorIndex` across shards, `split_bytes`.
2. Where the n-gram table and token embeddings land (head CPU memory?) and
   whether the head's share accounts for them, so no Mac swaps.
3. A realistic `overhead_pct` for this hybrid at context 32768 × parallel 2.
4. Lent at the time ≈ 92.5 GB (each Mac 37.6, worker PC 7.2 GPU + 10.2 RAM).

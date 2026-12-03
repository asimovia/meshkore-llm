---
id: POOL71
title: "Each node stores only the layers it loads (layer blocks on R2)"
status: todo
priority: high
owner: llm
category: inference
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [disk, engine, scale, design]
depends_on: [POOL69]
blocks: []
---

Downloading the full model on every machine is not viable. We want more
machines and bigger models (DeepSeek class on small Windows and Mac
machines). Each machine keeps on disk only what it loads into memory.
Design first; no code until the design is reviewed.

## 1. Where we stand

- **The head needs the whole GGUF.** `llama-server -m model.gguf --rpc …`
  opens the file and, for every tensor placed on a worker, reads its bytes
  and sends them with `SET_TENSOR`. With a worker cache (`-c`), and tensors
  over ~10 MB, it sends `SET_TENSOR_HASH` and falls back to the bytes only
  when the worker lacks them. Either way the head reads every byte to hash
  it, so it must hold the full file.
- **Workers also download the full file today** (POOL13). They do it only
  to seed their tensor cache locally (`Seeder`), so the weights do not
  cross the link.
- **Result:** every member stores 84 GB for the 125B. The head is the hard
  disk bottleneck; the workers are a choice we made.

## 2. Layout on R2: layer blocks, not cuts per machine count

**Recommended: layer blocks of the original file.**
- In a llama.cpp GGUF the tensor data is laid out layer by layer
  (`blk.0.*`, `blk.1.*`, …), with the embeddings and output tensors apart.
- One script per model, once, writes a signed **block index**: the header
  range, a "head piece" (`token_embd`, `output`, `output_norm`), and one
  entry per layer (byte range, sha256 and per-tensor hashes, the same hash
  ggml-rpc uses).
- The file stays on R2 as it is. Nodes fetch byte ranges (HTTP Range),
  each checked against the index. Separate block objects (1–3 GB, a few
  layers each) are optional, if Range proves weak through the CDN; same
  index either way.
- Each node writes its ranges at their own offsets in a **sparse file**:
  the full logical size, with holes that take no disk on APFS, NTFS or
  ext4. llama.cpp and our `Seeder` see an ordinary GGUF; only the node's
  layers are present.
- **Re-planning moves blocks, nothing is re-cut.** A machine joining or
  leaving changes the layers each node holds. A node fetches the blocks it
  gains and drops those it loses, within its cap (POOL69).

**Rejected: pre-cut versions per machine count** (N = 2, 3, 4…).
- Storage grows with every N times every model.
- A split also depends on each machine's memory, not only on N, so the
  cuts would rarely match.
- Every re-plan means a new download. Blocks do all of this better at the
  cost of one small index.

Layers must map to devices exactly. Today llama.cpp derives that from
`--tensor-split`. We pin it instead with `--override-tensor`
(`blk\.(1[0-9]|2[0-3])\.=RPC[host:port]`), so the hub's plan says which
layers each node holds, and the node fetches exactly those.

## 3. Engine path

| | A. Keep RPC + blocks (recommended) | B. Stage pipeline (POOL22) |
|---|---|---|
| How a node holds only its layers | Workers: blocks seed the RPC cache (no engine change). Head: a small llama.cpp patch skips reading worker tensors and sends their hash from the index | Each stage loads only its layers: prima.cpp, Mesh LLM/Skippy, exo (MLX), Petals (PyTorch) |
| Decode speed | Same as today | Same on short links (the 11-24 bake-off: 4.4–4.9 vs 4.0–4.4 tok/s) |
| Prompt and first token | Same as today | About 4x faster first token (Skippy) |
| Start of a copy | Faster: the head stops streaming weights to the workers | Fast |
| Work | Phase 1 about 3–4 days; phase 2 about 4–6 days (patch plus our own llama.cpp builds for Metal, CUDA, Vulkan and CPU in CI) | 3–6 weeks: a third-party or forked engine in our signed app, its own planner and failover, a new protocol |
| Risk | Keeping a patch across llama.cpp updates (small; could go upstream) | Large; managed hosts run no third-party binaries |

**Recommendation: A.** It solves disk without touching speed and keeps
today's engine and protocol. B stays the lever for speed (prompt
processing, speculative decoding), decided apart, as in POOL22.

## 4. Migration without breaking the pool

- **Phase 0 (done, POOL69).** Cap, reserve, and a worker never deletes
  before its copy serves.
- **Phase 1: workers store only their layers. No engine change.**
  - A block index for the 125B and the 35B, signed with the release key
    and listed in the catalog.
  - The hub sends each worker its layer range, pinned with
    `--override-tensor`.
  - The worker fetches only those blocks into a sparse file and seeds its
    RPC cache. It falls back to over-the-link when the index is missing.
  - Old nodes keep downloading the full file. Placement does not change.
- **Phase 2: the head stores only its layers plus the head piece.**
  - The patched llama.cpp ships as a new engine pin, through the canary
    and then everyone.
  - Until a node reports that pin, the hub only makes heads of nodes that
    hold the full file.
- **Then** an index per new model at publish time (W-runbook step).

## First measurable step (phase 1, the 125B on today's 2–3 machines)

| Machine | Role | On disk now | After phase 1 |
|---|---|---|---|
| Worker PC (6.7 GiB lent) | worker | 81 GiB, which it lacks (link only) | about 7 GB, its layers |
| Second Mac (35 GiB lent) | worker | 84 GB | about its share, ~35 GB, plus the 35B reserve (~29 GB) if the cap allows |
| Head-capable Mac | head | 84 GB | 84 GB (phase 2 brings it to its share plus the head piece) |

**Success:** every worker's models folder is at most its share plus the
reserve, the copy serves, tok/s is unchanged, and the copy forms faster.

**Checked on the 125B on 2026-12-02 (UD-IQ3_XXS, 4 split files, 83.6 GB):**
- Part 1 is the header (11 MB).
- Part 2 holds 48 layers in 49.95 GB, plus `token_embd` and `output`
  (0.52 GB each).
- Part 3 holds 5 layers in 4.87 GB.
- Part 4 is one tensor, `per_layer_token_embd`: 28.8 GB, the n-gram table
  the head keeps on its CPU (`head_bytes`).
- Tensors are grouped per layer but not in layer order (92 runs for 48
  layers in part 2). So the index lists per-tensor ranges, not one range
  per layer: same design, a longer index (about 1,200 entries).
- Layers average 0.53 GB (0.07 to 1.36 GB).

So for this model:
- A worker needs only its layers. The worker PC needs about 7 GB.
- The head's piece is large: 29 GB plus about 1 GB, plus its own layers.
  Phase 2 takes the head from 84 GB to roughly 30 GB plus its share.
- The head should be a machine with that disk and RAM, which placement
  already prefers (`head_bytes`).

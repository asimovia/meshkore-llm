---
id: POOL69
title: "Disk: show it, cap it, keep one reserve, never delete before serving"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [disk, availability]
depends_on: []
blocks: []
---

Rule: never delete a servable model before the new one serves.
Regression (0.1.36 rollout): a worker deleted its 35B to make room for the
125B and downloaded 84 GB, and no copy could serve during the download.

## Done (node 0.1.37, hub)

- `max_disk_gb` in pool.toml, and "Disk for models" in the app (No limit,
  50, 100, 200 or 400 GB; the app's choice wins). Space checks and
  downloads count the models already on disk against the cap.
- `prune` keeps the model in use plus one reserve: the biggest complete
  model smaller than it that fits the cap next to it.
- A worker never removes models to make room
  (`make_room(model, may_remove: false)`). It takes its share over the
  link. Once its copy has served for 10 min, it fetches the model to disk
  and the reserve rule applies. A head can only serve from the file, so
  it still makes room.
- The node reports `DiskUse` (models, free, cap) inside `DiskShort`.
  `/node/<id>` shows "Models on disk" and "Disk free"; the app shows
  "Disk: … in models, … free".

## Not done: rolling updates one machine at a time

The node already waits for its turn before it restarts into an update
(`waiting_for_turn`: the hub grants it when no request is in flight). With
2–3 machines in ONE copy, any restart breaks that copy. Updating one
machine at a time would reload it 2–3 times instead of once. W1
deliberately updates them together, after the canary, so the copy reloads
once.

A copy that stays up during an update needs a second copy (more machines),
or the reserve copy served while the main one reloads. The serving gap
came from the download, not from the restart; the reserve rule above
removes that. Proposed for later: step down to the reserve model during
the reload window.

## Question: download only this node's shard?

- **It is viable, for workers only.** llama.cpp's head (`llama-server -m`)
  opens the whole GGUF and pushes each worker's tensors through ggml-rpc
  (`set_tensor`). A worker started with `-c` caches what it receives,
  keyed by tensor hash. A worker could instead fetch only the byte ranges
  of its layers from the mirror (HTTP Range on the GGUF; tensor offsets
  come from the GGUF header) and seed that cache, the way `Seeder` does
  from a local file today.
- **The head still needs the full file.**
- **Integrity:** the catalog's sha256 covers whole files. Range downloads
  need a signed per-tensor hash index per model, which the rpc cache's
  content hash then checks.
- **Cost:**
  - about 2–3 days of work: an index generator and its signature, a range
    fetcher with resume, cache seeding, and tests;
  - re-fetching when the split moves: a membership change moves layers,
    and each move costs that node's share again;
  - every node that may become head still needs the full file, so this
    saves disk only on workers. For example the 8 GB CUDA worker PC
    (6.7 GiB lent against an 81 GiB file).
- **Worth it** for small-budget workers, after the reserve fix.

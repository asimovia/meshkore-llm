---
id: POOL41
title: "Qwen3.8-Flash-Next 125B on the three machines: split GGUFs, spread placement, stable copy"
status: done
priority: critical
owner: llm
category: coordinator
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, placement, model, stability]
depends_on: [POOL16, POOL26]
blocks: []
---

## Why

The main objective is one model that none of the three machines holds alone,
served from all three at the highest speed. That model is
Qwen3.8-Flash-Next 125B-A6B UD-IQ3_XXS: 60.0 GB, split across the three.

## What was done

- **Catalog and files.** Split GGUFs work end to end (`7873341`). The
  n-gram table (28.8 GB) is mapped from the file instead of reserved, with
  `head_mapped_bytes` and `head_bytes = token_embd + 2 GiB` (`04c83f5`).
  UD-Q3_K_XL waits in `shared/pool/catalog-pending.toml` until its parts
  are on the mirror.
- **Downloads.** A worker with no room takes its share over the link
  (`e8b072b`) and clears what the pool no longer uses (`574b482`). The head
  prefetches next to its workers (`87a317a`) and reports load progress, so
  the hub does not time out a load (`a41601f`). The node's own limits are
  removed and a disk short is reported (`86ca540`). Links are logged as LAN
  or internet (`11380e4`).
- **Placement.**
  - Spread policy (`HYVERK_POOL_SPREAD=on`): the copy goes on every lending
    machine (`ce9e28e`).
  - Slack (`HYVERK_POOL_FILL_PCT=85`) applies to Apple unified memory only.
    The worker PC lends all of its VRAM, and `HYVERK_POOL_RAM=off` keeps layers off
    system RAM.
  - The head goes to the Mac with the most free memory (`35b8c88`).
  - A copy whose shares no longer fit is replaced (`4b499d8`).
- **Stability.**
  - A head that restarts no longer knocks down a copy that is still forming
    (`cd51166`).
  - Reconnect and silent grace are 600 s, and the idle limit is 120 s.
  - The node keeps its engine through a dropped session, and the pong
    timeout is 60 s.
  - `session_ends` counts why each session ended (`ca13b11`).
- **Rule.** Node releases go to every machine in one quiet window (W1 §2a).

## Resolution (2026-11-27)

Serving since 2026-11-25 on hub v87 with node 0.1.32 on all three machines:
- head on the head-capable Mac, 29.8 GB;
- second Mac, 23.5 GB;
- worker PC, 6.7 GB on its RTX 4060 (6.3 of 8.2 GB used, no shared-memory spill).

Speed is 1.5–3.1 tok/s for one stream. Check:
`curl -s https://llm.meshkore.com/pool/v1/stats` shows `state: serving`,
`members: 3`, and the `nodes[]` roles and shares.

Still open:
- a worker restart takes the head down: POOL48;
- single-stream speed: see `.meshkore/docs/handoff/hub-and-node.md`.

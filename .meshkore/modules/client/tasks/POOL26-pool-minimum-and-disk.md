---
id: POOL26
title: "Pool minimum is the 35B-A3B Q8 on two machines; nodes manage their disk"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-23
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, hub, node, disk, catalog]
depends_on: [POOL16, POOL13]
blocks: [POOL18]
---

## Why

The decision of 2026-11-23
(`.meshkore/context/decisions/2026-11-23-pool-minimum-model.md`): the pool
offers a model one machine cannot hold, on at least two machines. A broken
download must resume, never fail the whole generation (regression: a
38 GB download that broke at 98%).

## Done when

- The catalog holds only Qwen3.6 35B-A3B Q8_0; the hub forms copies on at
  least `HYVERK_POOL_MIN_MEMBERS` machines (default 2) and otherwise
  reports `waiting`.
- The node refuses a download that does not fit (file + 2 GB + 2%),
  resumes a broken stream up to six times per source, verifies the sha256,
  removes other model folders once the new model is verified, and shows
  `disk` in `/status`.
- Tests: placement floor, hub waiting, broken-stream resume (with a
  negative control at one attempt), no-space refusal, prune.
- Shipped in app 0.1.6 and a hub redeploy.

## Resolution (2026-11-27)

Built: a pool minimum of machines, `waiting` state, disk checks, download
resume and cleanup. The floor model has changed since: production pins
Qwen3.8-Flash-Next 125B-A6B UD-IQ3_XXS on three machines (POOL41).
Check: `/pool/v1/status` shows `waiting` with fewer machines than the minimum.

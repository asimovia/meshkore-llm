---
id: POOL53
title: "Every copy runs with a churn margin (25 % of machines joining or leaving)"
status: backlog
priority: medium
owner: llm
category: pool-hub
initiative: open-llm-pool
created: 2026-11-30
updated: 2026-11-30
tags: [pool, placement, hub, reliability]
depends_on: []
blocks: []
---

## Why

With more machines, every cluster must have room to
spare. With 10 machines, count on 25 % of them joining or leaving at any time.
The figure will be adjusted once more machines lend.

## What

- Placement picks the model and sizes each copy so that it still fits with
  `HYVERK_POOL_CHURN_PCT` (default 25) of its machines gone: lent memory
  ≥ footprint / (1 − churn).
- The spare machines hold no layers. When a member leaves, they replace it
  without the copy stepping down a model.
- With 2 or 3 machines the margin does not apply (no spare to keep). Then
  the step-down fallback (d8afad5) is the safety net.

## Done when

- A placement test shows that a copy of 10 machines survives 2 or 3 of them
  leaving on the same model. A negative control without the margin shows
  that it does not.
- The figure is in `hub-and-node.md` and is tunable without a code change.

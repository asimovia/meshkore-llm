---
id: POOL5
title: "Two Macs over the LAN, then the RTX 4060"
status: cancelled
priority: high
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, measurement]
depends_on: [POOL2, POOL3]
blocks: []
---

## Scope

Follow `scripts/POOL.md` on the M4 Max and the M5 Pro at the default budget.
The catalog then picks Qwen3.6-27B Q8_0 split across both. Record prompt and
generation speed, time to ready, and host impact (memory pressure, UI
responsiveness) in the Measured table of `docs/archive/model-tiers.md`. Then add the
Windows RTX 4060 node and record whether the extra hop helps or hurts.

Since POOL9 the machines need not share a network. Run the pair three
ways: direct on the LAN, through a hub on the LAN, and through the public
hub (POOL11) from two networks. The last one is the number that decides
whether layer splits over the internet are usable, since every token pays
the round trip to the hub.

## Done when

New rows in the Measured table for each transport and a go or no-go note
for T0.

## Resolution (2026-11-27)

Superseded: the LAN, WAN and three-machine runs were done live (POOL18, POOL22, POOL27); the Qwen3.6 tier it measured is no longer the model.

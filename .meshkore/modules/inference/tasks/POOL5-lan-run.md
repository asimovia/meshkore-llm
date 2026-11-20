---
id: POOL5
title: "Two Macs over the LAN, then the RTX 4060"
status: todo
priority: high
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-20
tags: [pool, measurement]
depends_on: [POOL2, POOL3]
blocks: []
---

## Scope

Follow `scripts/POOL.md` on the M4 Max and the M5 Pro at the default budget.
The catalog then picks Qwen3.6-27B Q8_0 split across both. Record prompt and
generation speed, time to ready, and host impact (memory pressure, UI
responsiveness) in the Measured table of `model-tiers.md`. Then add the
Windows RTX 4060 node and record whether the extra hop helps or hurts.

## Done when

Two new rows in the Measured table and a go or no-go note for T0.

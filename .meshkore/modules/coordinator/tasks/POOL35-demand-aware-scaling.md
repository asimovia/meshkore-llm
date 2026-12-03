---
id: POOL35
title: "Demand-aware scaling: more copies or a bigger model, from machines and traffic"
status: backlog
priority: high
owner: llm
category: coordinator
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, production, scaling]
depends_on: [POOL16, POOL21, POOL29]
blocks: []
---

## Why

A thousand machines serving one copy of one model cannot answer a thousand users. The pool must balance machines, requests and capacity: when to add copies of the same model (parallel requests), when to move to a stronger model, and how far up to go.

## What

- Today (POOL16): a second copy forms when the free machines can hold a full one; a fragmented pool repacks when stable. Keep it, and add hysteresis so a copy is not formed for a machine that flickers.
- Demand signal from the hub front door: queue length, wait time, slot use per cluster, refusals (503 busy) over a window.
- Rule: while demand exceeds capacity (sustained queue or wait above a target), prefer one more copy of the current model; when capacity sits idle and the lending machines can hold the next model on the ladder with at least the copies that the demand needs, move up. Floor: the main objective's model none of the machines holds alone; cap: the largest model whose copies still meet the demand at a target speed (tok/s per request).
- Several models at once (ladder tiers) once the pool is large: route requests by model name, default to the strongest that meets its latency.
- Upgrades roll out one copy at a time: the old copy serves until the new one is ready (no gap).

## Done when

Simulated pools (fake nodes, synthetic demand) show copies growing with demand, a move up the ladder when capacity is idle, never a serving gap during an upgrade; live with the three machines: a second copy appears when it can, and requests run two at a time.

## Next step (2026-11-27)

With three machines only one copy fits, so nothing to scale yet. Next
step, when a fourth lender arrives: turn the front-door queue signal
(`traffic.requests_active`, wait time) into a second-copy rule with
hysteresis, tested on fake nodes.

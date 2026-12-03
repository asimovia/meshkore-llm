---
id: POOL21
title: "Latency-budget planner for the number of stages"
status: done
priority: medium
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, placement, latency]
depends_on: [POOL18]
blocks: []
---

## Why

Mesh LLM sets the number of stages from a decode-latency budget. It does
not split a model that fits on one machine.

## Plan

Port the ideas in Mesh LLM's `skippy-coordinator` `topology.rs` and
`capacity.rs`. Inputs:

- the RTT of each link, measured by iroh;
- the KV cache size;
- the memory margin.

`decide_clusters` (`shared/pool/src/placement.rs`) prefers fewer members
when a hop costs more than it gives. It refuses a cluster whose
estimated tok/s falls below a floor.

## Done when

A unit test shows that a slow link reduces the member count, and that a
fast link keeps it.

## Resolution (2026-11-27)

Done in its light form:
- the head measures each RPC link (0.1.12, `ef604b8`);
- placement sees links and demand (`cf97343`, ESC-2): a slow link stays in reserve.
The full latency-budget planner is not needed while the model needs every
machine. Check: `cargo test -q -p hyverk-pool placement`.

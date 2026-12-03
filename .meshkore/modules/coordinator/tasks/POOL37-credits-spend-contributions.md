---
id: POOL37
title: "Credits: spend control per key and contributions credited to lenders"
status: done
priority: high
owner: llm
category: coordinator
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL29, POOL8]
blocks: []
---

## Why

A credit system: our own internal consumers use the pool free; every other user's use is controlled, and the resources each user lends are compensated.

## What

- Ledger in the hub, durable (survives restarts): per key holder, tokens in/out and requests; per node, served work (tokens produced as head, layer-share × tokens as worker, uptime lending).
- Keys carry a plan: `internal` (free, unlimited: our internal consumers), `metered` (spends credits), `demo` (POOL39).
- Spend control: per-key budget and rate (tokens/day, concurrent requests); the front door answers 402/429 with a clear message when out.
- Contributions: lenders earn credits from what their machine served, weighted by share and speed (a node that adds more earns more; one kept out earns nothing); a node owner's key spends those credits.
- Anti-cheat from POOL8: work is credited from the head's measurements, not from what a node claims.
- Read-only views: `/pool/v1/usage` for a key holder, per-node earnings in the node's /status and tray.

## Done when

Internal keys never limited; a metered test key stops at its budget with 402; a lending node's earnings grow with served tokens and show in its status; ledger survives a hub redeploy.

## Resolution (2026-11-27)

Built in `cd65458`: a durable ledger in `server/pool-hub/src/credits.rs`
that survives a restart, internal/metered/demo plans, per-key quotas and
lender earnings credited from the head's measurements. POOL46 and POOL47
build the agent and the shared wallet on top. Check: `cargo test -q -p hyverk-pool-hub credits`.

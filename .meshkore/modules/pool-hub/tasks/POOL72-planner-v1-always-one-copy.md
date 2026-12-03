---
id: POOL72
title: "Planner v1: always one copy serving (fixed sizes, two models)"
status: in_progress
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [planner, availability]
depends_on: [POOL59]
blocks: []
---

A simple v1 with guaranteed availability, before the dynamic one. It builds on POOL59 phase 1 (failover reserves).

## Requirements

1. Two models only: the 125B and the 35B.
   - The 125B serves if it fits, with redundancy; otherwise the 35B.
   - Never zero copies when any copy fits.
2. New machines become reserves of the existing copy. A second copy forms
   only when there are enough machines for a complete, redundant copy.
3. When a copy falls below its minimum, its machines move to another copy
   (or to the fallback model), without the pool ever holding no copy.
4. Invariant: at every planner transition at least one copy serves, except
   at a cold start. Property test over join, leave and crash simulations,
   with a negative control.
5. A hub deploy never tears down a serving copy (added 12-02). On
   reconnect the hub re-adopts the running generation (same plan, same
   members); the fallback kicks in only if the copy really fails.

## Regressions this covers

- **A model that "fits" only with a member lacking disk for its share must
  not hold up the step-down.** A drop in one Mac's lent memory (35 → 25 GB)
  made the 125B fit only with the worker PC, whose disk cannot hold it:
  each copy formed, pushed weights over the link and was released, and the
  step-down never came because the 125B "fitted". Rule (hub v106): a
  machine without disk for the model does not count toward it.
- **The fallback prefers a model the members already hold.** A step-down
  must not pick a model no node has on disk (e.g. a 38 GB download) over a
  smaller cached one.
- **A hub deploy must not reform a serving copy** ("Not every member of a
  live cluster came back"). Adoption must hold when the members come back
  in any order and late: grace on hub start, no replan until the grace ends
  or every member is back.

## Open point: redundancy and the main objective (needs a decision)

Read strictly ("the 125B only with a spare machine for every member, and
an upgrade only once the 125B can form while the 35B keeps serving"),
today's 3 trusted machines never serve the 125B. Every machine is needed
for the 125B itself, and nothing can keep the 35B up while it forms. That
contradicts the main objective (three machines, one model none holds
alone).

Proposed meaning of "redundancy" for v1:
- The fallback model (35B) is staged on disk on at least 2 of the copy's
  machines (POOL59 warm reserves, within the disk cap), so losing a member
  brings the 35B up in about the time to load it, with no download.
- A planner-made change (an upgrade back to the 125B) happens only when
  every file it needs is already on disk, and never during the grace after
  a hub start.
- A crash or a departure is not planner-made: the step-down is immediate,
  to cached files.
- With more machines (≥ 2 × members), the strict meaning applies: the 35B
  keeps serving on others while the 125B forms.

The invariant test then reads: no planner-made transition leaves zero
copies while a staged fallback exists; after a crash, a copy serves again
within the load time of cached files.

## Plan

1. Adoption on hub start: a grace window, re-adopt by assignment, a
   test of a deploy with a serving copy (members reconnect in random
   order; the copy stays) plus a negative control.
2. A cached-first fallback, and the fallback staged on disk (POOL59
   reserves within the POOL69 cap).
3. Make-before-break for planner-made changes.
4. A property test: random join, leave and crash sequences over 2–8
   machines with the real catalog sizes. At every step either a copy
   serves, or the step is a cold start, or a crash with no fitting
   remainder. The negative control turns the rule off and must fail.

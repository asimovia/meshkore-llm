---
id: POOL57
title: "The monitor says why a machine is outside the copy (2026-12-01)"
status: done
priority: medium
owner: llm
category: client
initiative: open-llm-pool
created: 2026-12-01
updated: 2026-12-01
tags: [pool, monitor, hub, onboarding]
depends_on: [POOL56]
blocks: []
---

## Why

A newly installed Mac showed up in the monitor as "not lending", with 0 GiB and no
explanation. Nobody could tell from the monitor whether it would start. The real reason:
"Collaborate on large models" is off by default, and its owner had not turned it on
yet. Machines that were lending but outside the copy only said "standby".

## What changes

- The hub adds `why` to every machine outside every copy, in plain words:
  - collaboration is off on this machine;
  - paused by its owner's settings;
  - left out after breaking copies, back in N min (POOL56);
  - needs free disk for the model;
  - reserve: the running copy does not need it;
  - waiting for more machines;
  - waiting for a place in the next copy.
- The machines table shows the short form, with the full reason as a tooltip.
  The row detail adds "Why it waits" and "Connected for".
- Members already showed their phase: downloading (with %), starting engine,
  loading, serving.
- Privacy: no names and no addresses. The reason only reflects the pool's own
  view of the machine (ESC-5).

## Done when

- Hub tests cover the reason (member: none; spare: reserve; toggle off:
  collaboration off) and the strike countdown.
- Deployed, and the live feed shows the new Mac's reason.

## Shipped (2026-12-01)

Hub v98 (commit d0af6d4). The copy was adopted across the deploy, with the same generation.
The live table showed:

- the new Mac: "collaboration off" (full reason: "collaboration is off on this machine");
- the Windows PC: "needs disk";
- both 48 GB Macs: serving.

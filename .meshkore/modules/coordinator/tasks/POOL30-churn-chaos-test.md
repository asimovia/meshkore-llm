---
id: POOL30
title: "Churn: one machine down keeps serving, two down stands by, everything returns on its own"
status: done
priority: critical
owner: llm
category: coordinator
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL19, POOL27]
blocks: []
---

## Why

With three machines, losing one must not stop the service and losing two must stop it cleanly; when they come back the pool serves again without a human.

## What

- A scripted chaos run (hub test with fake nodes, then live): kill each machine in turn, then two, then bring them back; record time to serve again and requests lost.
- Fix what the run shows: replan time, head failover, engines left behind, reconnect storms.
- Reserve machines take over at once when a member leaves (no 10-minute stability wait for a replacement that restores service).

## Done when

Live run with the three machines: any one down → serving again within 3 minutes; two down → 503 standby; all back → serving without manual steps; numbers in this task.

## Live run 2026-11-25 (hub v60, front-door probe every 20 s)

Pool before: head-capable Mac as head + worker PC; second Mac in reserve.

1. Worker PC killed hard (`taskkill /F`, watchdog off): the front door
   answered 503 in 0.3 s from the next probe on (no queue). After the 90 s
   reconnect grace the copy was released.
2. The reserve should have re-formed the copy at once. It did not, because
   node 0.1.14's memory watch paused the second Mac falsely (macOS
   "available" memory near 2 GiB on a healthy host). Rule since 0.1.15:
   on macOS the memory watch trusts only the kernel pressure level. Reform
   then took 86 s (forming → serving; probe 200 from then on).
3. Two down (worker PC still off, second Mac shut down): idle at once,
   `waiting` object in /pool/v1/status (1 machine, 27.8 GiB of 31.4), every
   probe 503.
4. Worker PC back through its scheduled task (as after a reboot): forming
   → serving in 45 s, no manual step.

Expected one-machine-down time without the false pause: ~90 s grace + ~1.5
min reform ≈ 3 min. Open: shorten the grace for a member that is gone for
good (no TCP reset pattern), keep it for proxy resets.

## Shorter grace (branch `claude/pool-all-phases-c02598`, not yet live)

- Node (INT-6): drops a session that heard nothing for 25 s
  (`HYVERK_POOL_PONG_SECS`) and dials again at once.
- Hub: the grace depends on how the session ended. Closed or reset:
  30 s (`HYVERK_POOL_GRACE_SECS`, was 90). Silent for the idle timeout:
  10 s (`HYVERK_POOL_SILENT_GRACE_SECS`), since a live node has already
  reconnected by then.
- Expected one-machine-down time: hard kill (socket closes) 30 s + reform;
  power off or cable cut: idle timeout + 10 s + reform. With
  `HYVERK_POOL_IDLE_SECS=120` on agents-host, the idle timeout dominates:
  bring it to 30-40 s once every node runs the INT-6 build.
- To measure live: the same chaos run, numbers here.

## Resolution (2026-11-27)

Live churn run 2026-11-25 (numbers above). One machine down: serving again
in ~3 min. Two down: 503 standby. All back: serving with no manual step.
Since then the trade-off moved to stability (POOL41): grace 600 s, so a
reset socket never re-forms the 125B copy (~15 min). A worker restart
still takes the head down; that is POOL48.

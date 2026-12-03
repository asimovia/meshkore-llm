---
id: POOL38
title: "Observability: metrics, logs and alerts for the hub and every node"
status: in_progress
priority: high
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, production]
depends_on: [POOL21, POOL29]
blocks: []
---

## Why

Today the pool is watched by hand through /pool/v1/stats, fly logs and the agent cluster.

## What

- Hub metrics endpoint (Prometheus text): requests by key and status, queue length and wait, time to first byte, tok/s per cluster, link path and ms per wait per worker (POOL21), reforms and their causes, nodes online/lending/benched, memory-pressure pauses.
- Nodes report health in their stats: version, engine state, host pressure, link paths; the hub keeps a short history per node.
- Dashboard (llm.meshkore.com/cluster): add speed, queue, failures and per-node rows; a status page.
- Alerts to the operator: pool not serving for more than N minutes, front-door error rate, a node stuck, an update that failed to roll out.
- Structured logs with request ids end to end (front door → head), no prompts or answers logged.

## Done when

One screen shows whether the pool serves, how fast, for whom and what failed in the last hour; an alert fires in a forced not-serving test.

## Status (2026-11-27)

Done:
- `/metrics` (Prometheus text) covers queue length, in-flight requests,
  active clusters, tok/s per cluster, link ms per wait, and nodes by
  state (`fd2e259`).
- `x-request-id` runs from end to end, with one "request done" line per
  request and no prompts or answers logged.
- The node `/status` reports its links.
- The dashboard stays live:
  - the SSE watchdog reconnects;
  - a partial frame or a hub restart never empties the view.
- A persisted history (`/pool/v1/history`).
- Front-door errors by cause, and session ends by cause (hub v86). The
  public monitor itself is POOL42.

Still open, and the next step:
- **Alerts to the operator.** Next: a hub check every minute that posts to
  the operator when:
  - the pool has not served for N minutes;
  - the front-door 5xx rate is above a threshold;
  - a node is stuck;
  - a rollout failed.
  Then prove it fires with a forced not-serving test, which is this task's "done
  when".
- A short per-node health history in the hub: today the hub keeps only
  network-wide buckets.

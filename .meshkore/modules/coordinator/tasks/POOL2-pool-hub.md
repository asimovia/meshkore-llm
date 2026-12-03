---
id: POOL2
title: "Pool hub with signed sessions, generations and routes"
status: done
priority: high
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, websocket]
depends_on: [POOL1]
blocks: [POOL5, POOL6]
---

## Scope

`server/coordinator/src/pool.rs` and `pool_api.rs`.

- `GET /pool/v1/ws`: challenge, signed hello, one live session per node id.
- Generations: workers assigned first, head assigned when every worker is
  ready, serving when the head is ready. A failed member is benched for a
  cooldown; a generation that never serves is dropped after a stall timeout.
- Replan at once when the plan stops fitting; upgrade only after a stable
  period.
- `POST /pool/v1/route`: signed node request, replay cache, returns the head
  URL and its per-generation key.
- `GET /pool/v1/status`.

## Done when

Unit tests drive formation, failure, lending changes and upgrades. Met: 10
tests, plus the local two-node run in `docs/archive/model-tiers.md`.

## Resolution (2026-11-27)

Built: `server/pool-hub` (signed sessions, generations, routes). It runs in
production as the `hyverk` tenant on agents-host (hub v87).
Check: `cargo test -q -p hyverk-pool-hub`; `curl -s https://llm.meshkore.com/pool/v1/stats`.

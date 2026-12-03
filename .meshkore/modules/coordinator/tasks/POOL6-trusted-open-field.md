---
id: POOL6
title: "`pool` field (`trusted`, `open`) on routes"
status: cancelled
priority: medium
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, privacy]
depends_on: [POOL2]
blocks: []
---

## Scope

Each node declares whether it belongs to the trusted pool (our machines). A
request carries `pool`, `trusted` when missing; the coordinator routes
`trusted` only to generations whose members are all trusted. Needs one
generation per pool once both exist.

## Done when

A `trusted` request never reaches a generation with an untrusted member,
covered by a unit test.

## Resolution (2026-11-27)

Not needed: the hub admits as members only the nodes in `server/pool-hub/trusted-nodes.txt`, so every generation is trusted.

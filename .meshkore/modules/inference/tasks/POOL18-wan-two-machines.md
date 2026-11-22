---
id: POOL18
title: "Two machines over the internet, path labeled (direct or relay)"
status: blocked
priority: high
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-22
tags: [pool, measurement, wan]
depends_on: [POOL13, POOL16, POOL20]
blocks: [POOL22]
---

## Why

Every number so far comes from one machine. RPC over a real WAN decides
POOL22.

## Blocked on

The second Mac (on a corporate network) must run app 0.1.1 with lending
on. Today only one node lends, about 24.7 GB, and the 27B Q8 needs about
33 GB.

## Steps

1. Both Macs lend, and a cluster forms on llm.meshkore.com.
2. In the node logs (`~/.hyverk/logs/`), read
   `Direct link up path=... rtt_ms=...` and `Head connected directly`.
3. Measure tok/s with `/try` and with the local API. Record the numbers,
   the path and the RTT in `docs/architecture/model-tiers.md`.
4. Send the Meshkore session the agents-host RSS with the nodes attached.

## Done when

Numbers for two machines over the internet, each labeled with its path,
are in `model-tiers.md`.

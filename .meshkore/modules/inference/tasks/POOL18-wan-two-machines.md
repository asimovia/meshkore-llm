---
id: POOL18
title: "Two machines over the internet, path labeled (direct or relay)"
status: done
priority: high
owner: code-agent
category: inference
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, measurement, wan]
depends_on: [POOL13, POOL16, POOL20]
blocks: [POOL22]
---

## Why

Every number so far comes from one machine. RPC over a real WAN decides
POOL22.

## Blocked on

The second Mac (on a managed network) must run app 0.1.1 with lending
on. Today only one node lends, about 24.7 GB, and the 27B Q8 needs about
33 GB.

## Steps

1. Both Macs lend, and a cluster forms on llm.meshkore.com.
2. In the node logs (`~/.hyverk/logs/`), read
   `Direct link up path=... rtt_ms=...` and `Head connected directly`.
3. Measure tok/s with `/try` and with the local API. Record the numbers,
   the path and the RTT in `docs/archive/model-tiers.md`.
4. Send the Meshkore session the agents-host RSS with the nodes attached.

## Done when

Numbers for two machines over the internet, each labeled with its path,
are in `docs/archive/model-tiers.md`.

## Resolution (2026-11-27)

Three machines (two Macs, one on a managed network, and the RTX 4060 worker PC)
have served over the internet and LAN since 2026-11-24. Every link logs
its path (LAN or internet, 0.1.29). Measurements are in POOL22, POOL27 and
the speed notes in `.meshkore/docs/handoff/hub-and-node.md`.

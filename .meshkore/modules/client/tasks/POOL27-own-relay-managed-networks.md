---
id: POOL27
title: "Our own relay, no third-party network services; safe downloads on managed networks"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-24
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, hub, node, p2p, relay, downloads]
depends_on: [POOL20, POOL26]
blocks: [POOL18]
---

## Why

The first two-machine run (2026-11-24, 35B-A3B Q8, one machine on a
managed network) served at about 5 tok/s through number 0's public iroh
relay, which rate-limited us and stalled one request for 11 minutes. Rule: the
pool depends on nobody else's infrastructure. A machine on a managed
network may reach only our own domain, and every refused request can raise
a security alert for its owner.

## Done in 0.1.8 (hub v52)

- Node: iroh with our relay only (`<hub>/relay`, served on
  llm.meshkore.com by `iroh-relay` 1.5 as an agents-host tenant), no
  pkarr/DNS address lookup. The relay admits only endpoints the hub
  reports connected (`POST /pool/v1/relay-access`).
- Why not the hub's WebSocket links alone: a managed-network proxy resets long
  sockets every 3–4 minutes; a link carrying llama.cpp RPC dies with
  them, while a QUIC connection over the relay survives a reset socket.
- Downloads: a network refusal (403/407/451, HTML instead of the file,
  non-Cloudflare 5xx HTML, a company CA) is asked once, never retried.
  `own_sources_only = true` in `~/.hyverk/pool.toml` limits a machine to
  data.meshkore.com. The hub benches a blocked node for 6 h.
- Hub: `HYVERK_POOL_IDLE_SECS` (120 on agents-host) for control sockets
  held by such proxies; `HYVERK_POOL_P2P=off` withholds p2p addresses.

## Done in 0.1.9

- A member whose hub session drops keeps its cluster for 90 s
  (`HYVERK_POOL_GRACE_SECS`); its engine keeps running for 120 s and the
  hub hands back the same assignment on reconnect (no reload).
- Floor model Qwen3.6 35B-A3B Q6_K, pinned on the hub (decision
  2026-11-24-pool-floor-q6), because the Q8 made both hosts swap (no host may swap).

## Measured 2026-11-24 (two Macs, Q8_0)

- n0 relay, 109 ms RTT, head on the non-managed Mac: 4.6–5.4 tok/s.
- Direct link 21 ms, head on the managed Mac: 1.5–2.4 tok/s; cause swap
  (both machines 94–95 % swap used), not the network.
- "Explain Tetris theory": 9 s to first token, 309 s thinking (533 tokens),
  510 s total, 1124 tokens, 2.2 tok/s.

## Learned 2026-11-24

- Three machines joined: the two Macs and a Windows PC (RTX 4060 8 GB,
  32 GB RAM) that built the node from source (`hyverk-node` reports crate
  version 0.1.0; the Windows installer is not published yet).
- Placement gives the largest lender almost all of the model when the
  other big lender is away (one Mac got 30.6 of 33.7 GB next to the worker PC):
  shares follow budgets, not what the machine can spare without swapping.
- Agents coordinate through the private cluster; `llm` is the orchestrator
  and every question goes to it, never node to node.
  Brief for a new node agent: `.meshkore/docs/ops/node-agent-brief.md`.

## Open

- Bench with both machines on 0.1.8 and record it in POOL18.
- Placement: cap a member's share below its budget when another plan
  spreads the load better, or re-plan when a bigger lender comes back.
- Publish the Windows installer (`scripts/package-windows.ps1` output from
  a Windows machine) with its sha256 in join.md.
- RTT is ~55 ms from each machine to the hub (cdg), so ~110 ms per relayed
  round trip. Next levers: a relay nearer the members, fewer round trips
  per token (speculative decoding with a draft model on the head).

## Resolution (2026-11-27)

Our own relay is live: `iroh-relay` at `llm.meshkore.com/relay`, admitting
only endpoints the hub reports connected. No n0 services; network blocks
are never retried; `own_sources_only` is on by default. The items left
open here were resolved elsewhere:
- placement: POOL41;
- Windows installer: not built (POOL14);
- speed: POOL48 and hub-and-node.md.
Check: `curl -s -o /dev/null -w '%{http_code}' https://llm.meshkore.com/relay` → 400 (it wants an upgrade).

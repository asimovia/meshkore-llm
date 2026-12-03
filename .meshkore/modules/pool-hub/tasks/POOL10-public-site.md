---
id: POOL10
title: "Public site: live dashboard and Markdown docs for agents"
status: done
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
tags: [pool, site, docs, agents]
depends_on: [POOL9]
blocks: [POOL11]
---

## Scope

Served by the hub binary itself (`server/pool-hub/site`, compiled in), so
one Fly machine runs everything.

- `/`: dashboard over `/pool/v1/events` (SSE every 2 s): model, state,
  tokens per second over the last minute, capacity (single-stream speed
  times slots), requests per minute, nodes with role, share, engine state.
  Node-supplied text is written with `textContent` only; strict CSP.
- `/llms.txt` and `/docs/*.md` as `text/markdown`: overview, join (written
  for agents, no forms), use, security with known gaps, credits notice,
  protocol.

## Done when

The dashboard shows a live two-node split and every doc linked from
`llms.txt` exists (unit test). Met on 2026-11-21.

## Resolution

Done on 2026-11-21 and still true on 2026-11-27: `https://llm.meshkore.com/`
serves the live dashboard, and `/llms.txt`, `/docs/index.md` and
`/docs/faq.md` answer 200 as Markdown. The site has grown since under other
tasks (POOL17 try page, POOL40 `/join` and installers, POOL42 monitor,
POOL46 `docs/agent.md` and `docs/credits.md`); its living handoff is
`.meshkore/docs/handoff/monitor.md`.

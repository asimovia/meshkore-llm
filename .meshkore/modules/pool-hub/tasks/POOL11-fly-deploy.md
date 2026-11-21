---
id: POOL11
title: "Hub on Fly at llm.meshkore.com"
status: todo
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-21
tags: [pool, deploy, fly]
depends_on: [POOL9, POOL10]
blocks: [POOL12]
---

## Scope

One Fly app, one machine, always on: node sessions, relay, route, stats and
site. Deploy files and runbook live in the gitignored `deploy/pool-hub/`,
as every deploy config in this repository does.

- `HYVERK_CLIENT_IP_HEADER=fly-client-ip` so per-IP limits see the real
  address.
- DNS: one record in the Cloudflare zone of meshkore.com, DNS only, so Fly
  terminates TLS and WebSocket and SSE pass unbuffered.
- Exactly one machine: the plan lives in memory.

## Done when

`https://llm.meshkore.com/llms.txt` answers, and a node configured with
`coordinator_url = "https://llm.meshkore.com"` joins and shows on the
dashboard. Waits for the operator's go: it creates a public service and a
DNS record.

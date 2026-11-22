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
site. Deploy files and runbook: `server/pool-hub/deploy/` (`fly.toml`,
`Dockerfile`, `README.md`). They hold no secret; the Fly token stays in
`fly auth login` on the operator's machine.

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

## State on 2026-11-21

Not deployed. The work machine has `~/.fly/bin/flyctl` without a login, and
the deploy continues from the operator's own computer:

1. `fly auth login`, then `fly apps create hyverk-pool`.
2. The commands in `server/pool-hub/deploy/README.md`: `fly deploy
   --remote-only` (Fly builds it; no builder on the machine), one machine,
   `fly certs add llm.meshkore.com`.
3. Cloudflare: `CNAME llm -> hyverk-pool.fly.dev`, DNS only.
4. Check: `curl https://llm.meshkore.com/llms.txt`, then open the desktop
   app (it defaults to this hub) or `hyverk-node pool --lend` and see the
   node on the dashboard.

---
id: POOL11
title: "Hub on Fly at llm.meshkore.com"
status: done
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, deploy, fly]
depends_on: [POOL9, POOL10, POOL13]
blocks: [POOL12]
---

## Decision 2026-11-22: tenant of meshkore-agents-host

Decision: no new app. Hostname: `llm.meshkore.com`. The hub runs as one more tenant of
the existing Fly app `meshkore-agents-host` (cdg, shared-cpu-1x, 1 GB, no
upgrade for now; expected load 50 to 100 requests a day). Shape: an
entry in that host's `tenants.json` running `hyverk-pool-hub` with
`HYVERK_HUB_BIND=127.0.0.1:8090`, and a `llm.meshkore.com` stanza in its
`Caddyfile`. Caddy passes `fly-client-ip` through. Scale to zero does not fit:
nodes hold a WebSocket open, so the machine never idles.

Consequences:
- POOL13 first: weights must not cross the shared host.
- Every agents-host deploy restarts the hub; nodes reconnect within 30 s
  and the pool replans. Accepted at this load.
- MeshKore agents on the same host (greeter, simulator) can use the pool
  in place of the Ollama tunnel. They need an entry that is reachable from
  loopback only, since the hub has no public API.
- The standalone `server/pool-hub/deploy/fly.toml` stays for when the hub
  needs its own machine.

Tenant prep, checked by MeshKore against `agents/infra/agents-host/` on 2026-11-22:
- Port 8090 is free (others: 8081, 8085, 8086, 8087, 9117; supervisor 8099;
  8088 is the 6PN voice listener).
- Caddy, inside the `:8080` site and before the catch-all `handle`:
  `@hyverk host llm.meshkore.com` and
  `handle @hyverk { reverse_proxy 127.0.0.1:8090 { flush_interval -1 } }`.
  `flush_interval -1` keeps SSE unbuffered; WebSockets need nothing extra;
  `Fly-Client-IP` passes through unchanged. Never trust a client's
  `X-Forwarded-For`.
- DNS: CNAME `llm -> meshkore-agents-host.fly.dev`, DNS only, then
  `fly certs add llm.meshkore.com -a meshkore-agents-host`.
- Three edits on the host: `tenants.json`, the `Caddyfile`, and a staging line in
  `deploy.sh`. The host image is Node, so build `hyverk-pool-hub` for
  linux/amd64 and stage the binary. The sftp `put` never overwrites: `rm`
  the old file first.
- RAM: six tenants already share 1 GB. Measure the hub's RSS with 3 nodes
  before confirming the shared host is enough.
- Greeter and simulator call `127.0.0.1:8090` directly with no Caddy route,
  so their entry stays private by construction.

Live 2026-11-22: agents-host release v37 at https://llm.meshkore.com.
- All eight tenants are up, hub included. The hub runs at 5 MB RSS, with
  575 MB of the host's 1 GB free and no nodes attached.
- CNAME `llm -> meshkore-agents-host.fly.dev` is DNS only; the Fly
  certificate is issued.
- The host side lives in the asimovia/agents repo (`infra/agents-host/`).
  `deploy.sh` stages this repo (asimovia/meshkore-llm, checked out as
  `meshkore/llm` beside `meshkore/agents`), or `HYVERK_SRC`. Without that checkout it deploys the host
  without the hub, warns, and drops the tenant entry.
- Every deploy of agents-host rebuilds the hub from the local checkout of
  this repo, so deploy from a committed tree.

The original plan for a standalone app follows.

## Scope

One Fly app, one machine, always on: node sessions, relay, route, stats and
site. Deploy files and runbook: `server/pool-hub/deploy/` (`fly.toml`,
`Dockerfile`, `README.md`). They hold no secret; the Fly token stays in
`fly auth login` on the deployer's machine.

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

## Standalone deploy steps (if the hub moves to its own app)

1. `fly auth login`, then `fly apps create hyverk-pool`.
2. The commands in `server/pool-hub/deploy/README.md`: `fly deploy
   --remote-only` (Fly builds it), one machine,
   `fly certs add llm.meshkore.com`.
3. Cloudflare: `CNAME llm -> hyverk-pool.fly.dev`, DNS only.
4. Check: `curl https://llm.meshkore.com/llms.txt`, then open the desktop
   app (it defaults to this hub) or `hyverk-node pool --lend` and see the
   node on the dashboard.

## Resolution (2026-11-27)

Live: the hub serves `https://llm.meshkore.com` as a tenant on Fly app
`meshkore-agents-host`, release v87 on 2026-11-26. Deploy: W1 §3
(`.meshkore/docs/handoff/hub-and-node.md`).
Check: `fly releases -a meshkore-agents-host`; `curl -s https://llm.meshkore.com/pool/v1/status`.

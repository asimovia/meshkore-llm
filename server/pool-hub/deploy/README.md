# Pool hub on Fly

One Fly app, one machine, serves everything at llm.meshkore.com: node
sessions, links (relay), route, stats, SSE, dashboard and Markdown docs.

DNS for meshkore.com is on Cloudflare (NS dimitris/luciane). The only
Cloudflare step is one DNS record.

## Once

```bash
brew install flyctl
fly auth login
fly apps create hyverk-pool            # org: the MeshKore one
```

## Deploy

From the repository root. `--remote-only` builds on Fly's builders, so the
machine that deploys needs `flyctl` and a login, and nothing else. The
`Dockerfile` in this folder is the recipe those builders read.

```bash
fly deploy . --config server/pool-hub/deploy/fly.toml --remote-only
fly scale count 1 --config server/pool-hub/deploy/fly.toml   # state is in memory: never 2
curl -s https://hyverk-pool.fly.dev/health
curl -s https://hyverk-pool.fly.dev/pool/v1/status
```

## Domain

```bash
fly ips list --config server/pool-hub/deploy/fly.toml        # shared v4 + v6 are allocated on first deploy
fly certs add llm.meshkore.com --config server/pool-hub/deploy/fly.toml
```

Cloudflare, zone meshkore.com: `CNAME llm -> hyverk-pool.fly.dev`, **DNS
only (grey cloud)**. Proxied would put Cloudflare's WebSocket idle limits
and SSE buffering in front of the hub and hide `fly-client-ip`, which the
per-IP limit depends on. Then:

```bash
fly certs check llm.meshkore.com --config server/pool-hub/deploy/fly.toml
curl -s https://llm.meshkore.com/llms.txt | head -3
```

## Point a node at it

`coordinator_url = "https://llm.meshkore.com"` in the node config
(`wss://` is derived).

## Costs to watch

- Machine: shared-cpu-2x, 1 GB, always on.
- Egress: weight loading goes through the relay. A worker's share (about
  12 GB for the 35B model split in two) crosses the hub once per
  generation, twice counting in and out. Steady inference traffic is small.

## Rollback

```bash
fly releases --config server/pool-hub/deploy/fly.toml
fly deploy --image <previous image ref> --config server/pool-hub/deploy/fly.toml
```

Every deploy restarts the hub: nodes reconnect within 30 s and the pool
replans, so the model reloads. Avoid deploying during use.

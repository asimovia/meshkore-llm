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

## Keys without a deploy

A deploy restarts the hub, and a restarted hub reforms every cluster. To
issue or revoke a front-door key without one, set `HYVERK_API_KEYS_FILE`
once (it needs one deploy) and keep that file on the machine:

```bash
# fly.toml [env]: HYVERK_API_KEYS_FILE = "/tmp/api-keys.txt"
fly ssh sftp shell --config server/pool-hub/deploy/fly.toml   # put server/pool-hub/api-keys.txt /tmp/api-keys.txt
```

The hub reads it within 15 s of a change. Same format as
`server/pool-hub/api-keys.txt`, which stays the source of truth: the file
on the machine is lost on the next deploy, and until it is put back the
hub uses the list compiled in. A file with no valid line is ignored.

## Trust lists are local, not in git

`server/pool-hub/api-keys.txt` (key hashes) and
`server/pool-hub/trusted-nodes.txt` (the node ids trusted with keyed
traffic, and the preferred head) are gitignored deployment data, kept with
the operator's private credentials. `build.rs` compiles them in when they
are present and otherwise falls back to the `*.example.txt` files, which
trust no node and accept no key (it prints a cargo warning). Deploy only
from a checkout that has both real files: `fly deploy` uploads the local
directory, so they reach Fly's builder without being committed.

## Stopping

On SIGTERM the hub refuses new front-door requests (503 with
`Retry-After`), finishes the ones it holds for up to
`HYVERK_HUB_DRAIN_SECS` (240), and exits. `kill_timeout` in `fly.toml` is
300 s for that reason.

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

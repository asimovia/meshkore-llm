---
title: "Handoff: MeshKore LLM, 2026-11-22"
status: active
created: 2026-11-22
---

# Handoff: MeshKore LLM, 2026-11-22

The first handoff for `meshkore/llm` (hub v42/v43, Qwen3.6 27B, unsigned
app). Superseded by `docs/handoff/`. This repo is **public**: keep account
ids, personal names and secret values out of it.

Roadmap: [open-llm-pool.md](../../roadmap/initiatives/open-llm-pool.md).
Prior art: [prior-art.md](../architecture/prior-art.md).

## What was live

| Thing | Where |
|-------|-------|
| Hub (`hyverk-pool-hub`, Rust) | Tenant `hyverk-pool-hub` of Fly app `meshkore-agents-host` (cdg, shared-cpu-1x, 1 GB), on 127.0.0.1:8090 behind Caddy. Release **v42**. About 5 MB RSS. State in memory only, no volume. |
| Public site | https://llm.meshkore.com: `/` cluster dashboard, `/try` demo, `/docs/*.md`, `/llms.txt`, `/pool/v1/status`, `/pool/v1/stats` (SSE). |
| Project page | https://meshkore.com/llm (and `/llm.md`), built from `meshkore/webapp`. It reads `/pool/v1/status` through CORS; the hub links back from header, footer and `llms.txt`. |
| Model mirror | Cloudflare R2 bucket `meshkore-data` (WEUR). Custom domain `https://data.meshkore.com`, plus the bucket's public `r2.dev` URL. Holds only the pool model, Qwen3.6 27B Q8 (29,047,083,200 bytes, sha in `shared/pool/catalog.toml`). |
| Desktop app | `https://data.meshkore.com/downloads/meshkore-llm-0.1.1-macos-arm64.dmg`, **unsigned**; sha256 in `server/pool-hub/site/docs/join.md`. |
| Code | `asimovia/meshkore-llm`, main. |

Node downloads try the catalog URLs in order: data.meshkore.com, then r2.dev
(for networks that block meshkore.com), then the upstream registry.

The 27B Q8 needs about 33 GB in the pool.

## Build, test, deploy

```bash
# in meshkore/llm
cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node
cargo build --release -p hyverk-node -p hyverk-pool-hub
```

Hub-only redeploy:

```bash
cd meshkore/agents && git fetch
git worktree add --detach ../scratch-agents-deploy origin/main
(cd ../scratch-agents-deploy/partners/tablescout && npm ci)
cd ../scratch-agents-deploy/infra/agents-host
HYVERK_SRC=<abs path of meshkore/llm> ./deploy.sh
fly releases -a meshkore-agents-host | sed -n 2p      # new release?
curl -s https://llm.meshkore.com/pool/v1/status
git -C ../../../agents worktree remove --force ../scratch-agents-deploy
```

- `deploy.sh` copies the llm checkout into `build/hyverk/`, and the
  Dockerfile's `hyverk` stage builds the hub on Fly's builders. Tenant env
  lives in `infra/agents-host/tenants.json`:
  - `HYVERK_HUB_BIND=127.0.0.1:8090`
  - `HYVERK_CLIENT_IP_HEADER=fly-client-ip`
  - `HYVERK_POOL_MODEL=qwen3.6-27b-q8`
- Caddy routes `@hyverk host llm.meshkore.com` to `127.0.0.1:8090` with
  `flush_interval -1`.
- **Patch guard.** When the llm checkout is missing, `deploy.sh` warns,
  removes the hub entry from `build/tenants.json` and deploys the rest, so
  other agents-host deploys never break for lack of this repo.
- **Rules with the Meshkore session:**
  - Tell it **before** changing any file under `agents/infra/agents-host/`.
  - Deploy only from a clean worktree of `agents` origin/main.
  - A hub-only redeploy needs no prior warning; send an after-note with the
    release number and the health check.
  - Every agents-host deploy restarts all 8 tenants. Nodes reconnect within
    30 s.
- Desktop: `scripts/package-macos.sh` (local) or CI `.github/workflows/desktop.yml`.
  Upload the dmg to R2 `meshkore-data` under `downloads/`, then update the
  link and sha in `site/docs/join.md`.

## Credentials (paths only)

- `meshkore/.meshkore/credentials/CATALOG.md` is the index. Read it first.
- `meshkore/.meshkore/credentials/cloudflare-token.txt` is the master
  Cloudflare token, usable for R2 and DNS. Never print it.
- The R2 S3 key is derived from the master token: Access Key ID = the
  token's id, secret = sha256 of the token. See the R2 row in CATALOG.md.
- Fly: the `fly` CLI must be logged in to the org owning the app. The hub
  needs no Fly secrets (at that time).
- Apple signing: no certificate yet at the time (POOL14).

## In flight at handoff

- **POOL18, the real two-Mac test over the internet.** One Mac lent about
  23 GB through a CLI node; the second Mac was connected on app 0.1.0 and
  needed 0.1.1 (iroh direct links) with lending on.
- Steps once both lend:
  1. Check that a cluster forms on llm.meshkore.com.
  2. Read `Direct link up path=... rtt_ms=...` in the node log: the app's
     is `~/Library/Logs/com.meshkore.hyverk/node.log`, a CLI node's is its
     stderr. `~/.hyverk/logs/` holds only engine logs.
  3. Run `/try` and record tok/s plus path in `docs/architecture/model-tiers.md`.
  4. Report the agents-host RSS with nodes attached.
- CLI node start:
  `target/release/hyverk-node pool --name <name> --engine-dir ~/.cache/hyverk/llama-b12606/llama-b12606 --lend`.
  `--lend` is not persisted, so pass it on every start.

## Open tasks at handoff, in priority order

1. **POOL18**: the WAN measurement above.
2. **POOL22**: keep RPC or move to a stage pipeline (Skippy-style). Decide
   from the POOL18 numbers.
3. **POOL19**, the rest: per-node health with cooldown.
4. **POOL14**: a signed and notarized dmg (needs a Developer ID Application
   certificate). Then the Windows installer and in-app updates.
5. **POOL21**: latency-budget planner.
6. **POOL23**: layer-range downloads.
7. **POOL24**: end-to-end encrypted consumer-to-head path for API requests,
   authorized by the hub.
8. **Credits (POOL8)**: contribute-to-earn credits, then POOL6, POOL12 and
   POOL15.
9. The worker PC (RTX 4060) joins after the two Macs work.

## Standing decisions

One record per decision in `context/decisions/`:
- [fixed model](../../context/decisions/2026-11-22-fixed-model-clusters.md)
- [no public API](../../context/decisions/2026-11-22-no-public-api.md)
- [privacy](../../context/decisions/2026-11-22-privacy.md)
- [agents-host tenant](../../context/decisions/2026-11-22-hub-tenant-agents-host.md)
- [hostname](../../context/decisions/2026-11-22-hostname.md)
- [R2 mirror](../../context/decisions/2026-11-22-r2-model-mirror.md)
- [keep building](../../context/decisions/2026-11-22-keep-building.md)
- [ownership](../../context/decisions/2026-11-22-meshkore-ownership.md)

In short:

- **Keep building.** Do not merge into Mesh LLM. Borrow every good idea from
  prior art (Mesh LLM, Parallax).
- **One fixed model (POOL16).** The hub pins `HYVERK_POOL_MODEL`. More
  machines give more clusters of that model, not a bigger model.
- **No public API.** Requests enter only through a node on the user's own
  machine. `/try` is the one exception: a rate-limited demo on the strongest
  cluster (one at a time, 6 per IP per hour, 2000-character prompts,
  400-token answers).
- **Privacy.** Store nothing about requests. Say plainly that the hub and
  the head still see the text, with the exact wording already on the site
  and on meshkore.com/llm.
- **Hosting.** The hub is a tenant of `meshkore-agents-host`, not its own
  Fly app; do not raise the host's size (load 50–100 requests a day).
  Hostname `llm.meshkore.com`.
- **Permanent.** Nothing temporary. Mirror only the model in use.
- **Test order:** two Macs, then the worker PC.
- **Distribution:** direct dmg download; Mac App Store deferred.
- **Scope:** the training half of the original project is frozen.
- **Fly:** other apps share the Fly org; never stop or restart machines that
  are not the hub's.

## Known traps

- `deploy.sh` can print an error (`tsc: command not found` when
  `partners/tablescout` has no `node_modules`) and still exit 0 without
  deploying. Always check `fly releases` afterwards.
- On some networks `*.r2.cloudflarestorage.com` times out. Upload big files
  from a one-off Fly machine instead.
- llama.cpp b12606 negotiates Thunderbolt RDMA on its own. RDMA moves the RPC
  stream off our link and defeats seeding, so links set `GGML_RPC_NO_RDMA=1`.
- Ollama registry blobs get republished under new digests and the old URL
  returns 404; re-pin the catalog when that happens.
- The meshkore workspace repo uses git-crypt; phantom modifications show up
  there. Check against HEAD before you stash or discard.
- In CI dmg builds, empty `APPLE_*` variables break signing;
  `package-macos.sh` unsets them.
- Some corporate networks block Cloudflare tunnels and may block
  meshkore.com (hence the r2.dev URL in the download list). The node's
  outbound connection to the hub works there.
- The master Cloudflare token cannot list tokens (error 9109).

## Still named Hyverk (rename later)

- `.meshkore/public/cluster.yaml`: `id: hyverk-cluster`, `name: "Hyverk"`,
  and a description that still says "training and serving coding models";
  same in `.meshkore/public/README.md` and `AGENT_INSTRUCTIONS.md`.
- Crates and binaries: `hyverk-node`, `hyverk-pool-hub`, `hyverk-pool`,
  `hyverk` (CLI), `hyverk-tray`, `hyverk-coordinator`, plus the frozen legacy
  crates (`hyverk-core`, `-proto`, `-comms`, `-rag`, `-sandbox`, `-training`,
  `-synthesis`, `-candle-server`, `-infer`).
- Env vars: `HYVERK_*`, about 30, including the hub's `HYVERK_HUB_BIND`,
  `HYVERK_CLIENT_IP_HEADER` and `HYVERK_POOL_MODEL` in agents-host
  `tenants.json`.
- Tauri: `productName: "Hyverk"` and `identifier: "com.meshkore.hyverk"`.
  Changing the identifier makes a new app for macOS: settings and login
  items do not carry over.
- On-disk paths: `~/.hyverk/` (identity key, config, logs, p2p key) and
  `~/.cache/hyverk/` (engine). A rename needs a migration, or nodes lose
  their identity.
- agents-host: the tenant name `hyverk-pool-hub`; the Caddy matcher
  `@hyverk`; the Dockerfile stage `hyverk` and its `build/hyverk/` directory;
  `HYVERK_SRC` in `deploy.sh`, with its fallback to `../../../../hyverk.com`;
  the tenant comment that says "Hyverk repo".
- Scripts: `scripts/com.hyverk.meshkore-listener.plist`, plus out-of-repo ops
  scripts (`hyverk_bootstrap.sh`, `hyverk_cluster_watcher.py`).
- Docs and module files under `.meshkore/` (about 25 files), and the
  initiative text, which still says `hyverk-node`.

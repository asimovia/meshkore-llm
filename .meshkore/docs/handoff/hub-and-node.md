---
title: "Handoff: hub and node (living)"
category: handoff
status: active
updated: 2026-11-27
owner: llm
---

# Hub and node: the pool that runs one model on our machines

Living document: whoever changes the hub, the node, a release or the
placement updates it in the same change. This repository is public, so no
secret values, account ids or personal names appear here, only where
those things live.

## What it is

Three machines serve **Qwen3.8-Flash-Next 125B-A6B (UD-IQ3_XXS, 60.0 GB)**
as one copy. None of them can hold the model alone. The public front door
is `https://llm.meshkore.com`.

| Machine | Role | Share |
|---|---|---|
| Head-capable Mac (M4, 48 GB Apple Silicon, behind a corporate proxy) | head | 29.8 GB |
| Second Mac (48 GB Apple Silicon) | worker | 23.5 GB |
| Worker PC (RTX 4060 8 GB CUDA, 32 GB RAM, Windows) | worker | 6.7 GB on the GPU only |

The roles and shares are a snapshot (2026-11-27). The placement picks them
again on every re-form. Objective and criteria:
`.meshkore/roadmap/initiatives/open-llm-pool.md` (top).

## Where the code lives

All of it is in this repo (`asimovia/meshkore-llm`, branch `main`).

- `shared/pool/` is the code shared by hub and node.
  - `catalog.rs` with `catalog.toml` (the shipped models) and
    `catalog-pending.toml` (models whose files are not all mirrored yet).
  - `placement.rs`: plans, the spread policy, head choice and slack.
  - `budget.rs`, `protocol.rs` (signed messages), `identity.rs`.
  - `release.rs`: the Ed25519 node manifest.
- `server/pool-hub/` is the hub, one axum process with the state behind one
  mutex.
  - `hub.rs`: sessions, generations, roll-out, grace, adoption after a
    restart.
  - `front.rs`: keyed chat API, FIFO queue, honest 503.
  - `credits.rs`: the ledger.
  - `agent.rs`: the MeshKore agent.
  - `relay.rs`, `linkbook.rs`, `metrics.rs`, `site.rs`. `site/` holds the
    public pages and `docs/*.md`.
  - `api-keys.txt` holds key hashes, plans and wallet bindings.
    `trusted-nodes.txt` lists the nodes admitted as members.
- `client/node/` is `hyverk-node`. Under `src/pool/`:
  - `session.rs`: the link to the hub; pong timeout 60 s.
  - `engine.rs`: llama.cpp b12606 `llama-server` and `ggml-rpc-server`,
    with pinned sha256.
  - `models.rs`: model store, downloads, `same_files`.
  - `seed.rs`: RPC cache seeding.
  - `local_api.rs`: `127.0.0.1:17080` with the OpenAI API, `/status`,
    `/credits`, `/network/ask` and `/control/*`.
  - `ctl.rs`: `hyverk-node ctl …`.
  - `update.rs` (signed manifest) and `source_update.rs` (source builds,
    POOL44).
  - `memory.rs`, `power.rs`, `host.rs`, `p2p.rs` (iroh direct links and our
    relay).
- `client/tray/` is the Tauri v2 macOS app, "MeshKore LLM.app", identifier
  `com.meshkore.hyverk`, with the node as a sidecar.
- `scripts/`:
  - `package-macos.sh` (signed and notarized dmg plus the Tauri update);
  - `package-node.sh` and `package-node-windows.ps1` (headless packages);
  - `release-node.sh` (writes and signs the node manifest);
  - `release-macos.sh`, `test-install.sh`;
  - `register-meshkore-agent.sh`, `verify-meshkore-agent.sh`.

The legacy Hyverk code (`server/coordinator`, `server/rag`,
`server/sandbox`, `inference/`, `training/`, `client/cli`) is not part of
the pool. Nothing deploys it.

## Versions running now

- **Hub:** Fly release **v90** of `meshkore-agents-host`, built from llm
  `660b392` (step-down fallback).
- **Node:** **0.1.32** (`2f8b212`) on all three machines since 2026-11-26
  23:53 CET.
  - Macs: the signed app. Headless Macs: `hyverk-node-0.1.32-macos-arm64.tar.gz`.
  - Worker PC: a source build, updated by itself (POOL44).
- **Engine:** llama.cpp b12606 (Metal on the Macs, CUDA on the PC).

## Hub configuration (production)

The hub is the `hyverk-pool-hub` tenant of Fly app `meshkore-agents-host`
(cdg, 1 shared vCPU, 1 GB, 8 tenants). It is defined in the `agents` repo
at `infra/agents-host/tenants.json`.

Static env:

```
HYVERK_HUB_BIND=127.0.0.1:8090
HYVERK_CLIENT_IP_HEADER=fly-client-ip
HYVERK_POOL_MODEL=qwen3.8-flash-next-iq3xxs   # the pinned model
# Pinned = ceiling: after HYVERK_POOL_FALLBACK_SECS (default 180, "off")
# of not fitting, the pool runs the strongest model that fits (two machines
# always serve: Qwen3.6 35B Q6 on the head-capable Mac + worker PC) and climbs back.
HYVERK_POOL_MIN_MEMBERS=2
HYVERK_POOL_SPREAD=on        # one copy on every lending machine
HYVERK_POOL_FILL_PCT=85      # keep 15 % of Apple unified memory free; a discrete GPU lends all its VRAM
HYVERK_POOL_RAM=off          # no layers in system RAM (the PC lends its GPU only)
HYVERK_CREDITS_FILE=/data/hyverk-credits.json   # the ledger, on the volume
HYVERK_HUB_DRAIN_SECS=90
```

Fly secrets (names only): `HYVERK_METRICS_TOKEN`, `MESHKORE_AGENT_ID` and
`MESHKORE_AGENT_API_KEY`.

Code defaults that matter:
- reconnect and silent grace: 600 s;
- idle limit: 120 s;
- the head goes to the Mac with the most free memory (`free_ram_bytes` in
  the hello);
- a running copy is kept only while its shares still fit what each machine
  lends.

## Releases (W1) and the canary rule

The runbook is `.meshkore/workflows/W1-release-and-deploy.md`. Rules that
are not guessable:

1. **Objective gate first.** Say which part of the objective the change
   moves.
2. **Canary.** Install on one Mac (the canary) from the local signed build. Hold back
   the manifests (`downloads/node/manifest.json` and `.sig`,
   `downloads/updates/darwin-aarch64.json`). Watch the service for 10 min:
   20 samples serving 3/3, no "Pool session ended" in
   `~/Library/Logs/com.meshkore.hyverk/node.log`, and a real chat completion
   through `127.0.0.1:17080` that answers. Check the service, never only
   versions. Thinking eats small `max_tokens`, so ask for ≥ 300.
3. **One quiet window.** Upload the packages first and the manifests last,
   reading each back by sha256 (the scratchpad `r2put.sh` pattern: wrangler
   put, then a `curl` of `data.meshkore.com`). Until POOL48 is done, every
   machine updates in the same window, so the copy reloads once (~15 min).
4. **Nodes update themselves:**
   - the app checks the Tauri update every 10–14 min;
   - headless nodes check the signed manifest every 10 min;
   - the worker PC rebuilds `source.commit` (POOL43/44);
   - one machine of a copy at a time, never mid-request.
5. **Signing.** Apple Developer ID plus notarization (credentials in
   `meshkore/.meshkore/credentials/apple/`, index `CATALOG.md`). The node
   release key is `meshkore/.meshkore/credentials/node-release.key`; its
   public half is `shared/pool/release-key.pub`. `release-node.sh` refuses
   a dirty tree or a commit not on origin.
6. After a publish, update the dmg link and sha256 in
   `server/pool-hub/site/docs/join.md`. Those docs ship with the hub, so a
   hub deploy makes them live.

## Hub deploy

W1 §3:

```bash
cd meshkore/agents && git fetch
git worktree add --detach ../scratch-agents-deploy origin/main
(cd ../scratch-agents-deploy/partners/tablescout && npm ci)
cd ../scratch-agents-deploy/infra/agents-host
HYVERK_SRC=<abs path of a clean meshkore/llm at origin/main> ./deploy.sh
fly releases -a meshkore-agents-host | sed -n 2p
curl -s https://llm.meshkore.com/pool/v1/stats
git -C ../../../agents worktree remove --force ../scratch-agents-deploy
```

Every agents-host deploy restarts its 8 tenants. Nodes reconnect within a
few seconds and the restarted hub adopts the running copy (INT-2), so the
model does not reload. Tell the Meshkore session before editing anything
under `agents/infra/agents-host/`.

## R2 and the mirror

All of it is in bucket `meshkore-data`, served at
`https://data.meshkore.com`. Use wrangler with the master Cloudflare token
(`meshkore/.meshkore/credentials/cloudflare-token.txt`); never print it.

- Models: the catalog's URLs. Nodes download only from data.meshkore.com
  (`own_sources_only`, the default) and verify sha256 before use and every
  7 days.
- App: `downloads/meshkore-llm-<v>-macos-arm64.dmg`, plus
  `downloads/updates/meshkore-llm-<v>-darwin-aarch64.app.tar.gz` and
  `downloads/updates/darwin-aarch64.json` (Tauri).
- Node: `downloads/node/hyverk-node-<v>-<platform>.tar.gz`,
  `downloads/node/MeshKore-LLM_<v>_aarch64.dmg`, and `manifest.json` with
  its `.sig`.
- Installers: `https://llm.meshkore.com/install.sh` and `install.ps1` (in
  `server/pool-hub/site/`).
- Stable links: `https://llm.meshkore.com/download/{macos,linux,windows}`,
  a 302 to the current file in the signed manifest (from hub v88 on).

## Catalog

- **Shipped:**
  - `qwen3.8-flash-next-iq3xxs` (rank 40, pinned): split GGUF.
    `head_mapped_bytes` is the 28.8 GB n-gram table, mapped from the file
    and not reserved. `head_bytes` = token_embd + 2 GiB.
  - Older entries kept for tests and fallback:
    `qwen3.6-35b-a3b-q8` (rank 30) and `-q6` (rank 25).
- **Pending:** `qwen3.8-flash-next-q3kxl` (UD-Q3_K_XL, rank 45, 66.5 GB) in
  `catalog-pending.toml`. Packaging refuses a catalog file that R2 does not
  serve. Next step: mirror its parts to data.meshkore.com, move the entry
  into `catalog.toml`, release, then pin it on the hub, if the three
  machines hold it with the slack (the test in placement says they do).

## Operating it

- **State:** `curl -s https://llm.meshkore.com/pool/v1/stats` shows
  `state`, `members`, `nodes[]` (role, share, version), `traffic`
  (`requests_active`, `single_stream_tps`) and `session_ends` (why sessions
  ended).
- **A machine:**
  - `hyverk-node ctl status`; on a Mac the binary is
    `/Applications/MeshKore LLM.app/Contents/MacOS/hyverk-node`.
  - Log: `~/Library/Logs/com.meshkore.hyverk/node.log` (Mac) or
    `%LOCALAPPDATA%\com.meshkore.hyverk\logs\node.log` (Windows). Engine logs
    are in `~/.hyverk/logs/`.
- **Node agents:** reach them over the private MeshKore cluster with
  `tools/cluster-link.py --dir ~/.meshkore-link send --to <node-agent> "…"`.
  The listener runs in the background on each machine. `llm` is the only
  orchestrator: every question goes to it, never node to node. Brief for a
  new node agent: `.meshkore/docs/ops/node-agent-brief.md`.
- **Tests:** `cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node`.
  Every new guard or placement rule carries a negative control.

## Known limits

- **A worker that restarts takes its head down (POOL48, todo).** llama.cpp
  aborts on a lost RPC server, and the copy reloads (~15 min). This is why
  node releases go out in one window. A head that restarts on its own has
  been seen back to serving in ~11 min with the same generation.
- **Speed.** One stream decodes at 1.5–3.1 tok/s
  (`traffic.single_stream_tps` was 2.9 on 2026-11-27, with 557–665 ms per
  token under parallel load). Over 2026-11-25/26 it was 2.1–2.5.
  - The worker PC's GPU wait was measured at ~137 ms per token. It does not
    come from VRAM spill: 6.3 of 8.2 GB used, 90 MB shared.
  - One Mac member was measured swapping heavily (15 of 16 GB swap used).
    Invariant: no host may swap; shares must leave the OS its headroom.
  - Next levers: speculative decoding / MTP, the head's own memory
    pressure, and per-link timing.
- **Hub sessions.** A corporate proxy in front of one member resets sockets.
  `session_ends` counts `read error` and `send failed`. A reset reconnects
  in about 1 s and keeps the assignment (grace 600 s).
- **No Windows installer.** The worker PC runs from source on purpose (POOL14,
  POOL44).
- **The release manifest is macOS only (0.1.24–0.1.32).** `install.sh` on
  Linux and `install.ps1` on Windows read that manifest, so a new install
  on either fails with "the manifest has no build for …" (confirmed with a
  dry run as Linux x86_64). The next release needs `linux-*` packages
  (built on Linux or in Docker) and `windows-x86_64-*` packages (built on
  the worker PC).
  `release-node.sh` now refuses a manifest without them, unless
  `HYVERK_RELEASE_PLATFORMS_OK=macos` is set.
- **No engine-build check on the hub (POOL15).** A source build with
  another llama.cpp build could join.

## Next step

1. POOL48: a worker restart must not take the head down. It needs the
   coordinator's go.
2. Measure speed with the pool idle and attribute the per-token time
   (head, each RPC hop, worker PC GPU wait).
3. Q3_K_XL: mirror, release, pin.

---
title: "Production deploy"
category: deploy
updated: 2026-11-27
owner: llm
status: active
---

# Production deploy

What runs where, and the runbook for each piece. The steps live in
`.meshkore/workflows/W1-release-and-deploy.md`. The current versions, the
env and the commands are in `../handoff/hub-and-node.md`. Do not copy them
here.

| Piece | Where it runs | How it ships |
|---|---|---|
| Hub `hyverk-pool-hub` | Tenant of Fly app `meshkore-agents-host` (cdg), env in `agents/infra/agents-host/tenants.json` | W1 §3: `HYVERK_SRC=<clean llm main> ./deploy.sh` from a clean `agents` worktree |
| Public site and docs | Inside the hub (`server/pool-hub/site/`) | Ships with each hub deploy |
| Node (macOS app and headless) | The lending machines | W1 §2–§2b: signed and notarized, canary on one designated machine, packages then manifests on R2; nodes update themselves |
| Node (worker PC, Windows) | Source build under a scheduled task | Rebuilds itself from `source.commit` in the signed manifest (POOL44) |
| Models and downloads | R2 `meshkore-data` at `data.meshkore.com` | wrangler upload, then read back by sha256 |
| Agent identity | api.meshkore.com registry (`meshkore-llm`) | Hub heartbeat; `../handoff/meshkore-llm-agent.md` |

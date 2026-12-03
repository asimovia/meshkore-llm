# Agent instructions — MeshKore LLM (repo `meshkore-llm`, legacy name Hyverk)

## Main objective — check it before every release and deploy

**A pool of 2–3 consumer machines (for example two 48 GB Apple Silicon Macs
and an 8 GB CUDA PC) runs, in parallel, one model that none of them can hold
alone, as fast as possible.**

- Everything we build serves this. No parallel or opposite directions;
  the objective is not asked again.
- Machines: at least 2, normally 3. With fewer than 2 lending, the pool
  stands by ("waiting for machines") and serves nothing. A single machine
  never serves a copy.
- Every machine adds or stays out: a node that slows a copy is kept out
  of it (reserve or smaller work) until it helps; never a bottleneck.
- Order: the pool working on today's code, tuned to the connected
  machines; then speed (stage pipeline POOL22, latency planner POOL21, no
  swap on any host, direct links), using our measurements and prior art
  (Mesh LLM, Parallax, Petals, exo, prima.cpp).
- Gate: before any commit that bumps a version, any release (dmg,
  installer) or any deploy (hub), answer in writing whether the change
  moves us toward this objective. If it does not, do not ship it. Runbook:
  `.meshkore/workflows/W1-release-and-deploy.md`.
- Source of truth: `.meshkore/roadmap/initiatives/open-llm-pool.md`.

This repo applies the [MeshKore Standard](https://meshkore.com/standard).
Pinned edition: 40. Normative layout and schemas: https://api.meshkore.com/v1/standard.md

## Product

An open-weight LLM split across contributors' machines with llama.cpp, planned
by the hub at https://llm.meshkore.com; each machine runs `hyverk-node`
(desktop app "MeshKore LLM"), which also serves an OpenAI-compatible endpoint
on 127.0.0.1:17080. The legacy coordinator and coding-model training paths
are frozen.

## Hard rules

- Never commit `.meshkore/credentials/`, `.meshkore.local`, API keys, or invite URLs.
- Never invent a live public coordinator URL. Default local: `http://127.0.0.1:17000`.
- Prefer docs under `.meshkore/docs/` and tasks under `.meshkore/modules/<id>/tasks/`.
- Link to https://meshkore.com/standard instead of copying normative MeshKore text.
- Push to `origin` and deploy only as part of a task the operator asked for,
  after the objective gate above.

## Modules

See `.meshkore/public/cluster.yaml` → `modules`.

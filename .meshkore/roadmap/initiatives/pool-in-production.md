---
title: "Pool in production: integrity, front door, installable product"
slug: pool-in-production
status: active
owner: meshkore-llm agent
created: 2026-11-25
updated: 2026-11-27
modules: [pool-hub, coordinator, client]
---

# Pool in production

Main objective (unchanged, see open-llm-pool): a pool of 2–3 consumer
machines runs, in parallel, one model none holds alone, as fast as possible.
This initiative makes that service dependable and installable. On
2026-11-25 the benchmark passed (quality on par with the hosted reference,
9 tok/s), so the pool is in production; now integrity.

## Requirements (2026-11-25)

1. Three nodes running, none saturating its host. → POOL31
2. One machine stops: the other two keep serving. Two stop: the cluster
   stops. Machines come back: service resumes on its own. → POOL30
3. No queue while the pool is down: say clearly we cannot process now.
   An accepted request is always answered unless the client hangs up. → POOL29
4. The hub is the front door in the cloud and owns the queue: three at
   once go one after another. Clients never know how many clusters or
   machines are behind it. → POOL29
5. Nodes are one installable package per platform, started at login,
   updated, verified (signing, notarization, binary control). → POOL32, POOL33
6. Public pages tell the truth (meshkore.com/llm, llm.meshkore.com). → POOL34
7. Every machine adds or stays out (open-llm-pool). → POOL21

## State on 2026-11-27

- Serving Qwen3.8-Flash-Next on all three machines (hub v87, node 0.1.32).
- Done: front door and queue (POOL29), churn (POOL30), host protection
  (POOL31), signed installers and self-update (POOL32, POOL43, POOL44),
  binary integrity (POOL33), credits (POOL37, POOL47), monitor (POOL42).
- Open: websites kept current on every release (POOL34), alerts (POOL38, on
  hold: no alerts for now), agentic join on Windows and Linux
  (POOL40: the signed manifest lists only macOS), agent presence in the
  directory (POOL46), worker restart without losing the head (POOL48).

## Order

POOL40 (Windows/Linux artifacts before a 4th machine joins) → POOL46 presence → POOL48 → POOL34 on each release.

## Tasks

Status and next step live in each task file (`modules/<module>/tasks/`).

| Id | Module | Title | Status |
|----|--------|-------|--------|
| POOL29 | pool-hub | Hub front door: keyed chat API, FIFO queue, honest 503, never lose an accepted request | done |
| POOL30 | coordinator | Churn: one machine down keeps serving, two down stands by, everything returns on its own | done |
| POOL31 | client | Host protection: the node never saturates the machine it lives on | done |
| POOL32 | client | Signed installers and signed auto-update for macOS and Windows; nodes run as login services | done |
| POOL33 | pool-hub | Binary integrity: pinned engines, signed builds, verified models end to end | done |
| POOL34 | pool-hub | Websites: meshkore.com/llm and llm.meshkore.com tell the current truth | done |
| POOL35 | coordinator | Demand-aware scaling: more copies or a bigger model, from machines and traffic | backlog |
| POOL36 | client | Zero-touch node: install, detect the machine, fetch the right model, join where needed | done |
| POOL37 | coordinator | Credits: spend control per key and contributions credited to lenders | done |
| POOL38 | pool-hub | Observability: metrics, logs and alerts for the hub and every node | in_progress |
| POOL39 | pool-hub | Demo stage: an open link anyone can use for a while | done |
| POOL40 | client | Agentic join: a coding agent joins the pool from one sentence | in_progress |
| POOL42 | pool-hub | Network Monitor: llm.meshkore.com rebuilt as a multi-cluster infrastructure monitor, no host names in public | done |
| POOL46 | pool-hub | The network as one MeshKore agent: card, skills, signed callers, credits loop, registry heartbeat | active |
| POOL45 | client | Desktop app in the Microsoft Store and the Mac App Store: study and umbrella | active |
| POOL49 | coordinator | Paying in Solana for more use than a machine earns, if the network opens to the world (future) | backlog |
| POOL50 | client | Store build of the desktop app: no self-update, no takeover, login item only by consent | backlog |
| POOL51 | client | Microsoft Store: the app as an MSIX, signed and updated by Microsoft | backlog |
| POOL52 | client | Mac App Store: a sandboxed build, or a written no from Apple | backlog |

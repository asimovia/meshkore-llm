---
id: POOL33
title: "Binary integrity: pinned engines, signed builds, verified models end to end"
status: done
priority: high
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL15, POOL32]
blocks: []
---

## Why

Every binary and model a node runs must be the one we built and published.

## What

- Engines: sha256 of the llama.cpp build pinned per platform; the hub refuses nodes on another build (POOL15).
- Models: sha256 verified before use (done); mirror-first (done).
- Builds: reproducible build notes, SBOM per release, signatures recorded in the release diary.
- Hub: refuses node versions below a floor once auto-update exists.

## Done when

A node with a tampered engine or model is refused or refuses itself; covered by tests with negative controls.

## Resolution (2026-11-27)

Built (`465329e`):
- packaged engines pinned by sha256 (the node refuses a tampered engine, `client/node/src/pool/engine.rs`);
- models verified by sha256 before use and re-verified weekly;
- releases signed (Developer ID plus the Ed25519 node manifest).
Not done: SBOM per release. The hub refusing other engine builds stays in POOL15.
Check: `cargo test -q -p hyverk-node engine`.

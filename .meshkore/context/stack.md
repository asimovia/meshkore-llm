---
title: Stack
updated: 2026-11-27
---

# Stack

| Piece | Where | Notes |
|---|---|---|
| Pool crate | `shared/pool` | Catalog (`catalog.toml`), placement, identity, protocol. |
| Hub | `server/pool-hub` | Rust. Sessions, placement, links, relay, credits (`credits.rs`), agent (`agent.rs`), front door (`front.rs`), monitor and docs (`site/`). |
| Node | `client/node` (`src/pool/`) | Rust `hyverk-node`: engine supervisor, model store, local API, self-update. |
| Desktop app | `client/tray` | Tauri shell, node as sidecar, llama.cpp as resources. |
| Engine | llama.cpp b12977 (v1.1.1, RPC protocol 11) | RPC split by layers; `ggml-rpc-server -c` weight cache. A copy forms only from nodes on one build (POOL15). |
| Releases | `scripts/release-*.sh`, `scripts/package-*` | Signed, notarized dmg; Windows installer; signed manifests on R2. Runbook W1. |
| Model mirror | R2 `meshkore-data` → `data.meshkore.com/models/` | sha256 checked on download. |
| Hub deploy | `agents/infra/agents-host` (`./deploy.sh`) | Tenant of Fly `meshkore-agents-host`. |

- Legacy code still in the tree, unused by the pool: `server/coordinator`,
  `server/rag`, `server/sandbox`, `inference/` (Python), `training/`, `proto/`.
- Model files stay outside git. Secrets live in
  `meshkore/.meshkore/credentials/` and `llm/.meshkore/credentials/`, never
  in the repo, Fly, Workers or the machines.

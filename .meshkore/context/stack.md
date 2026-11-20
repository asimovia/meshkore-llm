---
title: Stack
updated: 2026-11-20
---

# Stack

| Piece | Where | Notes |
|---|---|---|
| Coordinator | `server/coordinator` | Rust. HTTP, WebSocket, cluster generations. |
| Node client | `client/node` | Rust `hyverk-node`. |
| Shared crates | `shared/` | Config, proto, comms, training, synthesis. |
| Layer forward | `inference/` | Python. |
| LoRA runtime | `training/` | Python. |
| Local runners | `scripts/` | prepare-model, run-coordinator, run-node, smoke. |

- Model files stay outside git (`HYVERK_MODEL_DIR`, default under `~/.hyverk/model`).
- Secrets stay in `.meshkore/credentials/` and `.meshkore.local`.

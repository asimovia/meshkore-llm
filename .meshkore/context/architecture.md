---
title: Architecture
updated: 2026-11-20
---

# Architecture

- Coordinator owns node registry, layer assignment, and inference routing.
- An active generation is a full layer cover. Requests use only that generation.
- A new generation drains the previous one after in-flight work finishes.
- A node is ready after its layer server starts, not merely after a download hint.
- Optional `HYVERK_API_KEY` gates inference POSTs.
- Python helpers: `inference/node_forward.py`, `inference/cluster_entry.py`.
- Rust routing: `server/coordinator/src/serving_clusters.rs`, `ws_handler.rs`.

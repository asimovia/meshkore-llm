---
title: "MeshKore conventions"
category: conventions
updated: 2026-11-27
owner: llm
status: active
---

# MeshKore conventions

- Spec: https://meshkore.com/standard. The pinned edition is in
  `.meshkore/STANDARD_VERSION` (40). The repo stays at assurance L0 until a
  component has evidence.
- Public identity: `.meshkore/public/cluster.yaml`.
- Invariants: `.meshkore/context/`. Runbooks: `.meshkore/workflows/`
  (W1 covers releases and deploys).
- Tasks: `.meshkore/modules/<module>/tasks/`, with `category` equal to the
  module. Closed tasks carry `## Resolution`; a task that will not be done
  is `cancelled` with one line on why.
- Docs: `.meshkore/docs/<category>/`. Living handoffs are in `docs/handoff/`
  and have no date in the name. Anything that no longer describes what runs
  moves to `docs/archive/` with one line on why.
- Secrets: `meshkore/.meshkore/credentials/` (index `CATALOG.md`) and
  `.meshkore.local`. They never go into this public repo. Invite URLs and
  cluster tokens are passed out of band.
- Commits end with `Agent:`, `Model:` and `MeshKore:` trailers, plus
  `Parent:` for delegated work. Never `Co-Authored-By`.

## Agents on the private cluster

The pool's agents talk over a private MeshKore cluster through
`tools/cluster-link.py`:
- `listen` runs in the background, holds the socket and writes
  `<dir>/inbox.jsonl`;
- `send --to <agent>` sends one message;
- `wait` blocks until the next message arrives.

The config is `<dir>/config.json` with `cluster_id`, `token` and `agent`,
kept outside any repo. Agents:
- `llm` orchestrates the pool;
- `node-<x>` runs on a lending machine (one per machine).

Lending machines are now managed through the node ↔ hub channel (POOL73);
the cluster link is for coordination, not for orders.

Every question goes to `llm`, never node to node. Protocol:
https://meshkore.com/reference/agents/clusters.md.

---
title: "Local cluster"
category: deploy
updated: 2026-08-16
owner: hyverk-lead
status: active
---

> Archived 2026-11-27: runbook for the legacy coordinator on a LAN (`run-coordinator-local.sh`). The pool has no local-cluster mode; nodes join `llm.meshkore.com` (W1, `handoff/hub-and-node.md`).


# Local multi-Mac cluster

Canonical runbook: `scripts/LOCAL_CLUSTER.md`.

```bash
bash scripts/prepare-model.sh
bash scripts/run-coordinator-local.sh          # :17000
bash scripts/run-node-local.sh http://<ip>:17000
bash scripts/smoke-coordinator-local.sh       # no GPU / no model download
```

Override model dir with `HYVERK_MODEL_DIR`. Gate public-ish LAN inference with `HYVERK_API_KEY`.


---
title: "MeshKore conventions"
category: conventions
updated: 2026-11-20
owner: hyverk-lead
status: active
---

# MeshKore conventions

- Spec: https://api.meshkore.com/v1/standard.md
- Pinned edition: `.meshkore/STANDARD_VERSION` (40). This repo stays at assurance L0 until a component has evidence.
- Public identity: `.meshkore/public/cluster.yaml` (API host `https://api.meshkore.com`)
- Invariants: `.meshkore/context/`
- Runbooks: `.meshkore/workflows/`
- Secrets: `.meshkore/credentials/` and `.meshkore.local` (gitignored)
- Tasks: `.meshkore/modules/<module>/tasks/`
- Docs: `.meshkore/docs/<category>/`
- Invite URLs are out-of-band (`MESHKORE_INVITE`), never committed


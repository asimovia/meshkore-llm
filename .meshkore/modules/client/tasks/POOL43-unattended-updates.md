---
id: POOL43
title: "Every node keeps itself current, unattended"
status: done
priority: high
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, node, update]
depends_on: [POOL32, POOL40]
blocks: []
---

## What was done (0.1.24, `c1ee2a9`)

- **App.** Every 10–14 min it checks the signed Tauri update
  (`data.meshkore.com/downloads/updates/darwin-aarch64.json`), then asks its
  node for a turn. The hub lets one machine of a copy go at a time, and
  never while front-door requests are in flight. A head drains first.
- **Headless node.** It checks the Ed25519-signed manifest
  (`downloads/node/manifest.json`) every 10 min, with the same turn and
  drain.
- **Reporting.** `/status` shows `update.mode` and `last_check`; the
  monitor shows them in each node's tooltip.

## Resolution (2026-11-27)

Live on every Mac. The 0.1.32 rollout updated every Mac with no manual
step. Check: `hyverk-node ctl status` shows `update.last_check`
moving and the version matching the manifest.

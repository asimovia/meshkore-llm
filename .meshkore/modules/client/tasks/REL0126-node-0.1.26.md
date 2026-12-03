---
id: REL0126
title: "Node release 0.1.26"
status: done
priority: medium
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [release, node]
depends_on: []
blocks: []
---

## What

POOL44: source self-update under a supervisor; one node per state dir.

## Resolution (2026-11-27)

- Commits: fc27313, signed release 7dcf142.
- Outcome: published (app update live first, node manifest after).
- How it ships: W1 (`.meshkore/workflows/W1-release-and-deploy.md`). The
  signed dmg and the headless package go to R2 under `downloads/`, and the
  manifests go up last.
- Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json`
  names the current release; older versions are listed in git history.

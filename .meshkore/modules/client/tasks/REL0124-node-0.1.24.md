---
id: REL0124
title: "Node release 0.1.24"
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

POOL43: every node keeps itself current, unattended.

## Resolution (2026-11-27)

- Commits: c1ee2a9, signed release 11ea4c2.
- Outcome: published.
- How it ships: W1 (`.meshkore/workflows/W1-release-and-deploy.md`). The
  signed dmg and the headless package go to R2 under `downloads/`, and the
  manifests go up last.
- Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json`
  names the current release; older versions are listed in git history.

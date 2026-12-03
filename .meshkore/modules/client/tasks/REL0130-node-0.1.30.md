---
id: REL0130
title: "Node release 0.1.30"
status: done
priority: medium
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-26
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [release, node]
depends_on: []
blocks: []
---

## What

Hotfix: DiskShort as a struct variant, plus a test that every node message round-trips.

## Resolution (2026-11-27)

- Commits: a920cee (merged d6c455b).
- Outcome: published.
- How it ships: W1 (`.meshkore/workflows/W1-release-and-deploy.md`). The
  signed dmg and the headless package go to R2 under `downloads/`, and the
  manifests go up last.
- Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json`
  names the current release; older versions are listed in git history.

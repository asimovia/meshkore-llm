---
id: REL0129
title: "Node release 0.1.29"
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

POOL41: limits off, disk short reported, LAN/internet logged, head load progress, worker prune, same_files.

## Resolution (2026-11-27)

- Commits: 07fab26, signed release d57260b.
- Outcome: published, then replaced by 0.1.30: the node's DiskShort message
  could not be serialized, so hub sessions failed. Rule it produced: every
  node↔hub message must round-trip in a test (added in 0.1.30).
- How it ships: W1 (`.meshkore/workflows/W1-release-and-deploy.md`). The
  signed dmg and the headless package go to R2 under `downloads/`, and the
  manifests go up last.
- Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json`
  names the current release; older versions are listed in git history.

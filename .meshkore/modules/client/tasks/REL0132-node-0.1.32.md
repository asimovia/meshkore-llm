---
id: REL0132
title: "Node release 0.1.32"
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

POOL41: the head goes on the Mac with the most free memory, the worker PC lends its full VRAM, the engine is kept through a dropped session, pong timeout 60 s; includes 0.1.31.

## Resolution (2026-11-27)

- Commits: 2f8b212, published 4c58394, hub v87.
- Outcome: published after a 10-minute canary; every pool node updated itself
  within 30 minutes.
- How it ships: W1 (`.meshkore/workflows/W1-release-and-deploy.md`). The
  signed dmg and the headless package go to R2 under `downloads/`, and the
  manifests go up last.
- Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json`
  names the current release; older versions are listed in git history.

---
id: POOL44
title: "A node built from source rebuilds itself from our signed releases"
status: done
priority: high
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, node, update, windows]
depends_on: [POOL43]
blocks: []
---

## What was done

- **0.1.25 (`ec4a3b8`).** The signed manifest names the release commit
  (`source.commit`). A node run from our checkout builds that commit in
  `<state>/source`, checks the version, waits for its turn and restarts
  into it. A failed build keeps the running binary and shows the error in
  `/status`. Packaged builds never do this; `HYVERK_SOURCE_UPDATE=off`
  turns it off.
- **0.1.26 (`fc27313`).** Under a supervisor (`HYVERK_SUPERVISED=1`, e.g.
  a Windows scheduled task) the node replaces itself in place and exits. A
  `<state>/node.lock` keeps one node per state directory.

## Resolution (2026-11-27)

The worker PC went from 0.1.30 to 0.1.32 with no manual step. Check: its `/status` shows `version 0.1.32` and `update.mode: source`.
`scripts/release-node.sh` refuses a dirty tree or a commit not on origin.

---
id: POOL19
title: "Fast fail: per-node health, short reconnect timeout"
status: active
priority: high
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-22
tags: [pool, health, churn]
depends_on: [POOL16]
blocks: []
---

## Done so far

- The node pings every 10 s, and the hub drops idle links after 30 s.

## Left

- Per-node health with a cooldown: a node that fails while starting or
  serving is left out of plans for a while. The hub already has
  `HYVERK_POOL_COOLDOWN_SECS` for start failures; extend it to failures
  while serving.
- A short reconnect timeout on the node.
- The head reports a dead member, so the hub replans at once instead of
  waiting for the timeout.

Files: `server/pool-hub/src/hub.rs`, `client/node/src/pool/session.rs`.

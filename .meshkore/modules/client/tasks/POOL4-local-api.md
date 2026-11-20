---
id: POOL4
title: "Local OpenAI-compatible endpoint on loopback"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-20
tags: [pool, api]
depends_on: [POOL3]
blocks: []
---

## Scope

`client/node/src/pool/local_api.rs`.

- `/v1/chat/completions` and `/v1/completions` forwarded to the current head
  with streaming, a cached route, and one retry on a stale key or a refused
  connection.
- `/v1/models`, `/status`, `/control/settings` for the future tray app.
- Bound to `127.0.0.1`; Host and Origin must be loopback.
- Works while lending is paused.

## Done when

A client on the same machine streams a reply from a head on another node.
Met: 667 ms to first token, 22.6 tok/s on the local two-node run.

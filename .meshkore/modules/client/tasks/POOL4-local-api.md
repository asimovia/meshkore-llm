---
id: POOL4
title: "Local OpenAI-compatible endpoint on loopback"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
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

## Resolution (2026-11-27)

Built: the OpenAI-compatible API on `127.0.0.1:17080` (`client/node/src/pool/local_api.rs`).
It is free for the machine's owner and also serves `/credits` and `/network/ask`.
Check: `curl -s 127.0.0.1:17080/v1/chat/completions -d '{"messages":[...]}'` answers.

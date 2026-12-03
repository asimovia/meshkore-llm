---
id: POOL24
title: "End-to-end encrypted request path from consumer to head"
status: backlog
priority: medium
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
tags: [pool, privacy, e2e]
depends_on: [POOL20]
blocks: []
---

## Why

Today the consumer's API link ends TLS at the hub, so the hub sees the
prompt, and so does the head. The public docs say so. The hub's view
can be removed.

## Plan

- The consumer node asks the hub for a route, as it does now. The hub
  answers with the head's iroh address and a short-lived signed
  authorization.
- The consumer opens a direct iroh QUIC stream to the head on a second
  ALPN, for example `meshkore-llm/api/1`. The head checks the
  authorization and carries the stream to its local `llama-server` gate.
- The hub link remains the fallback. Docs and the site tell the user which
  path a request took.

## Done when

On the direct path the hub forwards no request bytes. The privacy text in
`site/docs/security.md` and on meshkore.com/llm is updated, together
with the owner of the meshkore.com/llm page.

## Next step (2026-11-27)

Hub answers a route with the head's iroh address and a signed short-lived
authorization; the consumer opens `meshkore-llm/api/1` straight to the
head. Start after POOL48, which is the stability blocker.

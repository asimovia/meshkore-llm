---
id: POOL39
title: "Demo stage: an open link anyone can use for a while"
status: done
priority: medium
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL29, POOL37]
blocks: []
---

## Why

For a demo stage everything must be reachable through a link without asking for a key.

## What

- A `demo` plan: a shareable link (https://llm.meshkore.com/demo/<token>) and a matching key that work without signup, with a time window, per-IP rate limits and a total budget; switch on/off without a deploy.
- The demo page (`/try`) gains streaming and longer answers under the same limits when demo mode is on.
- Demo traffic never starves internal keys (lower queue priority).

## Done when

The operator opens demo mode, shares a link, visitors use the model through it, internal agents keep their latency; closing demo mode stops it at once.

## Resolution (2026-11-27)

Built in `9bc30ad`: open demo mode until a set time (`demo` plan, per-IP
limits, lower queue priority). Check: `cargo test -q -p hyverk-pool-hub demo`.

---
id: POOL55
title: "Jobs from a node's local API leave a slot free for Try it"
status: done
priority: high
owner: llm
category: pool-hub
initiative: open-llm-pool
created: 2026-11-30
updated: 2026-11-30
tags: [pool, hub, try-it, slots]
depends_on: []
blocks: []
---

## Problem

Try it could sit on "Waiting for the first words…" for minutes, and a
second try could queue for 120 s and fail, when both engine slots were taken
(`links_active 2`, `requests_active 2`). Front-door batch work already leaves
one slot free (`BATCH_KEEPS_FREE`). API links opened by member nodes (their
local OpenAI-compatible API) did not: they checked only the per-node cap,
so two long member jobs could hold both slots.

## Change

`open_link` with `LinkPurpose::Api` refuses with `Busy` when taking the
link would leave fewer than `BATCH_KEEPS_FREE` slots (capped at
`parallel - 1`). The demo link still takes the last slot.

Tests: `member_requests_leave_a_slot_for_a_try`, and the per-node cap test
now shows the reserve. The cap test failing before its update is the
negative control.

## Still open

- An HTTP keep-alive connection on the node's API forwarder holds its link,
  and therefore its slot, while idle.
- About 3 tok/s per request on the 3-machine copy. The worker PC's link
  averages about 160 ms per wait, against 40 ms for the Mac worker.

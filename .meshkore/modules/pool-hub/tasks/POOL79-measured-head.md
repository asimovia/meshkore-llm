---
id: POOL79
title: "The head is the machine measured fastest at heading, chosen by the planner"
status: in_progress
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-12-11
updated: 2026-12-11
tags: [placement, speed, head]
depends_on: [POOL71, POOL78]
---

## Why

Live, the 125B copy formed with the RTX PC at the head (it held the whole
GGUF): 1.6-3.2 s per round trip to each Mac and Try it timed out, against
64 ms per round trip with the preferred Mac at the head. The operator's
rule: keep each machine's average time as head and let the algorithm
choose, dynamically, among capable candidates.

## Done (hub, no client release)

- The hub records each machine's ms per token as head, per model: a
  moving average (alpha 0.2) of the copy's decode rate while it
  generates; kept across hub restarts in the link history (`heads`).
- Head order: able to head (file or share-only engine) > best measured
  average for the model (an unmeasured machine ties with the best, so
  preference, file and free RAM decide its first turn) > preference >
  file > free RAM.
- A stable copy moves to another of its machines as head when that one
  measured at most 0.7 x the current head's ms per token.
- `/pool/v1/stats`: `nodes[].head_ms` by model.
- Tests: placement `the_fastest_measured_head_wins`,
  `a_stable_copy_moves_to_a_much_faster_head`,
  `only_a_capable_or_holding_node_heads`; hub
  `a_head_speed_is_measured_while_it_generates`; linkbook moving average
  and restart. Negative controls fail with the logic removed.

## Next

- Deploy, then confirm on the live pool that the head moves off a slow
  machine and the new head's average is lower.

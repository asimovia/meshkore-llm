---
id: POOL66
title: "Honest compute: replay a sample on trusted nodes"
status: in_progress
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-01
tags: [trust, credits]
depends_on: []
blocks: []
---

Temperature 0, fixed seed; compare token hashes; mismatch → quarantine and forfeit unverified credits; earnings consolidate only after checks pass (limits sybils).

## Step 1, 2026-12-01: unchecked earnings are pending

A copy's earnings come from its own head's counters. For a copy with any
machine outside `trusted-nodes.txt` those counters are unchecked, so they
go to `NodeCredit.pending` (shown on the balance page and API as
`credits.pending`, never in `balance`). Test:
`unchecked_copies_earn_pending_credits_only` (negative control: the same
tokens from a trusted copy are spendable). Limits sybils today: a fake
copy farming its own traffic earns nothing spendable.

## Next: the replay check

1. The hub samples requests that strangers' heads serve over API links
   (rate: 1 in N per head, N from the pending total), keeping the request
   body only in memory.
2. It replays the sample at temperature 0, fixed seed, on a trusted copy
   of the same model and quantization, and has both heads return a hash
   of the token ids (the head's own counter, not the text).
3. Equal hashes move that head's copy's pending credits since the last
   check to earned; a mismatch quarantines the copy's machines (bench,
   strike) and forfeits their pending credits.
4. Prerequisites: same model on a trusted copy at check time; llama.cpp
   determinism across Metal/CUDA (to measure: a tolerance of the first K
   tokens may be needed); the head reporting token-id hashes (node change).

---
id: POOL8
title: "Credit ledger and anti-cheat design"
status: deferred
priority: low
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-20
tags: [pool, credits, trust]
depends_on: [POOL5]
blocks: []
---

## Scope

Design, then build, the ledger that pays nodes for lending and charges nodes
for using the pool. The threat list and the starting points are in the
"Trust and credits" section of the initiative. Decide centralized or
decentralized ledger only when outside users exist.

Not started on purpose: with three owned machines there is nothing to
protect, and the measured LAN run (POOL5) comes first.

## Done when

A written design covers each threat in the initiative, with the check that
catches it and the cost of that check in tokens served.

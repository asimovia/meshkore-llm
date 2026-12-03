---
id: POOL60
title: "Hub: public balance by node id or wallet"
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

GET /pool/v1/balance/{node id | prefix ≥8 | mkw_}: credits (granted, earned, spent, balance), totals (requests and tokens served, lending time, earned today), 30 daily rows, latest activity. Counts only. Daily rows live in the ledger JSON and are written with its existing flush; lending time never triggers a write on its own. Code: server/pool-hub/src/balance.rs, credits.rs (DayRow, Activity, statement, resolve, online).

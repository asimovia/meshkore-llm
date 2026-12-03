---
title: "Pool trust and balance: visible credits, honest security"
slug: pool-trust-and-balance
status: active
owner: llm
created: 2026-12-01
updated: 2026-12-01
modules: [pool-hub, client, docs]
---

# Pool trust and balance

## Why

A lending machine can see prompts, keep outputs, alter its shard or inject
behaviour, and without attestation none of this can be prevented (raised in
public review, 2026-12-01). Two goals at once: what can be solved, solved;
what cannot, said plainly. And every lender's
balance visible and closed off: in the app, on a web page per machine,
in the docs.

## Pieces, in order

A · Balance and monitor (first priority)

- POOL60 hub: public read-only balance by node id or wallet (A1)
- POOL61 web page /node/<id> and /wallet/<mkw_> (A2)
- POOL62 docs: where to see your balance (A4)
- POOL63 app menu: balance, earned today, open my dashboard (A3)

B · Security

- POOL64 security.md threat model: guaranteed, mitigated, not solvable without TEE (B5)
- POOL65 end-to-end encryption on the links, caller to head (B1)
- POOL66 honest compute: hub replays a sample on trusted nodes (B3)
- POOL67 trusted tier: `privacy: "trusted"` routes to verified machines only (B2)
- POOL68 node protection audit: no prompt logging, no executing output, bounded inputs (B4)
- POOL69 disk: show it, `max_disk_gb` cap, one reserve, never delete before serving
- POOL70 updates: signatures, OS signatures, no downgrade, keys off the repo
- POOL71 each node stores only its layers: layer blocks on R2, RPC kept (design, review pending)
- POOL72 planner v1: always one copy serving; adoption across hub deploys
- POOL73 node ↔ hub only: signed orders, closed command set, full telemetry
- POOL74 patched llama.cpp for Linux and Windows in CI (follow-up of POOL71 phase 2)

## Main-objective gate

Trust and a visible balance are what keep lenders lending; without lenders
there is no large model across machines. None of this may slow the copy:
encryption and replays run off the token path or sample it.

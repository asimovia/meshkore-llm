---
id: POOL34
title: "Websites: meshkore.com/llm and llm.meshkore.com tell the current truth"
status: done
priority: medium
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, production]
depends_on: [POOL29]
blocks: []
---

## Why

The public pages predate today's pool: they describe no public API, older models and versions.

## What

- meshkore.com/llm: what the pool is now (three machines, Qwen3.6 35B-A3B, speed, quality benchmark), how to join, how to call it (hub API with key once POOL29 ships).
- llm.meshkore.com dashboard: per-node link and speed (POOL21), clusters, waiting reason, versions.
- join.md and FAQ: current versions, sha256, the RAM-next-to-GPU option.

## Done when

Both sites match /pool/v1/stats and the current release.

## 2026-11-25

- meshkore.com/llm (webapp 0.5.2-0.5.3, `21fa971d`, deployed and checked
  live): model, speed, keyed hub endpoint, benchmark, 0.1.13.
- Hub docs (use.md, faq.md, llms.txt, join.md 0.1.13) committed `1f07381`;
  they go live with the next hub deploy. Dashboard per-link view pending.

## 2026-11-27

meshkore.com no longer carries a fixed model, speed or benchmark: `/llm`
and the home read the model and the totals from `/pool/v1/status`,
`/pool/v1/stats` and `/pool/v1/history`. In production (webapp 0.8.1,
`main` `f3edc5fd`): the network as one agent paid in credits, `LLM` in the
site header, FAQ entry, agent reference, join prompt ending in `/credits`.
The hub's `join.md` names 0.1.32 with its sha256.

Not done: production `/llm` and `llm.md` still link the 0.1.22 dmg, and
`llm.md` still describes the first model (Qwen3.6 on two laptops) and a
model roadmap. Fixed on `webapp` branch `claude/llm-docs-cleanup`
(`09dd5535`), built, not deployed.

## Next step

Deploy `claude/llm-docs-cleanup` on the operator's word, check
`https://meshkore.com/llm` links `meshkore-llm-0.1.32-macos-arm64.dmg`,
then close this task. The download link is a constant (`DMG` in
`webapp/tools/build_llm_page.py`) and goes stale at every node release:
either read it from the signed manifest or add it to the release runbook.
The dashboard's per-link view belongs to the monitor's tasks, not here.

## Resolution

Done on 2026-11-27. webapp 0.8.2 (`main` `cf4a99d4`) is in production and
checked: `/llm` and `llm.md` link `meshkore-llm-0.1.32-macos-arm64.dmg`
with the sha256 the hub publishes; no fixed model, speed or benchmark is
left; the first model and the model roadmap are gone; Windows and Linux say
"coming soon" because the signed manifest carries macOS only (POOL40).
What "Next step" above asked for the download link is still open and lives
in the handoff: switch to the hub's `/download/*` links when they exist.


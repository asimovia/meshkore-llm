---
id: POOL17
title: "Try-it page, FAQ, CORS for meshkore.com, MeshKore LLM branding"
status: done
priority: medium
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-22
tags: [pool, site, demo]
depends_on: [POOL10, POOL11]
blocks: []
---

## What

- `POST /pool/v1/try` (`server/pool-hub/src/demo.rs`) runs one prompt on
  the strongest serving cluster, then the least loaded. Limits:
  - one request at a time;
  - 6 per IP per hour;
  - 2000-character prompts;
  - 400-token answers.
- `/try` returns the answer and a summary: tokens in and out, time,
  cluster, model, quantization, machine count, aggregate memory and
  hardware.
- New pages: `/cluster`, `docs/faq.md`, and a clusters table on the
  dashboard.
- CORS on `/pool/v1/status` and `/pool/v1/stats` for `https://meshkore.com`
  and `https://www.meshkore.com`.
- MeshKore LLM branding. Links to https://meshkore.com/llm from the
  header, footer and `llms.txt` (PR #8).

## Done

Live on agents-host v42.

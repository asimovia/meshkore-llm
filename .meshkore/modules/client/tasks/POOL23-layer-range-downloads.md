---
id: POOL23
title: "Workers download only their layer range (after Mesh LLM's layer packages)"
status: backlog
priority: medium
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
tags: [pool, models, download, big-models]
depends_on: [POOL13, POOL20]
blocks: []
---

## Why

Mesh LLM publishes each model as per-layer files, and a stage downloads
only its range. For a 400 GB model over 20 machines nobody could download
the whole file.

## Where we stand

- Since POOL13, a worker downloads the whole GGUF and seeds the RPC cache
  from it.
- Since POOL20, a miss costs only the direct head-to-worker link, not the
  hub. That already makes this task smaller.
- The real limit for big models is elsewhere: in llama.cpp RPC the head
  must hold the whole file. That is a reason for a stage pipeline (POOL22),
  not for layer packages.

## Plan

- R2 serves Range requests, so no separate package format is needed. The
  catalog gets each tensor's byte range, generated once from the GGUF.
- The worker predicts its layers the way llama.cpp `-sm layer -ts` splits
  them: layer `il` goes to the device whose cumulative share passes
  `il / n_layer`. It downloads only those ranges, plus a margin of one
  layer on each side.
- A wrong prediction only costs a miss, served over the direct link. The
  seeding index works with any file that holds the tensors.

## Done when

A worker that holds half of the 27B downloads about half of the file, and
a replan moves less than 5% of its share over the network.

## Next step (2026-11-27)

Generate per-tensor byte ranges for the pinned IQ3_XXS parts into the
catalog. The node then fetches only its predicted layers with Range
requests. It matters once a model is bigger than any member's disk.

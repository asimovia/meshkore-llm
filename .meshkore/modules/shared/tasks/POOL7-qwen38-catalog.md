---
id: POOL7
title: "Qwen3.8-27B catalog entry with verified hashes"
status: cancelled
priority: medium
owner: code-agent
category: shared
initiative: open-llm-pool
created: 2026-11-20
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, catalog]
depends_on: [POOL1]
blocks: []
---

## Scope

Tier T0 in `docs/archive/model-tiers.md` is Qwen3.8-27B. The catalog only has Qwen3.6
entries because the GGUF hashes must be read from the files themselves.
From a network that reaches Hugging Face, download the Q8_0 and Q4_K_M GGUF,
record size and sha256, and add both to `shared/pool/catalog.toml` with a
rank above the Qwen3.6 entries.

## Done when

`Catalog::builtin()` validates and a node can fetch and verify the file.

## Resolution (2026-11-27)

Superseded: the catalog pins Qwen3.8-Flash-Next 125B-A6B UD-IQ3_XXS (POOL41); the 27B tier is not planned.

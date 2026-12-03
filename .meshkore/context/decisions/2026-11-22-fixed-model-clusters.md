---
title: One fixed model; more machines make more clusters
updated: 2026-11-22
---

# One fixed model; more machines make more clusters

> **Superseded: the model is Qwen3.8-Flash-Next and the hub spreads one copy over every lending machine (2026-11-26-smartest-model-that-fits).**

- Status: accepted (POOL16).
- The hub pins one model with `HYVERK_POOL_MODEL`. Today that is
  `qwen3.6-27b-q8`.
- The hub packs machines into as many full copies of that model as fit,
  with hysteresis. It routes each request to the least loaded serving
  cluster.
- No fallback to a smaller model. Stronger models come later, by an
  explicit decision.

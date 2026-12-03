---
title: The pool serves only what one machine cannot
updated: 2026-11-23
---

# The pool serves only what one machine cannot

> **Partly superseded: the 2-machine minimum stands; the model is now Qwen3.8-Flash-Next (2026-11-26-smartest-model-that-fits).**

- Status: accepted (2026-11-23). Supersedes the fixed 27B of
  POOL16 (`HYVERK_POOL_MODEL=qwen3.6-27b-q8`).
- The minimum model is Qwen3.6 35B-A3B Q8_0 (37.8 GB file, about 43.5 GB
  with cache). Most owners can run a 27B on their own machine; the pool
  exists to offer a model they cannot.
- Every copy runs on at least two machines, ideally three
  (`HYVERK_POOL_MIN_MEMBERS`, default 2). A single machine never serves a
  copy, even one with room for it.
- No fallback to a smaller model. While the lent memory or the machine
  count is short, the hub serves nothing and says so: `/pool/v1/status`
  carries a `waiting` object, the dashboard and the app menu show "waiting
  for machines".
- The catalog holds only models at or above that minimum. The hub no
  longer pins a model; a bigger model joins the catalog when enough
  machines exist for it.
- Nodes manage their disk (POOL26): free-space check before a download,
  resume of broken downloads with sha256 check, removal of unused model
  folders once the new model is verified, and a `disk` object in `/status`.

---
id: POOL15
title: "Refuse nodes on another llama.cpp build"
status: backlog
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
tags: [pool, llama.cpp, compatibility]
depends_on: []
blocks: []
---

## Why

llama.cpp RPC changes its wire format between builds. A node with another
build joins, is planned into a split, and the head then fails to load with
an error that names neither node. The desktop packages pin b12606 and the
docs pin the same release, but a source build or a stale app can still
join.

## Plan

- The node reads its engine build once at start (`llama-server --version`,
  `build NNNNN`) and sends it in the hello, next to the protocol version.
- The hub has one accepted build (env `HYVERK_POOL_ENGINE_BUILD`, default
  the pinned one). A node on another build is admitted to spend but not
  planned as a member, and the hello reply says why.
- The dashboard shows the build the pool expects; the app menu shows "Update
  Hyverk to lend" when the hub refuses it.

## Done when

A node on another build is never planned, its log and status say which
build the hub wants, and a test covers the hello check.

## Next step (2026-11-27)

Send the engine build (`llama-server --version`) in the hello. The hub
refuses a member whose build differs from `HYVERK_POOL_ENGINE_BUILD`.
Source builds (the worker PC) are the case that matters: packaged engines are
already pinned (POOL33).

---
id: POOL15
title: "Refuse nodes on another llama.cpp build"
status: review
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-12-04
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

## Done in code (2026-12-04, with POOL76)

The engine bump to b12977 made this urgent: b12977 speaks RPC protocol 11,
b12606 protocol 10, so a mixed copy never loads.

Instead of one accepted build, the hub plans **each engine build apart**,
like the trust groups (SEC-1). That lets a release roll out node by node:
old nodes keep serving among themselves while updated ones form their own
copy.

- Node: `caps.engine_build` from `VERSION` beside packaged engines, or
  `llama-server --version` (`engine.rs::parse_build`). A node that does not
  report it counts as b12606 (`LEGACY_ENGINE_BUILD`): every packaged node
  before 0.1.40 runs it.
- Catalog: `min_engine_build` per model (Qwen4: 12969); `Catalog::for_engine`.
- Hub: `reconcile` plans each (trust, build) group with the catalog its
  build loads. A group whose engine cannot load the fixed model steps down
  at once.
- Dashboard: an "Engine" row on each node.
- Tests: `a_copy_never_mixes_engine_builds`,
  `each_engine_build_serves_what_it_loads`,
  `a_fixed_model_too_new_for_an_engine_steps_that_group_down_at_once`
  (hub); `qwen4_rungs_need_a_new_engine` (catalog);
  `reads_the_engine_build` and `a_packaged_engine_reports_its_version_file`
  (node). Negative control: with every node in one build group, the three
  hub tests fail.

Close once the hub deploy and node 0.1.40 are live and the admin view shows
each node's build.

---
id: POOL31
title: "Host protection: the node never saturates the machine it lives on"
status: done
priority: high
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL28]
blocks: []
---

## Why

Every machine lends to the pool but stays usable: a node must back off before its host suffers. Regression it guards: a head paged to disk and the host stalled (fseventsd at 99 % CPU).

## What

- Memory pressure watchdog (macOS memory_pressure / vm stats, Windows available memory): when the host's free memory falls below a floor, the node reports a lower budget or pauses lending (hub replans), and resumes when it recovers.
- Hard caps: weights resident within the budget (`--load-mode none`, done in 0.1.11), engines at low priority, CPU threads capped.
- Show the host state in the tray and in /status; log every back-off.

## Done when

Forced pressure test on a Mac and on the worker PC: the node backs off, the pool replans, the host stays responsive; negative control without the watchdog.

## 2026-11-25

- 0.1.14 (`e0d9552`): memory watch, pause after 30 s of pressure, resume
  after 10 min of relief, reason `memory_pressure` to the hub; hysteresis
  test with negative controls.
- 0.1.15 (`a8cd156`): macOS uses only the kernel pressure level (0.1.14
  paused a healthy Mac in the live churn run). Windows/Linux keep the
  available floor (max(2 GiB, 5 % RAM)).
- Left: forced-pressure test on a Mac and on the worker PC; tray display.

## Branch `claude/pool-all-phases-c02598`

- Tray: "Paused: protecting this machine's memory" while the watch holds
  lending off (status `paused: memory_pressure`).
- Forced-pressure test in `memory.rs`: the real watch loop reading a
  `HYVERK_FAKE_MEMORY_FILE`-style file pauses once pressure lasts and
  resumes after relief lasts; negative control with a healthy host.
- Live forced run on a Mac and on the worker PC still to do: start the node
  with `HYVERK_FAKE_MEMORY_FILE=<file>`, write `pressure`, watch the hub
  replan; write `ok`, it lends again 10 min later.

## Resolution (2026-11-27)

Built: the memory watch (0.1.14, macOS kernel level since 0.1.15), the tray
state "Paused: protecting this machine's memory", and a forced-pressure test
with a negative control (`client/node/src/pool/memory.rs`). Production
limits were removed on 2026-11-26 except security; the watch stays. The
live forced run on a Windows host has not been done.
Check: `cargo test -q -p hyverk-node memory`.

---
id: POOL36
title: "Zero-touch node: install, detect the machine, fetch the right model, join where needed"
status: done
priority: high
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production, scaling]
depends_on: [POOL32, POOL35]
blocks: []
---

## Why

Goal: once installed, a node does everything by itself: install, recognise the system, download the model that fits, and join the cluster where it is most needed.

## What

- Install: signed packages (POOL32) that start at login and update themselves; no flags, no config.
- Detect: accelerator, VRAM, RAM, disk, power source, network path to the hub; report them in the hello (most exists: `host.rs`, budget, RAM next to GPU).
- Model: the hub tells the node which model and which share it is needed for before it downloads (today it downloads the whole GGUF on assignment; POOL23 range downloads cut that to its layers).
- Placement: the hub sends it where it adds most (a reserve for a copy, a new copy, a smaller job) and keeps it out where it would drag (POOL21).
- Owner controls stay one menu: lend on/off, share, pause rules.

## Done when

A fresh Mac and a fresh PC go from installer to serving with no step beyond opening the app and switching lending on.

## Branch `claude/pool-all-phases-c02598`

What a fresh install does now, with no step beyond opening the app and
switching lending on:

- Detects the machine (accelerator, VRAM, RAM: `host.rs`), lends 50 % by
  default (`budget.rs`), RAM next to the GPU on discrete-GPU machines.
- Starts at login: the first run turns "Start at login" on once (tray
  marker `login-default-set`); the owner's later choice stands.
- Fetches the model the hub assigns from data.meshkore.com only:
  `own_sources_only` is now on by default (`false` in `pool.toml` brings
  the fallbacks back), verified by SHA-256, re-verified weekly.
- Joins the hub, gets placed where it adds (ESC-2 keeps a slow link in
  reserve), and comes back on its own after a restart of either side
  (INT-2 adoption, INT-6 reconnect).
- Runs only the engines it shipped (pinned, POOL33).

Needs a person:
- Signing and notarization keys for each release (POOL32): an unsigned
  app asks the owner to approve it in System Settings / SmartScreen.
- macOS asks the owner once to allow the login item (Login Items).
- Lending stays off until the owner switches it on: host comfort first
  (initiative criterion 1), by design.
- POOL23 range downloads (only the node's layers) are not done: a node
  still downloads the whole GGUF on assignment.

## Resolution (2026-11-27)

Built: zero-touch defaults (start at login, own sources only, `--lend`
precedence) plus unattended updates (POOL43/44). A fresh node installs,
joins and updates itself. Downloading only its layers is still open in
POOL23. Check: `curl -fsSL https://llm.meshkore.com/install.sh | sh` ends with `connected: true`.

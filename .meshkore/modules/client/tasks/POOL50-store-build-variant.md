---
id: POOL50
title: "Store build of the desktop app: no self-update, no takeover, login item only by consent"
status: backlog
priority: medium
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-27
updated: 2026-11-27
tags: [pool, production, distribution, stores]
depends_on: [POOL45, POOL48]
blocks: [POOL51, POOL52]
---

## Why

Both stores forbid things the direct download does on purpose (POOL45): an
app that updates itself, starts at login unasked, or signals other
processes. One build variant serves both stores.

## What

A Cargo feature `store` on the tray app (`client/app`), off by default:

1. Self-update compiled out: `update.rs`, the Tauri updater and the "Check
   for updates" menu item. The node's coordinated update turn is not used.
2. `takeover.rs` compiled out. Two copies on one machine (store and direct)
   are told apart by the port: the second one finds 17080 taken, says so
   and exits.
3. No login item on first run. A menu item asks; the platform call is
   POOL51's (`windows.startupTask`) and POOL52's (`SMAppService`).
4. Lending off until the owner turns it on, with one sentence saying what
   it does. Battery pause stays on.
5. State directory taken from `HYVERK_STATE_DIR`, which each store build
   points inside its own container.
6. Quitting the app stops the node and the engines; nothing survives.
7. Reading Ollama's model folder off in this build.

## Blocked by POOL48

A store updates the app on its own
schedule, so a member restarts outside the hub's update turn. That is
exactly the POOL48 case and it is not covered yet: llama.cpp's head aborts
when a worker's RPC server drops, and the copy reloads, about 15 minutes.
Until POOL48 is done, every store update of one machine takes its copy down
once. The code of this task can be written before; no store build ships
before POOL48 is done.

## Negative control

A test that builds with `--features store` and fails if the updater, the
takeover code or an unasked login item is reachable.

## Done when

`cargo build -p <tray app> --features store` produces an app that, on a
clean macOS and a clean Windows machine, installs nothing outside its own
folder, does not update itself, does not start at login until asked, and
leaves no process after Quit. The direct build is unchanged.

---
id: POOL58
title: "The app works without its owner: lending on, alerts in the menu, Windows updates (2026-12-01)"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-12-01
updated: 2026-12-01
tags: [pool, tray, onboarding, updates, windows]
depends_on: [POOL57]
blocks: []
---

## Why

Once someone installs the app, we have no contact with them. The app has to
start taking part by itself and tell its owner, in the menu, what is wrong
and what to do.

Seen on 2026-12-01:

- A clean Mac installed the dmg and stayed off: lending was off by default
  and nothing in the menu asked the owner to turn it on.
- The Windows PC could not hold the model (disk). Only the monitor said so;
  the owner's menu did not.
- The Windows app never updated itself: `updates/windows-x86_64.json` was
  never published (404, "Could not fetch a valid release JSON").

## Changes

- **Lending starts on** in the direct builds (dmg, Windows setup). This
  happens once per machine, including machines that installed an earlier
  build with it off. An owner who turns it off later keeps it off. The
  store builds keep it off, as review asks for an explicit choice; their
  first line says "Collaboration is off. Click to turn it on".
- **Alert line** at the top of the menu, shown after it has lasted about
  9 s:
  - the engine failed, or the node did not start (click opens the log);
  - not enough disk, with how much to free on which disk (click opens the
    models folder);
  - the pool cannot be reached (click opens the monitor);
  - lending is off (click turns it on).
  Every alert except "lending is off" also turns the tray icon red and sets
  the tooltip.
- The node's `/status` carries `disk_short`.
- **Windows updates:** each release publishes
  `updates/windows-x86_64.json`, with the NSIS setup signed by the updater
  key. The setup comes from the CI build of the same commit.

## Menu and icon

- The menu opens with the switch:
  - "MeshKore LLM: On / Off / Paused / starting";
  - what this machine is doing;
  - "Turn Off" or "Turn On".
  Then the pool line, then the settings. Off is the owner's choice: no
  alert.
- Tray icon:
  - pale gray: off or paused;
  - blue: on;
  - red: something keeps the machine out.
  This applies on macOS and Windows.
- Native tray menus have no switch control, so a text toggle stands in for
  it. A popover with a real switch would need its own window.

## Pause on battery that did not resume

A Mac on battery stayed paused after its cable went in, and only resumed
when "Pause on battery" was unticked. The node read IOKit's time-remaining
estimate, where only "unlimited" counted as mains power. That estimate can
read "unknown" (-1), which counted as battery. The node now reads the
providing power source, the one `pmset -g batt` shows, and only "Battery
Power" counts as battery. A test checks it against `pmset` on the machine.

## Release

0.1.35 follows W1: canary on one Mac first, then manifests for macOS,
Windows and Linux.

## Shipped (2026-12-01)

0.1.35 is published for every platform: the signed and notarized dmg, the
Windows setup (CI, signed for the updater here), and headless packages for
macOS, Linux and Windows. Manifest commit 231e5d5. Hub releases followed
for `/download/windows` (now the setup, not the headless package) and for
the `/get` label.

- Canary: one Mac ran 0.1.35 for more than 10 min. The copy
  re-formed with it, Try it answered and the session never dropped. The
  local API still gave "pool head: error sending request". 0.1.32 does the
  same, so that is POOL55, not this release.
- The rest updated themselves, the Windows PC in app mode. Its update state went from "Could not fetch a valid
  release JSON" to up_to_date, which is the first Windows self-update.
- The copy reloaded once (head SIGABRT on the update turn, as W1 expects)
  and served again within minutes.
- Open: a node that goes offline during the update window must be
  reported, not silently dropped.
- The tray menu was not checked on screen.
- Stores: not listed yet.

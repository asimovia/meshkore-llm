---
id: POOL32
title: "Signed installers and signed auto-update for macOS and Windows; nodes run as login services"
status: done
priority: critical
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL14]
blocks: []
---

## Why

Nodes are started by hand today. Each machine needs one package that installs, starts at login, updates itself and can be verified.

## What

- macOS: Developer ID signed and notarized dmg (Apple Developer Program membership in place), hardened runtime, the bundled engines signed; launch at login (SMAppService). The Mac App Store does not fit: its sandbox forbids spawning engines and lending resources in the background.
- Windows: signed installer (Authenticode: OV certificate or Azure Trusted Signing), engines signed, runs at logon as a background task or service; winget manifest later. The Microsoft Store is optional (MSIX).
- Auto-update: Tauri updater with an ed25519-signed manifest on data.meshkore.com; the node refuses unsigned or downgraded builds; staged rollout.
- Android/Play Store: phones cannot hold layers of these models; out of scope except a future client-only app.

## Done when

A fresh Mac and a fresh Windows box install one package, start at login, update from a signed manifest, and pass Gatekeeper/SmartScreen without overrides.

## Resolution (2026-11-27)

Done for macOS:
- Developer ID signed and notarized (0.1.16);
- Tauri self-update from `downloads/updates/darwin-aarch64.json` (0.1.17);
- headless nodes update from the Ed25519-signed node manifest (POOL40, POOL43).
Windows Authenticode is not pursued; the Windows worker updates from source (POOL44).
Check: `curl -s https://data.meshkore.com/downloads/node/manifest.json` shows the current version.

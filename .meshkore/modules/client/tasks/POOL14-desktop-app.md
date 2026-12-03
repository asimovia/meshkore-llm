---
id: POOL14
title: "Desktop app and installers for macOS and Windows"
status: done
priority: high
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, desktop, tauri, packaging]
depends_on: [POOL9]
blocks: []
---

## Built

- `hyverk-node pool`: starts with no config. Hub `https://llm.meshkore.com`
  (or `HYVERK_HUB`), host name as label, state in `~/.hyverk` (or
  `HYVERK_STATE_DIR`), engines found beside the executable or in the app
  bundle. Lending off on a first start unless `--lend`.
- Device from `llama-server --list-devices`, so a Vulkan build lends an AMD
  or Intel GPU. `POST /control/shutdown`. Engine pid files and a sweep of
  leftover engines at start. Windows: job object that kills the engines
  with the node, engines started without a console window.
- `client/tray`: Tauri v2 app, node as sidecar, llama.cpp b12606 as
  resources. Adopts a node already on 17080; restarts its own after three
  silent polls; Quit and OS quit events send `/control/shutdown`.
- `scripts/package-macos.sh` (`.app`, `.dmg`, signing and notarization
  hooks), `scripts/package-windows.ps1` (NSIS, `.msi`, Vulkan engines,
  signing hook), `.github/workflows/desktop.yml`.

## Verified on the M5 Pro (2026-11-21)

Packaged `.app` (47 MB, 30 MB of it engines) against a local hub with a
second node from the command line: joined with lending off, lent after the
settings call, formed the 35B-A3B split as head, answered at 40.8 tok/s.
Quit stopped the engine and the node (exit 0). `kill -9` of the node: the
app started a new one in about 8 s, which killed the orphaned
`llama-server` from its pid file and served again at 41.2 tok/s.

Not verified: the Windows build (the node passes `cargo check` for
`x86_64-pc-windows-msvc`; the tray app needs `llvm-rc` to cross-check, so
CI is its first build), and the `.dmg` on a machine whose endpoint-security agent scrambles every
file written to a disk image.
`package-macos.sh` checks the image and says so; build it elsewhere.

## To publish

macOS, direct download (the primary channel):

1. Apple Developer Program membership; create a "Developer ID Application"
   certificate and an app-specific password.
2. Run `scripts/package-macos.sh` with `APPLE_SIGNING_IDENTITY`,
   `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID` set, or add them (and
   `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` as a base64 .p12) as
   repository secrets and run the `desktop` workflow.
3. `spctl -a -vv --type install dist/MeshKore-LLM_*.dmg` must say
   `source=Notarized Developer ID`.

Mac App Store, later and optional: needs the App Sandbox
(`com.apple.security.app-sandbox`, and `inherit` on the sidecar and the
engines), state inside the container, `SMAppService` instead of a launch
agent for start at login, and a review against guideline 2.4.2. Expect
questions about background compute; describe it as an opt-in, user-capped
contribution with a visible off switch.

Windows:

1. A code signing certificate (OV, EV, or Azure Trusted Signing).
2. Run `scripts/package-windows.ps1` with `TAURI_WINDOWS_SIGN_COMMAND`
   set, or set that secret and run the workflow.
3. Microsoft Store: submit the signed `.msi` or NSIS `.exe` as a Win32 app
   in Partner Center (silent install: `/S` for NSIS, `/qn` for msiexec).
   The engines are bundled, which the policy against downloading code
   needs.

Both: put the files behind a download page on `llm.meshkore.com` once the
hub is live (POOL11), and bump `version` in `client/tray/src-tauri/tauri.conf.json`
for each release.

## Done when

Signed builds for both systems install on a clean machine, join the public
hub, lend after the menu switch and quit without leaving an engine.

## 0.1.3: name, upgrades, log path (2026-11-23)

From the install report on the second Mac:

- The bundle is now "MeshKore LLM.app". The identifier stays
  `com.meshkore.hyverk`, so settings and the node identity carry over.
  The main binary stays `hyverk`.
- The copy you open takes over. Every copy shares the identifier, and the
  single-instance lock is keyed by it, so a new copy used to wake the old
  one and exit. Before that lock, the app now stops any other running copy
  and the node it started: the shutdown API, then SIGTERM and SIGKILL if
  the orphaned node hangs. An app replaced in place restarts into the new
  build when it is opened again. The login item moves to the new copy, and
  the old `Hyverk.plist` is removed.
- join.md: the upgrade steps and the real log path,
  `~/Library/Logs/com.meshkore.hyverk/node.log`.
- Node: a session that held for 60 s resets the reconnect backoff, so a
  reset from a proxy or a hub restart reconnects at once instead of after
  30 s.

Published 2026-11-23: dmg on R2 (sha `c18b7711…3d1d`), join.md `935eff9`, hub v44.

## 0.1.4 (2026-11-23)

Version reported from the app, OS CA store for iroh, clean endpoint close, settings load logged. Published: dmg sha `87623aae…507b`, join.md `2f98fdb`, hub v45.

2026-11-23: 0.1.5 published. Low Power Mode pause is its own setting, off by
default, with a menu checkbox. Catalog adds Qwen3.6 35B-A3B Q8_0 (rank 30,
~43 GB footprint), so two 48 GB Macs split one model (POOL18). dmg sha256
`15737e3e45ae6dcac980e6e38adc57caecf3e2d02f3988ca080467fa1f5ff05b`.

## 0.1.6 (2026-11-23)

POOL26: pool minimum 35B-A3B Q8 on two machines, waiting state in the menu,
node disk checks, download resume, cleanup of unused models, `disk` in
`/status`. dmg sha `3783405e…8e20`.

## 0.1.7 (2026-11-24)

Catalog serves the 35B from data.meshkore.com, then r2.dev, upstream last;
the node enforces that order itself and logs the source. Package step
refuses a catalog without the mirror first or with a file missing from the
mirror. dmg sha `b8f5b3f6…9f76`.

## Resolution (2026-11-27)

Done for macOS: "MeshKore LLM.app" signed with Developer ID and notarized,
every release from 0.1.16 to 0.1.32 (dmg on R2, link in `site/docs/join.md`).
The Windows installer will not be built: the worker PC runs a source build that
updates itself from our signed releases (POOL44).
Check: `spctl -a -vv "/Applications/MeshKore LLM.app"` prints `Notarized Developer ID`.

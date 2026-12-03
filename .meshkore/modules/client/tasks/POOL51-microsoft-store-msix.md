---
id: POOL51
title: "Microsoft Store: the app as an MSIX, signed and updated by Microsoft"
status: backlog
priority: medium
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-27
updated: 2026-11-27
tags: [pool, production, distribution, stores, windows]
depends_on: [POOL50, POOL40]
blocks: [POOL52]
---

## Why

First of the two stores (POOL45): registration is free, Microsoft signs the
package, so the Windows certificate we do not have stops mattering, and
Windows users get an install with no SmartScreen warning and no command
line. Today the only Windows machine in the pool updates from source
(POOL44) and the signed manifest lists no Windows package (POOL40).

## Depends on a working Windows app

The Store needs an app that installs and runs, not a certificate. State on
2026-11-27:

- 0.1.33 ships the headless node for Windows (`install.ps1` and the
  `windows-x86_64` vulkan and cpu packages in the signed manifest).
- The Tauri tray app for Windows is built by the `desktop` CI job (NSIS and
  msi). That job is failing; it is fixed and published after 0.1.33.
- That package has no Authenticode signature (there is no certificate), so
  SmartScreen warns. The Store is what removes that warning.

This task starts when the tray package runs on a clean Windows 11 machine.

## What

1. MSIX with Microsoft's `winapp` CLI (`winapp init`, `winapp pack`), from
   the `store` build (POOL50). Engines (`llama-server.exe`,
   `ggml-rpc-server.exe`, DLLs) inside the package.
2. Start at login through the `windows.startupTask` manifest extension. The
   owner opens the app once and agrees; a task the owner turned off in
   Windows cannot be turned back on by code, and the menu says so.
3. State inside the package folder. The model files (tens of GB) go with
   the app on uninstall: say it in the description.
4. On a clean Windows 11 machine: install, first run with no firewall
   prompt (engines on loopback, links outbound), lend, update to a second
   version through the Store flight, uninstall leaves nothing.
5. Listing and notes for the reviewer, written so nobody reads a miner
   (policy 10.2.6): it runs an open-weights language model; lending is a
   switch the owner controls; credits are not a currency, have no cash
   value, cannot be bought or sold; nothing is paid; the source is public
   under the Sustainable Use License; privacy page
   `https://meshkore.com/privacy#llm`.

## Only the operator can do

Partner Center account in Asimovia's name, reserve "MeshKore LLM", accept
the agreement, age rating and export forms (the app uses TLS and QUIC),
screenshots, submit, and decide whether to appeal a rejection.

## Done when

On a clean machine the app is installed from the Microsoft Store, starts at
login after the owner agrees, lends, and updates through the Store. Then
`/join`, `llms.txt` and meshkore.com/llm name the Store as the Windows
download, and POOL52 is decided with the review result in hand.

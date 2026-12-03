---
id: POOL52
title: "Mac App Store: a sandboxed build, or a written no from Apple"
status: active
priority: low
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-27
updated: 2026-11-30
tags: [pool, production, distribution, stores, macos]
depends_on: [POOL50, POOL51]
blocks: []
---

## Why

Both stores are wanted (POOL45). The Mac one is the uncertain one:
the sandbox needs real changes and review may read lending memory as an
"unrelated background process" (guideline 2.4.2). No volunteer-computing
client is in that store today. It goes second so the Microsoft review
result is known first. The notarized dmg stays as the main Mac download
either way.

## What

1. State directory inside the app's container (`HYVERK_STATE_DIR`).
   Existing users' models are not visible from the store build: download
   again, or the owner picks the old folder once and the app keeps a
   security-scoped bookmark. Decide which before building.
2. Login item with `SMAppService.mainApp`, asked, never on by itself.
3. Node sidecar and engines signed with `com.apple.security.app-sandbox`
   and `com.apple.security.inherit`; the engines load their own dylibs from
   the bundle. This is the step with no documentation from Tauri: test it
   first, on its own, before anything else in this task.
4. Entitlements `network.client` and `network.server` (loopback API, QUIC).
5. `productbuild`, new certificates (Apple Distribution, Mac Installer
   Distribution) and a provisioning profile in the existing team.
6. TestFlight for Mac on a clean machine: install, agree to lend, serve a
   request as a cluster member, quit leaves no process.
7. Submit with the same plain notes as POOL51, plus: the model is the app's
   stated purpose, not a side job; weights are data with pinned checksums.

## Sandbox test (2026-11-30): it works

The bundled node and the engines run inside the App Sandbox. The test
build was signed with Apple Development:

- the node as the main executable, with `entitlements.store.plist`
  (app-sandbox, network.client, network.server);
- `llama-server`, `ggml-rpc-server` and their dylibs with
  `entitlements.inherit.plist` (app-sandbox plus inherit).

Results:

- The node started inside the sandbox. Its state went to
  `~/Library/Containers/<id>/Data/.hyverk`, the container's own home, so
  `HYVERK_STATE_DIR` needs no code.
- The local API listened on 127.0.0.1.
- The device probe ran `llama-server --list-devices` as an inherited child
  and found `MTL0`. Metal works.
- One trap: compute the engines' `SHA256SUMS` pins **after** signing.
  Re-signing changes the files, and the node then refuses an engine that
  does not match its pin.

Decision (2026-11-30): submit for approval. The listing and the reviewer
notes describe the feature as collaborating to run large language models. The notes also say, in full,
that when collaboration is on, this Mac runs part of a model together with
other machines and answers requests from other users of the network. It is
opt-in, off by default, paused on battery and in Low Power Mode, and its
memory use is chosen and shown in the menu.

## Expect

At least one rejection and an appeal. Plan for the answer staying no;
that closes the task too, with Apple's text kept here.

## Only the operator can do

Certificates and profile, the agreements, listing, and how far to appeal.

## Done when

The app is listed in the Mac App Store, or Apple's written refusal is
recorded in this file and `/join` keeps the dmg as the only Mac download.

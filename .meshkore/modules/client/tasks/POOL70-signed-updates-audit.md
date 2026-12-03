---
id: POOL70
title: "Updates: signature, OS signature, no downgrade, keys off the repo"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [security, updates]
depends_on: []
blocks: []
---

Goal: audit and guarantee every update path.

## Already in place

- **App self-update (Tauri):** minisign over each archive, with the pubkey
  built into the app (`tauri.conf.json` `plugins.updater.pubkey`). The
  plugin only accepts a newer version.
- **Headless node self-update:** Ed25519 over `manifest.json` with
  `release-key.pub` built into the binary (`shared/pool/src/release.rs`,
  `verify_strict`). An unsigned or forged manifest is refused. It checks
  size and sha256 of each package, refuses URLs outside the mirror, checks
  the engine pins, and refuses anything not newer (`release::is_newer`).
- **install.sh / install.ps1:** Ed25519 over the manifest (OpenSSL 3 or
  Python; .NET in PowerShell), size and sha256, engine pins. install.sh
  also checks Apple's signature and Team ID on macOS.
- **macOS:** Developer ID signature and notarization for the app, the dmg
  and the node package.
- **Private keys** (updater, release, Apple) live only in the release
  machine's credentials folder. None is tracked in git; CI holds no
  signing key.

## Closed now

- install.sh and install.ps1 refuse a manifest older than the installed
  version, unless `HYVERK_ALLOW_DOWNGRADE=1` is set.
- security.md has a new "Updates" section: the two keys, a table of every
  path, the OS signatures, and "open source changes nothing if the
  private key is secret". The wrong line ("the app installs releases
  signed with the release key") is gone. Known gaps lists the update gaps.

## Remaining

- **Windows Authenticode:** the direct setup and the node package are
  unsigned, because no code-signing certificate exists yet (acquiring
  one is the operator's decision). The Store build is signed by Microsoft.
- **Freshness:** manifests carry no expiry, so a mirror could hold back
  updates by serving an old valid manifest. Fix: an `expires` field
  signed into the manifest, which the node refuses once it is past.
- **install.sh on a bare Mac** (no OpenSSL 3, no Python): it falls back
  to Apple's signature and Team ID. Acceptable, and documented.

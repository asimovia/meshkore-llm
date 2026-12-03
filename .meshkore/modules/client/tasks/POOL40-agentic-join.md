---
id: POOL40
title: "Agentic join: a coding agent joins the pool from one sentence"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, production, install, update, agents]
depends_on: [POOL32, POOL33, POOL36]
blocks: []
---

## Why

Goal: a developer tells their coding agent "go to
llm.meshkore.com and join the pool" and that is all. The agent reads the
site, downloads and verifies what it needs, installs it, connects and stays
serving, with no buttons, approvals or GUI steps. Humans can still install
the dmg. macOS, Linux and Windows.

## What

1. Agent entry point on the hub site: `llms.txt` and `/join` (Markdown),
   exact steps per OS, checks, what "done" looks like, stop / uninstall /
   update.
2. `install.sh` (macOS, Linux) and `install.ps1` (Windows) served by the
   hub: detect OS, arch and accelerator; download only from
   data.meshkore.com; verify the SHA-256 against the Ed25519-signed
   manifest (our key, public half in the scripts and docs); macOS also
   `codesign`/`spctl` with our Team ID; install without GUI; start at login
   (LaunchAgent, systemd --user, Scheduled Task); idempotent, re-run
   updates; `--uninstall`.
3. Headless node packages per platform (`hyverk-node` + llama.cpp engines +
   `SHA256SUMS`), built by `scripts/package-node*.{sh,ps1}`.
4. Self-update of the headless node: signed manifest every ~6 h with
   jitter, verify, swap, restart; one machine of a cluster at a time (hub
   lease).
5. Everything the tray does, through the local API or `hyverk-node ctl`.

## Done when

The release key exists and its public half is in `shared/pool/release-key.pub`;
the artifacts and the signed manifest are on data.meshkore.com; a fresh
macOS, Linux and Windows machine each join with the one-line install and
show `lending: true` and an engine role in `/status`.

## 2026-11-27

Against "Done when":

- Release key: `shared/pool/release-key.pub` is on main. Met.
- Signed manifest: `data.meshkore.com/downloads/node/manifest.json` and its
  `.sig` answer 200, version 0.1.32. Met for macOS.
- The hub serves `/join`, `/install.sh` and `/install.ps1` (200), and the
  site's copyable prompt points an agent at `/join`.
- Joined and lending on 0.1.32 (`/pool/v1/stats`): two macOS machines and
  one Windows machine.

Not met: the published manifest lists only `macos-arm64` and
`macos-arm64-app`. `install.sh` on Linux and `install.ps1` on Windows read
that same manifest, so a fresh Linux or Windows machine has nothing to
download through the one-line install, while `/join`, `llms.txt`,
meshkore.com/llm and meshkore.com/docs all give that command for the three
systems. Not tried on a fresh machine: this is read from the manifest and
the scripts. The Windows machine in the pool updates from source (POOL44).

## Next step

Publish the Linux (cpu, vulkan, cuda) and Windows packages in the signed
manifest (`scripts/package-node.sh`, `scripts/package-node-windows.ps1`,
`scripts/release-node.sh`), then run the one-line install on a fresh Linux
and a fresh Windows machine and see `lending: true` in `/status`. If that
cannot happen soon, say "macOS only for now" in `/join`, `llms.txt` and the
two meshkore.com pages instead of giving a command that fails.

## 2026-11-27, later

Confirmed: the 0.1.32 manifest carries macOS only and the
pool's Windows worker updates from source (POOL44). `scripts/release-node.sh` now
refuses a release without the Linux and Windows packages (`bb0138f`), and
0.1.33 carries them. The hub will serve stable links,
`/download/{macos,linux,windows}`, redirecting to the current file in the
manifest; on this date they answer 404.

Meanwhile meshkore.com says "coming soon" for Windows and Linux (`webapp`
branch `claude/llm-docs-cleanup`, not deployed). The hub's `/join` and
`llms.txt` still give both commands.

## What waits on this task

meshkore.com shows Windows and Linux as "coming soon" (webapp 0.8.2). The
change that puts the commands back is built on `webapp` branch
`claude/llm-node-0133` and must be deployed only after 0.1.33 is published
and the hub's `/join` gives the three commands again. Steps and gate:
`meshkore/.meshkore/modules/webapp/tasks/llm-10-web-after-node-0133.md`.


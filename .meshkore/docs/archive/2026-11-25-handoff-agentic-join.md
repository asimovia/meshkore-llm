# Hand-over — agentic join (POOL40), 2026-11-25

Branch `claude/pool-agentic-join`, from main `33cba71` (since merged). Task:
`.meshkore/modules/client/tasks/POOL40-agentic-join.md`.

## What exists

| Piece | Where |
|---|---|
| Signed manifest (Ed25519 over the exact bytes, hex), single public key | `shared/pool/src/release.rs`, `shared/pool/release-key.pub` |
| Headless node self-update (6 h ± 1 h, sha256 + pins, staging, hub turn, head drain, `current` pointer, exit for the launcher) | `client/node/src/pool/update.rs` |
| Restart turn on the hub: one per cluster every 10 min, never with a peer away or just back, never while the hub is stopping | `UpdateLease` in `protocol.rs`, `update_lease` in `hub.rs` |
| `hyverk-node ctl …` (status, lend, share, ram, battery, update, logs, wait) and `hyverk-node release …` (keygen, manifest, sign, verify); `POST /control/update`; `/status` with `update` and `logs` | `client/node/src/pool/ctl.rs`, `local_api.rs` |
| Headless packages | `scripts/package-node.sh` (macOS arm64, Linux cpu/vulkan/cuda), `scripts/package-node-windows.ps1` |
| Release signing | `scripts/release-node.sh` |
| Installers | `server/pool-hub/site/install.sh`, `install.ps1` (served by the hub with the key filled in) |
| Agent doc | `/join` (`site/docs/join-agent.md`), `llms.txt` |
| End-to-end installer test | `scripts/test-install.sh` |

Headless install layout: `<root>/{install.json, current, good, tries,
versions/<v>/, run.sh|run.ps1, hyverk-node|hyverk-node.cmd, logs/}`;
`<root>` = `~/.hyverk/node` or `%LOCALAPPDATA%\MeshKore\node`. State
(identity, settings, models) stays in `~/.hyverk`. On macOS the default
installs the app (dmg) and `--headless` the bare node; they cannot coexist
(same port and identity) and the script prevents it.

## Verified

- Tests: pool 55, hub 89, node 65 green; `cargo check --workspace --tests`
  clean. Negative controls: tampered manifest, other key, badly encoded
  signature, unset key, URL outside the mirror; staging with a broken pin,
  path traversal; signing after edit; restart turn.
- `scripts/test-install.sh` green with sh and dash, OpenSSL 3 and the Python
  verifier: installs, reruns without download, updates, rejects an edited
  manifest, a different package and an off-pin engine; launcher falls back to
  `good`; uninstall keeps state.
- `scripts/package-node.sh` builds `hyverk-node-0.1.20-macos-arm64.tar.gz`
  (unsigned) on macOS.

## Not verified at hand-over

- **`install.ps1` never run.** It has `-SelfTest` (valid and forged RFC 8032
  vectors) and repeats it before trusting the verifier. First test on a
  Windows machine: `& ([scriptblock]::Create((irm …/install.ps1))) -SelfTest`,
  then a full install with `HYVERK_INSTALL_TEST_*` against a local mirror.
- Linux and Windows packages not built (Linux CUDA: WSL2 with the CUDA
  toolkit, or CI with `nvcc`).
- Real systemd `--user`, LaunchAgent and Scheduled Task; the self-update loop
  against the real mirror; app mode (`hdiutil` + `spctl`) with the real dmg.

## Release steps

1. **Release key** (once): `hyverk-node release keygen
   ../.meshkore/credentials/node-release.key` → paste the printed public key
   into `shared/pool/release-key.pub` (replacing `UNSET`) and index it in the
   credentials `CATALOG.md`. Without it, installers and self-update refuse
   (on purpose).
2. Node release (version from `tauri.conf.json`, W1): `scripts/package-node.sh`
   on macOS with Apple credentials (sign + notarize),
   `scripts/package-node.sh vulkan|cpu|cuda` on Linux,
   `scripts\package-node-windows.ps1` on Windows; copy the `.tar.gz` files to
   `dist/node/`, the signed dmg to `dist/`; `scripts/release-node.sh` signs
   and verifies; upload to R2 `meshkore-data/downloads/node/` with the
   commands it prints (manifest last).
3. Hub deploy to serve `/install.sh`, `/install.ps1`, `/join` and
   `/release-key.pub` with the new key (W1 §3).
4. Headless nodes self-update only from the version carrying this code; the
   app keeps its Tauri updater.

## Risks

- An old hub ignores `UpdateLease`: the node falls back to its own stagger
  (hash of the id, up to 30 min). After the hub deploy the turn is strict.
- A release without an artifact for a platform leaves those machines on their
  version (not an error).
- `--share` and lending are applied once through the local API; never pass
  `--lend` on every start (with POOL36 it would override later owner changes).

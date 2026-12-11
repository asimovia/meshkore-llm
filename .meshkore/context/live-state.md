# Live state of the pool (handoff, 2026-12-03)

Snapshot for whoever picks the pool up next. Live numbers always come from
`https://llm.meshkore.com/pool/v1/status` and `/pool/v1/stats`; this file
says what is deployed, what is not, and what comes next.

Machine roles used below: **head-capable Mac** (48 GB Apple Silicon, the
preferred head), **second Mac** (48 GB Apple Silicon), **worker PC** (8 GB
CUDA GPU, Windows).

## Deployed now

- **Hub:** release v129 of the Fly app `meshkore-agents-host` (tenant
  `hyverk`), built from llm `e1e57ad` (2026-12-11): POOL78 (local networks
  first) and POOL79 (head chosen by measured ms per token, `nodes[].head_ms`). Before it, v123 from `6f59b7d`. Includes `111486d`,
  `8f428c4` (listed below as pending: now live) and `b33a828` (a copy
  whose head fails 4 requests in a row is reformed). Health check: W2.
- **Pinned model:** `HYVERK_POOL_MODEL=qwen3.6-35b-a3b-q8` in
  `agents/infra/agents-host/tenants.json` (agents `dc5fc2e`). Other hub
  env: min members 2, fill 85 % (Apple unified memory only), RAM off,
  spread on, a protected machine and update-gap OK for POOL75.
- **Serving:** the 35B Q8 on the two 48 GB Macs (40.5 GiB). The worker PC
  is connected but not in the copy (no disk room for a share).
- **Nodes:** all three machines on node 0.1.38 (signed, notarized; dmg,
  Windows setup and tarballs on R2, signed manifest).
- **125B shares on disk:** complete on both Macs (both models staged by
  shares, visible in the admin view). The worker PC has none: about 22 GB
  free on its system disk and a disk cap of 0.

## Pushed but not deployed

- llm `111486d`: a member that serves its share of the fixed model in a
  live copy is not left out for lack of disk. Without it, a hub restart
  with a disk-short member in a copy re-forms that copy without it (a short
  reload). Harmless today: the worker PC is not in the copy. Deploy it with
  the next hub deploy, announced beforehand.

- llm `8f428c4` (POOL65 hub side): the hub offers an end-to-end link only
  when both nodes advertise `e2e` in their hello; it then relays Noise IK
  ciphertext. Nodes before 0.1.39 never advertise it, so they keep plain
  links. Join docs and `llms.txt` (`c5736cf`) give the Linux and Windows
  one-command installs.

## Release 0.1.40 (engine b12977 + Qwen4; supersedes the unpublished 0.1.39)

`tauri.conf.json` is at 0.1.40. 0.1.39 was built and signed on the Mac but
never published; do not publish it. 0.1.40 carries everything 0.1.39 had
(end-to-end node links, POOL65; Windows engines in a job object, POOL68
phase 2) plus:
- **Engine llama.cpp b12977** (Qwen4 support). RPC protocol 11: a b12977
  node and a b12606 node cannot share a copy.
- **POOL15:** the node reports its engine build; the hub plans each build
  apart and offers a build only the models it loads.
- **MTP opt-in** on the head (`<model id>.mtp.gguf` beside the model).

**Order is not optional this time:**

1. Hub deploy (W1 §3) from a clean `llm` origin/main, **before any 0.1.40
   node**. Without the build grouping, an old hub would put a b12977 node
   in a copy with b12606 nodes and the copy would never load. Check
   `/pool/v1/status` is `serving` (nothing changes while every node is on
   b12606) and Try answers.
2. Patched macOS engine: `scripts/build-llama-macos.sh` (b12977, applies
   `meshkore-b12977.patch`), then node 0.1.40 (W1 §2–2b) on every
   platform; the Windows engines come from the official b12977 zip.
3. Canary on the worker PC first: it is outside the serving copy, so the
   Macs keep serving on b12606. Its admin row must show `llama.cpp b12977`.
4. Then the Macs, with `HYVERK_UPDATE_GAP_OK=1` (already set): while one
   Mac is on each build there is one reload gap (POOL75 "engine change
   without POOL28"); the copy re-forms on b12977 once both are updated.
5. Checks: E2E links offered with `e2e`; the PC's engine in a job object;
   every node's admin row shows b12977; a real request answers.
6. Measure (decision 2026-12-04-engine-b12977-and-faster-engine): b12606
   vs b12977 on the same model, then Qwen4 Q8_0 with and without MTP.

**Before step 2, put Qwen4 in the release.** A node runs only models in
its own compiled catalog (`session.rs`, "not in this node's catalog"), so
Qwen4 left out of 0.1.40 means another node release. Upload
`qwen4-35b-a3b-q8_0.gguf` and `qwen4-35b-a3b-q6_k.gguf` to R2 `models/`
(S3 multipart, keys in the credentials catalog; from a machine with a fast
link), check both sha256 by reading back from `data.meshkore.com`, then
move the two entries from `catalog-pending.toml` to `catalog.toml`. The
hub keeps serving the 125B / Qwen3.6 until the operator pins a Qwen4 rung
or the 125B stops fitting.

## Next steps to the 125B

1. (12-03: the worker PC's system disk now has far more than 30 GB free; the download cache was cleared. Check the admin view shows its disk cap above 0.) The worker PC needs about 30 GB free on its system disk (its share is
   about 6 GiB, plus the disk margin the node keeps). Once space is freed,
   the node reports a disk cap above 0 in the admin view.
2. Deploy `111486d` and pin `HYVERK_POOL_MODEL=qwen3.8-flash-next-iq3xxs`
   (agents `tenants.json`), announced to the coordinating session. The
   35B keeps serving while the worker PC stages its share
   (make-before-break); the hub switches only when every member holds its
   share on disk. Condition: no member over its memory budget and no swap.
   The 125B (55.9 GiB) fits only on all three machines; never on the two
   Macs alone.
3. Check the switch: the 125B serves from disk, a real request answers
   (Try), no swap on any machine.
4. Forced step-down test: take one member out; the 35B must serve again
   from disk in under 3 minutes.
5. 2 h soak with a check every minute, then report "ALL READY".

What protects the switch (hub, all tested with negative controls):
make-before-break keeps the serving copy until the next model is on
disk; staging respects each machine's disk cap; a copy is kept while a
member is away within its reconnect grace (property test with short head
disconnects); a machine without disk for its share does not count toward
the fixed model, so the pool steps down at once instead of going idle.

## Open follow-ups

- **POOL74:** patched engines (share-only head) for Linux and Windows.
- **Engine handover in 0.1.39:** POOL75 phase 2. A node update hands the
  running engine over instead of reloading the copy.
- **POOL65 follow-ups** (in the task): an active hostile hub can still pick
  peers or downgrade to plain links; pinning the expected head id on the
  worker side and refusing downgrade between two e2e nodes are next.
- **B3** (POOL66): the hub replays a sample of requests on trusted nodes.
- **"Turn Off" in the tray menu** misbehaves; not yet documented in this
  repo. Open a task under `modules/client/tasks/` when it is picked up.
- Smaller: the hub does not know shares staged for earlier layouts;
  `demo::tests::eleventh_try_waits_and_one_at_a_time` is flaky (shared
  global state); `hyverk-rag` has a known failing test.

## Infrastructure and how each piece deploys

| Piece | Where | How it deploys |
|---|---|---|
| Pool hub (API, front door, monitor, admin) | Fly `meshkore-agents-host`, tenant `hyverk`, behind `llm.meshkore.com` | W1 step 3: clean worktrees of `agents` and `llm`, `HYVERK_SRC=<llm> agents/infra/agents-host/deploy.sh`. Env in `tenants.json`; secrets with `fly secrets set --stage`. Restarts every tenant; the copy is adopted. |
| Iroh relay for node links | Fly `meshkore-pool-relay` (`agents/infra/pool-relay`) | `fly deploy` from that folder; only when the relay changes. |
| Node releases (dmg, Windows setup, tarballs, signed manifest) | R2 bucket `meshkore-data` (`node/…`, `downloads/…`), served at `data.meshkore.com` | W1 steps 1–2: build, sign, `release-node.sh` from a clean tree, upload with wrangler, verify each SHA-256. |
| Stable download links (`/download/{macos,windows,linux}`) and installers | Served by the hub at `llm.meshkore.com` | With the hub (W1 step 3). |
| Model weights | R2 `meshkore-data` behind `data.meshkore.com` | Uploaded once per model; nodes verify SHA-256. |
| Mac App Store / Microsoft Store builds | Store consoles | W1 store section; the operator submits. |

Runbook: `.meshkore/workflows/W1-release-and-deploy.md`. Hub details:
`.meshkore/docs/handoff/hub-and-node.md`.

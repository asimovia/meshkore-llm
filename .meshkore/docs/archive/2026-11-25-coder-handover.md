> Archived 2026-11-27: hand-over of the audit fixes (branch `claude/pool-all-phases-c02598`, merged). Several notes are superseded: pong 60 s and grace 600 s (POOL41), credits on a volume (`/data`), idle 120 s by choice.

# Coder hand-over — remaining phases of the 2026-11-25 audit

Branch `claude/pool-all-phases-c02598`, cut from `main` at `f6e6a9f`. One
commit per item, id in the subject. No merge, deploy or version bump in the
branch itself.

Verified: `cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node`
green (51 + 85 + 59 tests; before 45 + 53 + 52), `cargo check --workspace
--tests` clean, `hyverk-tray` builds and passes its 10 tests (with the
gitignored sidecar and `engines/` placed by hand). Everything is covered by
tests (each guard with a negative control); nothing was measured live.

## Done

| Id | Commit | What |
|----|--------|------|
| INT-2 ph. 3 | `3fb1089` | The node sends `Hello.running` (head only when ready). After a restart the hub adopts a cluster when every member the head names reports the same generation, model, split and readiness, and hands back the same assignment. Inconsistent reports, an id from this hub life or an expired window (`HYVERK_POOL_ADOPT_SECS`, 45 s) release the reporters. While waiting they are out of placement. New ids start above the adopted one. |
| INT-6 | `43dd303` | Node ends the session after 25 s without hub traffic. Kept-engine timer carries an epoch. `Candidate.away`: an away node counts for its cluster but never joins a new one. The hub ignores messages from replaced sessions. |
| ESC-4 | `cbb2cac` | `pool_changed_at` moves only when the fingerprint of eligible candidates (id, bytes) changes. |
| POOL30 | `ecf96b5` | Grace by how the session ended: close/reset 30 s (`HYVERK_POOL_GRACE_SECS`, was 90), silence 10 s (`HYVERK_POOL_SILENT_GRACE_SECS`). |
| ESC-2 / POOL35 / POOL21-lite | `cf97343` | `Candidate.link` (path, rtt, ms_per_wait) from `HeadStats.links`. A node whose wait is > 2× the best measured (and > 30 ms) is held in reserve if a copy can form without it; it joins if there is no other way or there is demand; a stable pool moves the copy off it. Demand: non-empty queue for 60 s → the tier with one more copy. Minimum 2 machines enforced (`HYVERK_POOL_MIN_MEMBERS` never below 2). |
| ESC-6 | `47e6917` | One slot counter per cluster for front door, member API links and demo. FIFO per key, round-robin across keys; 32 queued and 4 in flight per key. `route()` uses live counts. |
| INT-5 | `5d74ff3` | Key checked before body; body up to 8 MiB with an OpenAI-format 413. A cut non-stream response fails the body (no clean 200). 2 s and 5 s backoff between attempts; the final 502 carries the real cause. The relay registers the stream before sending the offer. |
| SEC-2 | `8ab511a` | Allow-list of fields (`protocol::CHAT_FIELDS`); the rest is dropped at the front door. |
| POOL37 | `cd65458` | Per-key plans (`internal`/`metered`/`demo`, `daily=`), daily quota (429 `insufficient_quota`), per-key spend read from the head's response, per-node credits from head counters weighted by bytes, JSON ledger (`HYVERK_CREDITS_FILE`), `GET /pool/v1/credits` (key or node signature). Named internal keys are unmetered. |
| POOL38 / ESC-5 | `fd2e259` | Prometheus `/metrics` (queue, slots, active, tok/s, links, nodes by state, rejections by reason). `x-request-id` end to end and one "request done" line per request. Node `/status` with links. Public feed: node→cluster index, 50 nodes + `nodes_total`, alias for nodes outside the trusted list. |
| POOL39 | `9bc30ad` | `HYVERK_DEMO_OPEN_UNTIL=<rfc3339>`: keyless requests go as key `demo`; 30/h per IP (/64 on IPv6), one demo at a time. Documented in `site/docs/use.md`. |
| POOL31 | `2adc082` | The tray shows the memory pause. Forced-pressure test on the real loop with a `HYVERK_FAKE_MEMORY_FILE`-style file. |
| POOL33 / SEC-3 | `465329e` | Packaged builds never use `PATH`, and engines run only if they match `engines/SHA256SUMS` (written by the packaging scripts after signing). Model re-verification every 7 days (`HYVERK_MODEL_REVERIFY_DAYS`). Engine logs rotate at 20 MiB. |
| SEC-4 | `35898e8` | `set_gate` closes QUIC connections accepted under another gate; every new stream checks the current gate. Direct RPC only to a literal private IP (node, hub and head). |
| POOL36 | `4c1d757` | Models only from data.meshkore.com by default; "Start at login" is enabled once on first run. |
| ESC-7 | `f8a788a` | Per-IP cap groups IPv6 by /64; session cut with > 4096 pending messages; only nodes with a session reach the replay cache; cache capped at 200k. |

## Before publishing: what can bite

1. **Engine pins (POOL33).** A packaged app without `SHA256SUMS` next to the
   engines does not start them. The next release must come from these
   scripts. Check that Tauri does not re-sign files in `engines/` (that
   changes bytes and fails the pin; the node logs "does not match the build
   this app shipped").
2. **`own_sources_only` defaults to `true` (POOL36).** Nodes without it in
   `pool.toml` no longer fall back to Hugging Face if the mirror fails.
3. **Credit persistence.** `HYVERK_CREDITS_FILE` must be on a volume, or it
   is lost on each deploy (later: `/data`).
4. **`HYVERK_POOL_IDLE_SECS=120`** dominates "machine off" time; with INT-6
   nodes it can go to 30–40 s.
5. **25 s pong** behind a proxy that holds frames: if a node reconnects
   often, raise `HYVERK_POOL_PONG_SECS` (later 60 s). Reconnects are cheap
   (engine kept).
6. **A clean session close no longer stops the engine**: it is kept 120 s so
   a restarted hub can adopt it.
7. **Member API links hold a slot**: the front door waits more when owners
   use their local endpoint (correct: llama-server was oversubscribed).
8. **Direct RPC by hostname is rejected**; private IP only.
9. **`/metrics` is open** unless `HYVERK_METRICS_TOKEN` is set.
10. Signed requests from nodes without a session get 403 before touching the
    cache.

## Remaining, with reasons

- **Node pong timeout has no unit test**: it lives in the session loop, which
  needs a full `Runtime`. Validated live.
- **ESC-2 is "lite"**: `ms_per_wait` includes worker compute, which grows
  with its share, so workers with very different shares are not compared
  fairly. Only measured nodes are compared (an unmeasured node is not slow).
  The real planner is POOL21.
- **SEC-2 only at the front door**: member links to the head still pass
  llama-server fields (head caps only `max_tokens`). The list is in
  `hyverk_pool::protocol` for use in `head.rs`.
- **JSON logs**: `tracing-subscriber` lacks the `json` feature in the
  lockfile; logs stay key=value with `rid`.
- **Earnings in node `/status` and the tray** (POOL37): only via signed
  `/pool/v1/credits`.
- **Re-verification on generation change**: rejected on purpose (hashing the
  model on every re-form would slow POOL30 recovery); done every 7 days.
- **POOL23** (download only own layers): not started.
- **Live memory-pressure test** on a Mac and the worker PC (POOL31): steps in
  the task.

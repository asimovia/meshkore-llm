# W2 — Pool health check ("verify everything works")

When the operator says **"verifica que todo va bien"** (or "check the pool",
"is everything working"), run this from top to bottom. Every step has the
command, what passing looks like, and what to do when it does not. Nothing
here needs to be deduced: if a case is missing, add it to §5 after fixing it.

Answer the operator with the §8 summary, not with the raw output.

## 0. The machines

The pool's own machines (roles; ids live in the gitignored
`.meshkore/credentials/machines.json`, label → node id prefix):

| Label | Hardware | Expected role |
|---|---|---|
| M5 Pro 48 GB | Apple M5 Pro, 48 GB | head (preferred) |
| M4 Max 48 GB | Apple M4 Max, 48 GB (the operator's work Mac) | worker |
| Windows RTX 4060 | RTX 4060 8 GB, 32 GB RAM, Windows | worker or reserve (little disk) |
| Small Mac | Apple M5, 16 or 32 GB | reserve / small model |

Any node not in `machines.json` is a **guest** (someone else's machine).
Guests are welcome; never count them as ours, never touch them. When a new
machine of ours joins, add its id prefix to `machines.json` (read it from
`/pool/v1/stats`: hardware in `caps.gpu`, RAM in `ram_bytes`).

## 1. Automated check (always first)

```bash
cd meshkore/llm && python3 scripts/pool-check.py --logs
```

It checks, one line each: pool serving (≥ 2 lending), downloads for
macOS / Windows / Linux (redirect + real file), `install.sh` and
`install.ps1`, every node (ours or guest, version vs latest, update state,
lending and why), our machines that are offline, the live feed (SSE frame,
same generation as `/status`), a real **Try it** request (needs text and a
finish reason), the source guide (the commit `docs/join.md` builds is the
published version), and the hub's recent logs (500s, reforms, flapping
nodes). Exit 1 on any FAIL. Every WARN/FAIL prints the § of this runbook
that handles it.

`--no-try` skips the real request; use it when checking often.

## 2. On the operator's own Mac (this machine)

```bash
curl -s http://127.0.0.1:17080/status | python3 -m json.tool | head -60
tail -50 ~/.hyverk/logs/engine-worker.log   # or engine-head.log
```

Pass: `engine.connected` true, `engine.state.state` `ready`, `lending`
true, version = latest. The app's node log is
`~/Library/Logs/com.meshkore.hyverk/node.log`.

## 3. The web, by eye (two screenshots)

Open in the browser pane: `https://llm.meshkore.com/` (desktop and mobile
375 px) and `/dashboard`. Pass: first screen shows title, Join + Try it,
the pool box (machines, shared memory, model) and "Who is in"; the
dashboard's numbers move within 5 s; `/try` answers. `/people`,
`/contribute` load.

## 4. Versions and updates (how each kind of install stays current)

| Install | How it updates | What the hub does with an old one |
|---|---|---|
| App (macOS dmg, Windows setup) | Reads the signed manifest; downloads and swaps when the hub gives it its turn (one machine of a copy at a time, never mid-request) | Keeps it while the protocol matches |
| Headless tarball (`install.sh`, `install.ps1`) | Same signed manifest | Same |
| Source build (git checkout of our repo) | POOL44: fetches the release's signed commit, builds it in `<state>/source/`, restarts into it on its turn. Off with `HYVERK_SOURCE_UPDATE=off` | Same |
| Any node, protocol changed | — | Rejected at hello: "protocol X not supported, need Y" (the node log and the app say it); the person must update |
| Any node, other llama.cpp build | — | Never mixed into a copy with other builds (POOL15); it waits as a reserve until a copy of its build forms |

Checks:

- `pool-check.py` WARNs a node whose version is not the latest, or whose
  `update.state` is not `up_to_date`; `error: …` in it says why (build
  failed, download failed).
- Latest published = the version in the `/download/*` file names and the
  signed manifest (`/pool/v1/downloads`). A version built but not
  published (see `context/live-state.md`, "pending") is **not** latest.
- A machine stuck on an old version for > 1 h after a release: open its
  node log; app → quit and reopen (it updates on start); source → `git
  -C <checkout> fetch` must reach GitHub, then `POST
  http://127.0.0.1:17080/control/update` on that machine.

## 5. Symptoms → cause → fix

**Try it fails / empty answer / "Compute error" (500 in hub logs).** The
head's engine errors on every request while its node pings. Since hub
`b33a828` the hub reforms the copy after 4 failures in a row
(`HYVERK_POOL_FAILING_ANSWERS`). Before that is deployed, or if it
persists: pause and resume lending on the **worker** of the copy, which
re-forms it:

```bash
curl -s -X POST http://127.0.0.1:17080/control/settings -H 'content-type: application/json' -d '{"lending":false}'
curl -s -X POST http://127.0.0.1:17080/control/settings -H 'content-type: application/json' -d '{"lending":true}'
```

(Local API: only from that machine.) Watch `/pool/v1/status`: `forming`
then `serving` in about 1 min; then run Try it again.

**Not serving (fewer than 2 lending).** Read each of our nodes' `why` in
§1. Wake the machine, open the app, lending on. One machine alone never
serves a copy (by design).

**Forming never ends (> 10 min).** A member is downloading or loading:
`/pool/v1/stats` → node `engine` phase. Downloading: wait (disk must hold
the share). `failed`: §5 engine failed.

**Engine failed on a node.** Its engine log (`~/.hyverk/logs/` on
macOS/Linux, `%LOCALAPPDATA%\com.meshkore.hyverk\logs\` on Windows). Quit
and reopen the app. Repeats: the hub benches it; report to the operator.

**Our machine online but not lending** ("collaboration is off on this
machine"). Someone turned lending off in its app, or the first start
never turned it on. Turn it on in the app on that machine (tray /
menu bar → lend), or `--lend` for a CLI node.

**Our machine offline.** Asleep, app closed, or no network. Wake it, open
the app. Laptops pause lending on battery by default.

**Flapping node** (hub logs: the same node "session ended … read error"
again and again, admitted and gone within minutes). Its network drops the
socket (sleep, Wi-Fi power saving, VPN, corporate proxy). On the machine:
stop sleep while plugged in, check the node log for the reason. If it is
in a copy, every drop can re-form that copy: report it to the operator.

**Live data stale** (dashboard numbers do not move, SSE check fails). The
hub feed: `curl -N https://llm.meshkore.com/pool/v1/events` must print a
`stats` frame every 2 s. None: check the hub is up (`fly status -a
meshkore-agents-host`); a hub restart fixes a dead feed.

**Download link fails.** The `/download/<os>` redirect points at R2
(`data.meshkore.com/downloads/node/…`). A 404 there means the release
upload is missing: W1 §2b.

**Source guide wrong** (pool-check: commit ≠ latest, or "names no release
commit"). `server/pool-hub/site/docs/join.md` §1–2 must name the llama.cpp
build and the commit of the **published** version; the live page changes
only with a hub deploy (W1 §3).

## 6. Releases in flight

Read `.meshkore/context/live-state.md` ("Pushed but not deployed",
"pending"). Say in the summary what is built but not published (for
example node 0.1.40 with llama.cpp b12977) and what the hub runs that is
not yet on `origin/main`, or the reverse.

## 7. Install instructions (people joining)

- App: the Join page (`/contribute`) step 3 boxes → `/download/{macos,windows,linux}`.
- One command: `curl -fsSL https://llm.meshkore.com/install.sh | sh`
  (macOS, Linux), `irm https://llm.meshkore.com/install.ps1 | iex` (Windows).
- Source: `docs/join.md` "Command line" (llama.cpp build + node commit of
  the published version, `cargo build --release -p hyverk-node`, run with
  `--lend`).

Any of these changed in a release: W1 §2d. Check by following it on a
clean machine when a release changes them (W1 §4a).

## 8. Report to the operator

Spanish, a few lines: pool state and model, which of **our** machines are
lending / online / offline (by label), guests seen, Try it result and
speed, versions (all on latest or who is behind), what you fixed, what
needs the operator (a machine to wake, lending to turn on, a deploy to
approve). Then a diary entry in the meshkore project (`meshkore.py log`).

> Archived 2026-11-27: the 2026-11-25 audit at `ef6f125`. Its findings were fixed in 0.1.19-0.1.20 (see `2026-11-25-coder-handover.md` here) and the follow-ups live in tasks (POOL15, POOL23, POOL48).

# Code audit — meshkore-llm — 2026-11-25

Anchor: initiative `pool-in-production` (POOL29–34) and the `open-llm-pool`
objective. Scope: `client/node/src/pool/*`, `server/pool-hub/src/*`,
`shared/pool/src/*` at commit `ef6f125`. Read-only audit.

**Status column**

- **Proven**: confirmed by a test written for the audit. The three tests are
  in `2026-11-25-code-audit-proofs.patch` (next to this file; `git apply`,
  then `cargo test audit_ -- --nocapture`). They are not in the tree.
- **Read**: follows directly from the cited code.
- **Plausible**: depends on something not checkable from the code (Fly's
  proxy, llama.cpp b12606, the network). Each says what to measure.

Baseline: `cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node`
green before and after. Effort: **S** = hours, **M** = 1–3 days, **L** = a
week or more.

---

## Status after the fixes (branch `claude/code-audit-33e44b`)

One commit per finding, each with a test that fails without the fix.

| Id | Status | What remains |
|----|--------|--------------|
| SEC-1 | On `main` | Trusted-node list. |
| INT-1 | Fixed | Nodes older than the fix do not mark the 502 as retryable. |
| INT-3 | Fixed | No signal for heads without measured links (one machine, LAN mode). Nobody is penalised: the cluster re-forms. |
| INT-4 | Fixed for `stream` | Without `stream` it stays silent until the answer. |
| ESC-1 | Fixed | The "GPU first" search still walks a prefix when many machines lend more RAM than GPU. |
| PERF-3 | Fixed | — |
| PERF-1 | Fixed at load time | A stream that already fell back to the hub does not return to direct until the cluster re-forms. |
| INT-2 | Phases 1, 2, 4 | Phase 3: hub adopts live clusters after a restart (done later). `HYVERK_API_KEYS_FILE` must be enabled in `fly.toml`. |
| ESC-3 | Fixed | A single cluster under constant load never upgrades (no deadline, by design). |
| PERF-2, ESC-2, ESC-4…8, INT-5, INT-6, SEC-2…5 | Untouched here | Fixed in the follow-up (`2026-11-25-coder-handover.md`). |

The proof patches apply to `ef6f125` only.

---

## Summary: the 10 that matter

| # | Id | Sev. | Status | What |
|---|----|------|--------|------|
| 1 | SEC-1 | Critical | Proven | Anyone can join with a fresh key and a made-up budget, become head and receive front-door requests in clear. |
| 2 | INT-1 | High | Proven | The head cuts every non-`stream` answer at 300 s; the hub retries 3 times and returns 502 after ~15 min of pool time. |
| 3 | INT-2 | High | Read | A hub restart/deploy drops everything: queue, in-flight requests, all clusters reload (generations restart at 1). |
| 4 | PERF-1 | High | Read | An RPC connection that falls back to the hub link stays there for the cluster's life: 2 trips to Fly per token, never back to direct. |
| 5 | ESC-1 | High | Proven | `reconcile` is O(n²) under the global mutex and runs on every engine message, including download progress (1/s per node). |
| 6 | INT-3 | High | Read | A hung head keeps "serving": each request holds its slot 20 min × 3 attempts; no health probe for serving clusters. |
| 7 | ESC-2 | High | Read | Placement only looks at memory, not speed or link: "every machine adds speed or stays out" is not in the code. |
| 8 | ESC-3 | Medium | Read | A model upgrade or re-pack releases all clusters at once without draining. |
| 9 | INT-4 | Medium | Plausible | No bytes to the client while queued or generating without `stream`: an idle-timeout proxy (Fly, ~60 s) cuts it. |
| 10 | PERF-2 | Medium | Plausible | llama.cpp arguments never A/B measured: KV `q8_0`, prompt cache in RAM, `nice 10`. |

---

## 1. Performance

### PERF-1 · Falling back to the hub link is permanent — High · Read · M

`client/node/src/pool/link.rs:291-312`, `p2p.rs:139-178`. The `Forwarder`
picks the path per llama-server TCP connection: it tries `p2p.carry` (8 s
`CONNECT_TIMEOUT`) and on failure uses the hub link. llama.cpp opens its RPC
connections once, at model load, and keeps them. If the direct path is not
ready at that instant (relay still connecting, NAT not punched), the whole
cluster runs WebSocket → Fly → WebSocket for every token until something
else re-forms it. Visible as `link.path: hub` with high `ms_per_wait`.

Fix: for RPC, do not fall back on the first failure; retry iroh with backoff
(our relay path is QUIC and migrates to direct by itself; the hub link does
not). If the hub link is used, report it in `HeadStats` and let the hub
re-form the cluster when the peer gets a direct path and the cluster is idle.

### PERF-2 · llama.cpp arguments without A/B — Medium · Plausible · S

`client/node/src/pool/engine.rs:143-206`. Measure each, one at a time, same
prompt, on the real machines (`predicted_per_second` and `ms_per_wait`
before/after; change nothing without the measurement):

1. `-ctk q8_0 -ctv q8_0`: saves memory but adds per-token work; on some
   backends slower than `f16`.
2. Server prompt cache in host RAM (recent `llama-server` default, several
   GiB): memory outside the budget, and saving a slot state pulls KV back
   from RPC devices. Check `engine-head.log`; limit or disable.
3. `nice 10` on engines: protects the owner but the sampling/RPC thread
   competes at a disadvantage.
4. No `-t`/`-tb` on the head; a CPU-share worker uses half the cores with no
   P-core awareness.
5. `-c context*parallel` with `-np 2`: 65 536 tokens of KV always reserved;
   check it fits with `overhead_pct = 15` without swapping on 48 GB Macs.

### PERF-3 · Worker → head copies in 8 KiB chunks — Medium/Low · Read · S

`link.rs:154-159` (`splice_seeding`), `p2p.rs:268-272` (`serve_stream`). The
head side uses `copy_noting` with 256 KiB; the worker side uses
`tokio::io::copy` (8 KiB). Over the hub link each chunk is a WebSocket frame;
during prompt evaluation (multi-MiB tensors) that is thousands of frames per
batch. Fix: `copy_noting` or `copy_buf` with a 256 KiB `BufReader`.

### PERF-4 · Copy and mask per write on the hub link — Low · Read · S

`link.rs:80-85`, `demo.rs:214-218`: `poll_write` does `buf[..n].to_vec()`,
then tungstenite masks it. Two passes per byte; matters only for unseeded
weight transfer over the hub path.

### PERF-5 · What is fine on the hot path

`TCP_NODELAY` on all four hops; the hub relay forwards `Bytes` without
copying, one task per direction; `relay_bytes` is atomic and the global
mutex is not taken per frame; `LinkMeter` takes an uncontended mutex per
chunk; `wait_turn` creates its `Notify` before checking (the 500 ms tick is
only a safety net).

---

## 2. Scalability

### ESC-1 · Quadratic `reconcile` on every event — High · Proven · M

`hub.rs:600-640` (the `Engine` branch always reconciles), `hub.rs:1083-1132`,
`placement.rs:245-380`. `still_feasible` scans all candidates per member of
every plan; `pack` does `free.remove(0)` and re-sums `free` per copy. One
`reconcile`, release build:

| nodes | clusters | time |
|------:|---------:|-----:|
| 500 | 250 | 0.3 ms |
| 1 000 | 500 | 1.4 ms |
| 2 000 | 1 000 | 5.0 ms |
| 4 000 | 2 000 | 17.6 ms |

All under the global `Mutex<Inner>` that `route`, `open_link`,
`reserve_front_slot` and `stats` also need. A downloading node sends
`Downloading` once a second; 40 downloading nodes at 5 000 nodes exceed a
second of CPU per second.

Fix, by value per effort: (1) reconcile only on placement-relevant engine
changes (failure, stop, restart); `Downloading`/`Starting` only update
`states` (S). (2) `still_feasible` with a `HashMap`, `pack` with indices:
O(n log n) (S). (3) Replan only the affected cluster (M).

### ESC-2 · Placement only sees memory — High · Read · L

`placement.rs:27-37` (`Candidate`), `:175-207` (`plan_for`), `:316-369`
(`pack`). A candidate is `(id, budget, accel, cached_models)`: no GPU speed,
latency or direct-path info. Consequences:

- The rule "every machine adds speed or stays out" is not enforced: `pack`
  adds the smallest machine that covers the gap, whatever its link; with
  `min_members = 2` it deliberately adds the smallest machine to a cluster
  that already fits.
- The target is "strongest model that fits once" on the 8 largest, then as
  many copies as fit: many small machines give 6–8-member copies at 1–2 tok/s.
- Leftover machines wait to form another copy of the same model, never a
  smaller model they could serve.
- No demand signal: copies are made with an empty queue and not with a full one.

Fix: add `LinkStats` (path, `rtt_ms`, `ms_per_wait`) and a tok/s estimate to
`Candidate`; reject a member that lowers the estimate; choose "bigger model"
vs "more copies" from the `front.rs` queue length. This is POOL21.

### ESC-3 · Re-pack and model upgrade cut everything — Medium · Read · M

`placement.rs:286-306`, `hub.rs:1108-1122`, `hub.rs:1286-1294` (`release`).
After 10 min of stability, a re-pack that yields one more copy returns
`keep: vec![]`: all clusters are released at once and `release` does not wait
for in-flight requests. Fix: a "draining" state (not `routable`, released
when `front_active` and API links reach 0 or a deadline passes) and re-form
one at a time.

### ESC-4 · Upgrades never happen with node churn — Medium · Read · S

`hub.rs:557`, `hub.rs:1104`: `pool_changed_at` resets on every `admit`, even
for non-lending or already-present nodes, so `upgrade_allowed` is never met
with dozens of nodes. Fix: reset only when the set of eligible candidates
changes.

### ESC-5 · `stats()` every 2 s, O(nodes × clusters), publishes everything — Medium · Read · S

`hub.rs:953-1068`, `lib.rs:29,55-57`: per node, all clusters and members are
scanned under the global mutex; the JSON carries every node (~1.5 MB per 2 s
per `/pool/v1/events` viewer at 5 000 nodes); the published name defaults to
the machine's hostname (`cli.rs:141`). Fix: node→cluster index, cap on nodes
in the public feed (aggregates + first N), alias instead of hostname.

### ESC-6 · Front-door queue: one line, no per-key fairness — Medium · Read · M

`front.rs:42-44,93-125,174-210`.
- Global `MAX_QUEUE = 64`, no per-holder limit: one key can fill it.
- `front_active` does not count member API links (`open_link`) or the demo
  (`open_demo_link`): with `parallel = 2`, a third request waits inside
  llama-server outside FIFO order.
- `route()` balances on stats up to 5 s old: everyone asking in that window
  goes to the same cluster.
- While clusters of two models coexist, one key gets answers from different
  models depending on load.

Fix: one slot counter per cluster shared by front door, members and demo;
per-key concurrency and queue caps; round-robin across keys.

### ESC-7 · Limits — Low/Medium · Read · S

- `max_nodes = 5000` vs a shared 2 vCPU / 1 GB VM that also relays RPC and
  terminates the front door; with ESC-1 the real limit is far lower.
- `max_nodes_per_ip = 8` blocks an office behind one NAT; over IPv6 it limits
  nothing (group by /64).
- Unbounded per-node channels (`api.rs:271`) and `replay` map between ticks
  (`hub.rs:1072-1081`): `authenticate` does not require a registered signer,
  so any key pair can fill it for 240 s.
- `relay_allowed` scans all nodes per relay connection (`hub.rs:881`).

### ESC-8 · One hub, one process — High (future) · Read · L

`lib.rs:5`: in-memory state, exactly one instance; planner, relay, front
door, queue and web share process, CPU and mutex. Path: split the stateless
relay from the planner and give the planner minimal persistent state.

---

## 3. Integrity and security

### SEC-1 · An outsider becomes head and receives requests — Critical · Proven · M

`hub.rs:487-560` (`admit`), `:1214-1234` (`validate_hello`),
`placement.rs:181-182,316-369`. `admit` checks protocol, hello signature and
lengths only; nothing checks `budget_bytes` or `cached_models`. Placement
sorts by budget and prefers as head whoever claims the model on disk.

Test `audit_outsider_with_fake_budget_becomes_front_door_head` (production
config: min 2 members, fixed model; two honest nodes serving, one small
spare): a node with a fresh key, 1 000 GiB declared and the model "on disk"
immediately forms a second cluster as head with the spare as worker, and
`reserve_front_slot` routes 2 of 4 concurrent requests to it. It can read
prompts/answers in clear (`head.rs:167-178`), return anything, or never
start and keep the spare in `Forming` 15 min (`stall_timeout`) in a loop; on
a stable pool it also triggers the ESC-3 re-pack.

Fix: a trusted `node_id` list on the hub (file like `api-keys.txt`); only
trusted nodes may be head, and only clusters made of them are eligible in
`reserve_front_slot`. Others may still join as consumers.

### INT-1 · Non-`stream` answers over 5 min never arrive — High · Proven · S

`head.rs:64-77` (`read_timeout(300 s)`), `front.rs:192-209,237-239`.
reqwest's read timeout also covers the wait for the response head (test
`audit_read_timeout_cuts_slow_non_streamed_answers`). A non-stream request
returns nothing until done; at 9 tok/s, 300 s ≈ 2 700 tokens, cap 16 384.
Chain: head 502 `engine: …` → hub treats it as a cluster failure →
`rejoin_first` → same cluster → three 5-min attempts → 502 after ~15 min on
a healthy cluster.

Fix: no read timeout until the response head when the body does not ask for
`stream` (or stream internally and reassemble); in the hub, do not retry a
5xx that carries a body from the head's gate.

### INT-2 · A hub restart drops everything — High · Read · M/L

`hub.rs:452-474` (`next_generation: 1`), `session.rs:275-291`, `fly.toml`
(`kill_timeout = 10s`), `main.rs:49-55`. Lost on deploy/crash: the queue,
in-flight requests (graceful shutdown waits on WebSockets that never end;
Fly kills at 10 s), clusters, penalties (`benched_until`), replay cache,
counters. Reconnecting nodes get a different generation and restart the
engine (kept only if the assignment is identical): a full model reload on
every machine. Rotating a key needs a deploy (`include_str!`). Generations
restarting at 1 make a reused number mean something else, a weak basis for
`on_link`, which compares only the generation.

Fix in phases: (1) keys read from a file/secret at runtime (S); (2)
non-repeating generations seeded with start time (S); (3) the node reports
its running assignment in `Hello` and the hub adopts live clusters (M); (4)
graceful shutdown: stop accepting, wait for `front_active == 0` with a
deadline, raise `kill_timeout` (S).

### INT-3 · A hung head keeps "serving" — High · Read · M

`hub.rs:675-691` watches only non-serving clusters; `front.rs:46-49`. Once
serving, a cluster drops only if a member loses its session or reports
failure. A blocked head engine (typically a worker vanished without closing
TCP and llama.cpp RPC has no timeout) still pings. Each request holds a slot
for `FIRST_BYTE_TIMEOUT` = 20 min, fails, rejoins the front: up to 60 min
per request, uncounted by `MAX_WAIT`; the whole queue stalls.

Fix: add "tokens generated since last report while requests are active" to
the 5 s `HeadStats`; penalise a cluster with N reports of active requests and
zero tokens. Add a total per-request cap in `front.rs`.

### INT-4 · Silence toward the client while waiting — Medium · Plausible · S

`front.rs:192-235`: no byte is written while queued (up to 15 min) or while
a non-stream answer generates; proxies cut idle connections (Fly ~1 min).
Check: non-stream `curl` with `max_tokens` ≥ 1 000 against
`llm.meshkore.com`. Fix: with `stream`, send headers and SSE comments while
queued (after that, only the error event can signal failure, not a 503);
without `stream`, document the limit or send an early header with
whitespace.

### INT-5 · Gaps in "an accepted request is always answered" — Medium · Read · S

`front.rs`:
- `:192-207`: the three attempts do not back off; a deterministic 5xx or a
  head not accepting the link (10 s) burns them and the client gets a
  generic 502 without the real error.
- `:253-263`: a non-stream response broken mid-way ends cleanly with 200 —
  truncated JSON, no error. Must abort (`Err` in the stream).
- `:178`, `api.rs:61`: `MAX_BODY` 8 MiB is unreachable; axum's `Bytes`
  extractor cuts at 2 MiB with plain text, not OpenAI error format. Missing
  `DefaultBodyLimit`. Auth happens after reading the body.
- `forward` sends the offer before registering the stream (`front.rs:215-216`,
  `api.rs:225-236`, `demo.rs:100-107`); register first.

### INT-6 · Node and hub detect a cut differently — Medium · Read · S

- `session.rs:208-212`: the node pings but ignores pongs; on a silent cut
  (wifi, sleep, NAT) it waits for TCP to give up, while the hub marks it away
  at 30 s and drops it at ~105 s. Fix: end the session with no pong in 25 s.
- `session.rs:313-333`: the timer that stops a kept engine has no epoch; an
  old timer can stop the engine early after a second cut.
- `hub.rs:562-575`, `:1084-1089`: an away node is still a candidate; a new
  plan can include it and stay `Forming` until the tick drops it.
- `api.rs:300-302`: `on_message` does not check the session; a replaced
  session can still report for the node.

### SEC-2 · Front-door keys — Medium · Read · S

`front.rs:52-78`, `api-keys.txt`. Good: only hashes in the repo,
constant-time compare, logs carry holder/generation/timings, never prompt or
answer. To improve: unsalted SHA-256 in a repo is safe only for random keys
of ≥128 bits; rotation needs a deploy (INT-2); no per-key quota (ESC-6); the
body is forwarded as-is (head only caps `max_tokens`), so llama-server
fields (`id_slot`, `n_probs`, `cache_prompt`…) pass. Use an allow-list of
fields.

### SEC-3 · Model and engine verification — Medium/Low · Read · S–M

Good: size and SHA-256 from the compiled catalog before any use, including
Ollama blobs and resumed parts; the node rejects models not in its own
catalog, so the hub cannot inject URLs; source order forced to our mirror.
Gaps: a verified file is trusted again on path+size+`mtime` (later disk
corruption undetected); the seeded tensor index uses the same key and the
head's 64-bit FNV-1a name, worker bytes never re-checked (re-verify SHA-256
every N days); engines are looked up in package dirs then `PATH` without a
hash (POOL33: drop `PATH` in packaged builds); engine logs never rotate.

### SEC-4 · Direct links — Low · Read · S

- `p2p.rs:231-249`: the worker gate is copied at accept; QUIC connections
  already open keep reaching `ggml-rpc-server` with the old gate after a
  generation/head change. Fix: close connections in `set_gate`, re-read the
  gate per stream.
- `session.rs:512`, `hub.rs:1228-1232`: in `direct` mode the unauthenticated
  RPC server listens on the LAN, and the `host:port` passed to the head comes
  unvalidated from the worker hello. Require a private IP.
- `link.rs:289`: local `Forwarder` and engine ports accept any local process.

### SEC-5 · Request signing — Low · Read · S

`shared/pool/src/identity.rs`: sound in essence (hello over the hub nonce;
requests over method, path+query, time, nonce and body hash; 120 s window;
replay cache). Minor: `verify` instead of `verify_strict`; the signature does
not bind the hub host; the hello signs only the nonce, not its content
(budget, address), which relies on TLS; `/pool/v1/relay-access` answers
unauthenticated whether an endpoint id is in the pool.

### Races in `FrontSlot` / `front_active` / `reconcile`

No serious finding. `reserve_front_slot` filters and counts under one lock;
`FrontSlot::drop` decrements and wakes; `front_active` keeps a released
generation's entry while it has requests; generations do not repeat within
one hub life; a client hang-up during `forward` releases slot, link and
connection with the future. Two simultaneous failures can rejoin in reverse
order (cosmetic). The only real mismatch is ESC-6.

---

## Proposed order

1. SEC-1, before issuing more keys.
2. INT-1 and the 5xx part of INT-5.
3. ESC-1 step 1.
4. INT-3 and INT-6 (POOL30 availability).
5. INT-2 phases 1, 2, 4; then 3.
6. PERF-1 and the PERF-2 measurements.
7. ESC-2 / ESC-3 / ESC-6 before opening the pool to more machines.

## Out of scope

- `.meshkore/docs/INDEX.md` does not link `audits/` yet.
- The `session.rs:15-16` header ("when the session drops, the engine stops")
  no longer matches the code (POOL27).
- Not audited: `server/coordinator`, `client/tray`, `client/desktop`,
  packaging scripts.

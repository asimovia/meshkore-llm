---
id: POOL75
title: "Coordinated, version-aware rollout: the hub gives every update its turn and keeps a copy serving"
status: backlog
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-02
updated: 2026-12-02
tags: [updates, rollout, availability, planner, design]
depends_on: [POOL59, POOL69, POOL71, POOL72, POOL73]
blocks: []
---

## Why

Version changes ship with a migration (`context/constraints.md`).

- A node keeps serving with the old setup while it prepares the new one.
  It switches only when the new one is ready.
- When a node lacks the room for both, it updates on its own: one machine
  at a time, in an order the hub picks so that a copy keeps serving.
- The hub coordinates every update, also when the owner presses "Check
  for updates" and for automatic updates.
- Nodes that are 1–3 versions behind either join a compatible copy, are
  told to update, or stay apart.
- Availability comes before everything else.
- This ships in 0.1.38 at the latest.

This note is design only. The llm session implements it.

## Design

A reference simulation (Python, kept outside the repo) runs every scenario
in §6 against a negative control. All checks pass.

### 0. Two findings that shape the rest

1. **Only a node update that keeps the same engine can be hitless.**
   - A copy is a ggml-rpc session. If any member's engine process stops,
     the whole copy stops.
   - So an update that changes the engine pin, or the ggml-rpc protocol,
     costs a reload of every copy it touches.
   - Updating "one machine at a time" makes this worse: n members cost n
     reloads. Updating the whole copy together costs one.
   - The node binary is a different matter. It can be updated with no
     gap, if the new node adopts the engine processes the old one leaves
     running ("engine handover", §4).
   - 0.1.37 does not hand over. So the 0.1.37 → 0.1.38 release itself
     still costs one reload per copy.
2. **On today's pool, an engine change cannot keep a copy serving.**
   - Live budgets are 35 + 35 + 11 + 6.7 = 88.4 GiB. The 125B uses 60 of
     it, which leaves 28.4. The 35B fallback (33.7) does not fit there, so
     no "bridge" copy can serve while the 125B reloads.
   - With the worker PC's RAM counted (POOL28, +16 GB) there are 44.4 GiB free,
     and the 35B can bridge on that free memory. The simulation shows no
     gap in that case.
   - Without POOL28 or one more machine, every engine release needs one of
     two things: a bounded gap (one reload, about 3–5 min with cached
     files) that the operator approves per release, or waiting for
     capacity.
   - Turning POOL28 on is therefore part of the "no gap" promise. It is
     not optional.

### 1. Model

**Versions.** Each release `v` declares a feature vector in the signed
manifest. The node also reports it in `Hello`, so the hub reads features
and never infers them from version numbers:

| Feature | Meaning | Values today |
|---|---|---|
| `proto` | hub ↔ node control protocol | 2 |
| `orders` | the node checks hub order signatures | ≥ 0.1.37 |
| `rpc` | ggml-rpc family of the engine pin (patched or stock, llama.cpp build) | one family per engine pin |
| `head_share_only` | can head holding only its share plus the head piece (patched engine, POOL71 phase 2) | ≥ 0.1.37 on macOS |
| `shards` | on-disk model layout: `full` GGUF, or `tensors` (sparse file plus signed index, POOL71) | `full` ≤ 0.1.36 |
| `handover` | a node restart keeps its engines running | from 0.1.38 (to build) |
| `disk_cap` | honours the cap and reserve and never deletes before its copy serves (POOL69) | ≥ 0.1.37 |

Each release `v` also carries a `migration` entry: `min_from` (the oldest
version that may jump straight to `v`), the idempotent data steps (for
example: write the shard index, convert to sparse), `prep_disk` (the bytes
needed to prepare beside the running setup), and `gap_ok` (whether the
operator accepts one bounded reload per copy).

**Nodes** `i`. Each has:
- version `v_i` and features `f(v_i)`;
- lent memory `m_i`;
- free disk under its cap, `d_i`;
- the models on its disk, `C_i`;
- a `protected` flag, set by a hub env list and never in the repo.

Each node is in one state:

```
RUN(v) ── check ──► PREPARE(v→w) ── ready ──► WAIT_TURN(w) ── lease ──► SWITCH ──► RUN(w)
   │                    │ disk short                                       │ fails ×3
   │                    └──────────────────────► WAIT_TURN(w, cold) ──► DOWN ─┘──► ROLLBACK(good)
   └── stale (k ≤ 3 behind, or a proto the hub only half speaks) ──► UPDATE_ONLY
```

- **PREPARE** never touches memory or the engine. It downloads the binary,
  the engine and the new-format files, and runs the data steps on copies.
  It needs `d_i ≥ prep_disk`; otherwise the node goes **cold**.
  - Its state is not saved; it is recomputed from disk at start-up:
    - a staged `versions/<w>/` whose `SHA256SUMS` checks out;
    - the engine pins present;
    - one marker per data step, written by an atomic rename after the
      step's output is verified, holding a hash of its inputs.
  - Partial downloads resume from `.part` files.
  - The node reports `prepared: w` in `Hello`. Disk is the only truth, so
    a crash or a restart cannot leave a PREPARE state that lies.
- **SWITCH** has two cases:
  - With handover and the same `rpc`: the node restarts and its engines
    keep running (no gap).
  - Otherwise the node takes part in a **copy switch** (§2).

**Lease** = `(node, w, procedure, deadline, hub signature)`.
- The procedure is one of `handover`, `copy_switch(gen)` or `cold`.
- The lease is an ordinary signed order (POOL73), with node, session,
  counter and expiry.
- The node keeps it on disk and reports it in `Hello`. A hub that
  restarts learns the lease back and never grants a second one.
- On expiry, the hub treats the node as departed (a POOL59 repair).

**Copies.** These are POOL59/72 copies with two new rules:
- every member of a copy runs the same `rpc` family;
- the head's features match the files it holds: a head without
  `head_share_only` must hold the `full` GGUF.

### 2. The procedure the hub picks, per release and per copy

```
on release w (hub knows w from the manifest; hub is deployed first):
  every node: PREPARE in parallel (no turn needed; it changes nothing that serves)
  loop, one disruptive turn at a time per trust group:
    v = next node by turn_key among WAIT_TURN
    if v is in no serving copy:                    grant (handover | restart | cold)
    elif f(v).handover and rpc(v) == rpc(w):       grant handover   (no gap)
    else let G = v's copy; wait until every member of G is prepared, then
      if another copy serves without G's members:  copy_switch(G)
      elif a bridge fits (fallback model on disk, on free memory of nodes that hand over,
           or of nodes outside G):                 start bridge; when it serves, copy_switch(G);
                                                   release bridge only once G serves (make before break)
      elif manifest(w).gap_ok:                     copy_switch(G) at a quiet minute (no request in flight)
      else:                                        hold; report "waiting for capacity or approval"

turn_key(v) = (protected, in a serving copy, is head, warm rep missing, first ask time, id)
```

`copy_switch(G)` means: all members restart into `w` together. The hub
then reforms `G` as the same plan with cached files and the new family.
That is one reload, not one per member.

**Cold nodes** (no disk to prepare) also go one at a time:
- they go first when they are outside every copy;
- as members, only through a POOL59 repair: a warm rep exists, or another
  copy serves.

### 3. Mixed versions: what the hub does with a node k versions behind

| The node's case | Decision |
|---|---|
| `proto` not spoken by the hub at all (more than 3 behind, or a future node) | Refused, as today. The installer path updates it. |
| `proto` the hub half speaks (k ≤ 3 behind) | Admitted as **UPDATE_ONLY**: no placement, no relay; it gets a lease at once, because it serves nothing. |
| Proto current, `rpc` equals a serving copy's, and that copy needs it (repair or reserve) | It joins, but only as a worker, or as head if its features fit its files. Its update comes later, through the normal order. |
| Proto current, `rpc` differs from every copy | Apart. It updates at once (it is outside every copy), then joins. |
| Proto current, the node holds the only cached copy of something a plan needs | It joins as a holder; its update waits until another node has staged those files. |

**Rules for a copy of mixed versions**
- One `rpc` family per copy: there are no mixed engines.
- Versions may differ within it, as long as each member's features
  satisfy its role.
- The planner prefers copies of a single version (a tie-break), so that
  the next copy switch touches fewer copies.
- The hub speaks `proto` N and N−1. That is enough for k ≤ 3 when
  `proto` bumps at most once per 3 releases. `min_from` in the manifest
  enforces it.

**Jumps of 2–3 versions.**
- The node installs the latest binary directly; binaries are
  self-contained.
- It then runs the data steps of every release between `v` and `w` in
  order. Each step is idempotent and checks whether it has already run.
- Below `min_from`, the node does a clean reinstall of its derived state:
  index and sparse files. Model files are never dropped before the
  replacement serves (POOL69).

### 4. Invariants and why they hold

| # | Invariant | How it is enforced |
|---|---|---|
| I1 | At every transition at least one copy serves, except at a cold start or in an approved, bounded gap (one reload, `gap_ok`). | The hub grants a disruptive lease only when `Safe(v)` holds: after the step, some copy still serves from files on disk (another copy, a bridge, or a handover). Each granted step keeps I1 and no other step happens, so I1 holds by induction over the transitions. |
| I2 | At most one machine down for an update at a time, per trust group. | One outstanding disruptive lease. A lease is learned back from `Hello` after a hub restart. |
| I3 | No node restarts for an update without a lease. That includes the app's "Check for updates" and its auto-update. | Today the app restarts anyway after a jittered wait when it gets no turn. That fallback is removed: the update stays downloaded and the menu says "waiting for its turn". The only exception is a hub unreachable for more than 24 h, because then nothing serves and there is nothing to protect. |
| I4 | The fallback model (35B) stays complete on disk on at least 2 trusted machines whose memory holds it. No migration step deletes model files before their replacement serves. The disk cap holds at every step. | PREPARE checks `d_i ≥ prep_disk` or goes cold. Data steps write beside the old files, then rename. Eviction runs only on `RUN` after the copy serves (POOL69). The simulation flags any state that breaks it. |
| I5 | The protected machine lends at most 50 %, is never a canary, never goes first, and never goes cold while it holds the only copy of a model. | `turn_key` puts it last. `HYVERK_UPDATE_ONLY` refuses a list that names it. The node caps it locally (≤ 50 %), and the hub's limit is the same. |
| I6 | No swap. | PREPARE uses disk and network only. A node never runs two engine sets on more memory than it lends; a bridge uses only memory the main copy leaves free. |
| I7 | Every copy is compatible (one `rpc` family; the head's features match its files). | Checked in the planner (POOL59) before any plan is sent. A plan that breaks it is a bug, with a test of its own. |
| I8 | No downgrade, except the launcher's return to `good`. | `release::is_newer`; installers refuse downgrades (POOL70). |

**Liveness**
- **L1, every node reaches `w`:**
  - Outside nodes and handover nodes always reach it.
  - Members of an engine-changing release reach it if a bridge or another
    copy appears, or if `gap_ok` is set.
  - If neither happens within `D` (default 24 h), the hub reports it as
    the one decision left to the operator. It never resolves it alone.
- **L2, no starvation:** among ready nodes, the order is first ask time,
  after the safety keys.
- **L3, failure ends:**
  - A lease expires at its deadline.
  - A node that fails to start three times returns to `good`
    (launcher).
  - The hub then sees a departure and repairs it (POOL59). The next turn
    follows.

### 5. Today's pool, concretely (live budgets 35, 35, 11, 6.7)

| Release | What happens | Gap |
|---|---|---|
| 0.1.37 → 0.1.38 (adds handover; same engine) | The small Mac and the worker PC restart freely. The two Macs need a copy switch: no bridge fits, so **one reload with `gap_ok`**, or wait. | about one reload (~3–5 min), approved |
| Any later release with the same engine | Handover on every node, one at a time. | 0 |
| A later engine change, without POOL28 | Prepare everywhere, then one copy switch with `gap_ok`. | one reload |
| A later engine change, with POOL28 | The 35B bridges on the free memory, the 125B switches, then the bridge goes. | 0 |
| Today's behaviour, as the negative control | Machines restart when their own check fires, and the app goes without a turn. Copies form with mixed engines. | up to 48 min in the simulation; 2 machines down at once |

### 6. Scenarios for the property tests (each with a negative control)

The simulation runs S1–S8; for S5 and S7 it checks only the turn order.
S9–S12 belong in hub unit tests, because they are protocol paths rather
than timing.

1. **S1, same-engine release with handover.** Gap 0; all nodes updated.
   *Control:* 0.1.37 → 0.1.38, which has no handover, is held while
   `gap_ok` is false.
2. **S2, engine release with no spare memory.** It waits with gap 0; with
   `gap_ok`, one reload. *Control:* today's updates leave the copy down
   for up to 48 min.
3. **S3, engine release with POOL28.** The bridge gives gap 0 and every
   node is updated.
4. **S4, two owners press "Check for updates" at once.** At most one
   machine is down at a time. *Control:* today, two are.
5. **S5, protected machine.** It is last in the order and is never
   granted a canary turn. *Control:* a canary list naming it is refused.
6. **S6, deleted reserves** (regression: a 0.1.36 node deleted the
   125B when the 35B arrived). The fallback stays on disk throughout.
   *Control:* deleting it on the Macs is flagged.
7. **S7, a machine off for three versions.** It is admitted as
   UPDATE_ONLY and goes first, with its migrations applied in order.
   *Control:* rejecting it on `proto` (today) leaves it stranded.
8. **S8, a cold node** (no disk to prepare). It goes alone, while it is
   outside the copy, with gap 0.
9. **S9, a hub deploy in the middle of a rollout** (regression: a hub
   deploy reformed the copy).
   - The serving copy is adopted (POOL72).
   - The outstanding lease is learned back from `Hello`, and no second
     lease is granted before it ends or expires.
   - *Control:* a hub that keeps leases in memory grants two.
10. **S10, a head without its file** (regression).
    - A node without `head_share_only` and without the full GGUF is never
      head.
    - A copy mixing a stock-engine head with `tensors`-only workers keeps
      its head on the node with the file.
    - *Control:* the plan without the feature check picks it.
11. **S11, an update that crash-loops.** The node returns to `good`, the
    lease expires, a repair follows, and the next node gets its turn.
    The pool never holds two leases.
12. **S12, the hub older than its nodes.**
    - A node with `orders` refuses unsigned orders, so the release runbook
      deploys the hub (with its order key staged) before any node release.
    - The test: a hub without the key sends a lease and the node ignores
      it, staying in `WAIT_TURN`, never restarting.

### 7. Implementation plan (hub and node; for 0.1.38)

1. **Protocol.**
   - `Hello` gains `features` (§1 table) and `lease` (the signed lease it
     holds, if any).
   - `ToNode::UpdateLease` gains `procedure` (`handover | copy_switch |
     cold`), `target`, `deadline` and `gap_ok`. It stays a signed order.
   - The hub accepts `proto` N−1 in UPDATE_ONLY mode.
2. **Manifest.**
   - A `features` and `migration` block (`min_from`, `steps`,
     `prep_disk`, `gap_ok`), signed with the release key.
   - `release-node.sh` and W1 write it. W1 adds the question "does this
     release change the engine? if so, gap_ok?" to the written gate.
3. **Node.**
   - PREPARE as its own phase: binary, engine and data steps beside the
     running setup, with no memory used.
   - Engine handover: the node writes the pid, port and generation of
     each engine to its state file, and the new node adopts processes
     that are alive and on the same pin.
   - The app's update waits for the turn with no fallback restart (I3),
     and the menu shows "waiting for its turn".
4. **Hub lease controller.**
   - Replace `update_lease` (mate spacing) with the procedure of §2:
     `turn_key`, `Safe(v)`, one disruptive lease per trust group, and
     the bridge.
   - `copy_switch(G)`: release `G` and reform the same plan at once, on
     cached files, with the new family.
   - Persist nothing: leases come back from `Hello`.
5. **Planner (POOL59/72).**
   - The `rpc` family and head features as constraints.
   - A preference for copies of one version.
   - The bridge as a POOL59 small copy on free memory, preemptible.
6. **The protected list** (`HYVERK_POOL_PROTECTED`, hub env, id prefixes):
   last in the order, never canary, a ≤ 50 % cap mirrored in the node.
7. **Tests:**
   - S1–S12 as hub and node tests, each with its control.
   - W1's canary goes on a machine outside the copy (e.g. the worker PC),
     never on the protected one.
8. **Order of shipping:**
   - First the hub: features, leases from `Hello`, and the controller,
     which stays compatible with 0.1.37 nodes (no handover, so
     `copy_switch` with `gap_ok`).
   - Then 0.1.38 on the canary (outside the copy).
   - Then the rest under the hub's turns.
   - From 0.1.38 on, releases with the same engine are hitless.

## Phase 1 shipped in 0.1.38 (2026-12-02)

- **Hub controller:**
  - one disruptive turn per trust group;
  - order: outside the copy first, head last, the protected machine
    (`HYVERK_POOL_PROTECTED`) after everyone, never first and never
    canary;
  - the only serving copy waits, or switches together with
    `HYVERK_UPDATE_GAP_OK=1`;
  - a turn expires after 15 min;
  - holds are logged with their reason.
- **Turn persistence:** the node keeps its turn on disk and reports it in
  `Hello` (S9).
- **No restart without a turn:** the node and the app never restart for
  an update without one, "Check for updates" included (I3).
- **Both models ready by shares** on every member of each plan
  (POOL72), and the admin view shows them per node.
- **Tests:**
  - S2, S4, S5, S9, S11, S6/S10/S12 (earlier tests);
  - `a_switch_between_models_loads_only_from_disk`;
  - `autonomous_with_two_to_four_machines` (30 random sequences over
    2–4 machines, with memory changes).

Not in 0.1.38:
- **Engine handover (S1):** in 0.1.39.
- **The bridge** (form the 35B on machines outside the copy before using
  `gap_ok`):
  - With today's machines it cannot happen: the three Macs and the worker
    PC are all in the copy, and the small M5 with the worker PC lends about
    23 GB against the 35B's 40 GB.
  - It lands together with POOL28 (the worker PC's RAM) or a fourth large
    machine, as S3.
  - Until then `gap_ok` is announced to the operator before any use.
- **S7** (nodes three versions behind admitted as `UPDATE_ONLY`).

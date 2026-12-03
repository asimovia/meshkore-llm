---
id: POOL59
title: "Pool planner: biggest model first, warm reserves, preemptible small copies, changes only when worth it"
status: in_progress
priority: high
owner: llm
category: pool-hub
initiative: open-llm-pool
created: 2026-12-01
updated: 2026-12-01
tags: [pool, placement, hub, reliability, availability]
depends_on: [POOL53]
blocks: []
---

## Why

With 5, 8 or 10 machines the main aim is a very large model, even if it is
slow, because every word crosses every machine. Members also need answers
quickly when they need intelligence. Small machines should be ready before
they are needed. The pool must not rebuild itself on every connection or
disconnection. It should balance service against spare resources with a
mathematical rule, not by asking an LLM: a rule is deterministic, testable
and instant.

## Already in the hub

- Biggest model that fits first (catalog rank).
- Step-down when it no longer fits (`fallback_after`), and an upgrade only
  after the set of machines has been stable for `upgrade_after`.
- One copy changed at a time (`roll_out`).
- A second copy when the queue stays long (`Demand`).
- Slow or breaking machines left out (POOL56).
- The reason shown per machine (POOL57).

## The rule (one pass on each change; acts only as below)

Inputs: each machine's lent memory, memory speed, link (LAN, Wi-Fi or
relay) and record (strikes, uptime); the catalog (size, quality); the queue.

1. **Main copy.** The highest-quality model that fits the most capable
   machines.
   - From 4 machines up, it keeps the churn margin (POOL53): lent memory
     ≥ footprint / (1 − churn).
   - Members are chosen to make the slowest member as fast as possible,
     with as few hops as possible.
2. **Warm reserves.** For each member of each copy, the rule works out
   "if it leaves", which is either a reserve taking its place or the
   step-down plan. Reserves download beforehand the files those plans
   would need. A loss is then repaired in about a minute, not after a
   download.
3. **Small copies from what is left.** If the machines left over fit a
   catalog model on at least two machines, they run it. These copies are
   preemptible: when the main copy needs a reserve, it takes it from a
   small copy, which steps down or dissolves.
4. **When to change.**
   - A member lost: repair at once.
   - Otherwise only when a better plan wins by more than X% on the score,
     after the machines have been stable for T minutes, one copy at a time.
   - Score, compared in order: serving at all > quality of the main model
     > requests served per minute − reload cost.

## Phases

1. Warm reserves (step 2). This is the biggest availability gain for little
   change.
2. POOL53 churn margin, and a reserve that steps into a copy without a
   step-down.
3. Preemptible small copies (step 3), together with the score and the
   hysteresis of step 4.
4. Placement by speed (POOL21) for members of mixed speed.

## Done when

- Placement tests cover each phase, each with a negative control.
- Losing a member of a copy with warm reserves brings service back in under
  2 minutes, measured on our machines.
- The docs FAQ says what the rule does, in plain words.

## Design (math and algorithm, 2026-12-01)

Design only: the hub implementation, its tests and the deploy belong to the
pool session. A reference planner with the property tests below runs in
about 0.3 s in Python (kept outside the repo); every check passes, and each
check has a negative control that fails as it should.

### 1. Model

**Nodes** `i ∈ E`, the eligible set. A node is eligible when it is lending,
not benched or struck out (POOL56), and in the same trust group (SEC-1);
each trust group is planned apart. For each node:

| Symbol | Meaning | Source today |
|---|---|---|
| `m_i` | memory placement can use, after `FILL_PCT` | `Candidate.budget_bytes` |
| `a_i` | accelerator part of `m_i` | `accel_bytes` |
| `w_i` | wait per token as a worker (network both ways plus compute) | `LinkQuality.ms_per_wait`, else 15 ms |
| `B_i` | memory bandwidth, the bytes read per second while decoding | new (POOL21); constant per device class until measured |
| `λ_i` | departure rate, per hour | new (see §3) |
| `C_i` | models complete on disk | `cached_models` |

**Models** `j`: rank `r_j`, footprint `F_j` (`footprint_bytes`), head bytes
`H_j`, active fraction `α_j = params_active / params_total`, download size
`D_j`.

**Placement** `P`:
- a main copy `(j₀, S₀)`;
- a reserve set `R ⊆ E \ S₀`;
- a replacement map `rep: S₀ → E \ S₀ ∪ {⊥}`;
- small copies `(j_k, S_k)`;
- shares `x_ik`.

**Constraints**
1. The `S_k` are pairwise disjoint. `R` may overlap the small copies,
   because those copies are preemptible.
2. For each copy: `Σ_{i∈S_k} x_ik = F_{j_k}` and `x_ik ≤ m_i`, and the head
   satisfies `a_head ≥ H_j`. These are the existing `plan_for` rules,
   unchanged.
3. `2 ≤ |S_k| ≤ max_members`. A single machine never serves a copy; with
   fewer than 2 eligible nodes, the pool stands by.
4. **Margin.** With `|E| ≥ 4`, `P_fail(S₀ ∪ R) ≤ ε` if possible (see §3).
5. **Replacement.** `rep(i) = Q`, a set of one or more nodes outside `S₀`
   (one when possible), only if `S₀ \ {i} ∪ Q` satisfies constraint 2.

**Decode time of a copy** (single stream; every token crosses every member,
so the costs add up rather than take a max):

    t_tok(S) = HEAD_MS + Σ_{i∈S, i≠head} w_i + Σ_{i∈S} α_j · x_i / B_i
    tps(S)   = 1000 / t_tok(S)

The current `estimated_tps` is this formula with `B = ∞`. A useful
consequence for POOL21: for a fixed set `S`, minimising
`Σ α x_i / B_i` subject to `Σ x_i = F` and `x_i ≤ m_i` is a fractional
knapsack. The exact optimum fills the highest-bandwidth members first, up
to their memory, instead of splitting in proportion to memory. Proportional
shares are only optimal when every `B_i` is equal.

**Objective (lexicographic, compared in this order)**

    σ(P) = ( serving,  r_{j₀},  margin_kept,  tps(S₀),  Σ_k r_{j_k} )

The margin comes after the rank. This is deliberate, and it changes how
POOL53 is worded. Ordering margin before rank ("strict") is not monotone:
in the simulation, giving the same machines 50 % more memory, or halving
their churn, switches the margin on for a smaller model and drops the
main copy from 125B to 35B. This happened in 16 of 150 random pools; it
is the negative control. Rank-first also maximises the expected served
rank. Without a margin, a loss means a step-down for the restore time, so
the time-averaged rank is about `r_big − (r_big − r_small)·u`, where
`u = λ_copy · W` is small. With strict margin the copy pays
`r_big − r_small` all the time. Recommendation: rank-first, with the
margin kept whenever the biggest model allows it. Keep a
`HYVERK_POOL_MARGIN=strict` switch only if the operator wants POOL53
literally.

### 2. Algorithm

`plan(E, catalog, current) → P` is a pure function. `current` only breaks
ties, in favour of the incumbent ("stickiness").

```
plan(E, models, cur):
  if |E| < 2: return STANDBY
  margin_on = |E| ≥ 4
  for j in models by rank desc:                       # rank first
    for need_margin in ([true, false] if margin_on else [false]):
      for S in member_sets(E, j, cur.S):              # best first
        R = reserves(S, E \ S, j, cur.R) if need_margin else ∅
        if R ≠ FAIL: goto found
  return STANDBY
found:
  rep = { i: best_rep(i, S, E \ S, R, j, cur.rep) for i in S }
  small = pack_small(E \ S, models)                   # may use R
  stage = ⋃ { files(j) on rep(i) } ∪ { step-down files on S \ {i} : rep(i) = ⊥ }
  return (j, S, R, rep, small, stage)

member_sets(E, j, curS):   # feasible S, sorted by:
  (−tps(S), |S|, S ≠ curS, sorted ids)
  exact enumeration while Σ_{s ≤ max} C(|E|, s) ≤ 20 000 (|E| ≤ ~14);
  beyond that, the current pack() result plus a 1-swap local search on tps

reserves(S, pool, j, curR):
  order pool by (not in curR, j ∉ C_r, λ_r asc, m_r desc, id)
  R = add in that order until P_fail(S ∪ R) ≤ ε, else FAIL
  remove, last-added first, any r that is not needed to keep P_fail ≤ ε

best_rep(i, S, pool, R, j, curRep):
  among r in pool where S\{i}∪{r} fits j, order by
  (r ∉ R, m_r < x_i  /* drop-in first */, j ∉ C_r, λ_r, r ≠ curRep(i), −m_r, id)
  first one; if no single node fits, the smallest set of reserves
  (same order) whose addition fits; else ⊥
```

**Complexity**, with `n = |E|` and `M` models.
- `member_sets`: exact enumeration costs `O(M · Σ_{s≤8} C(n,s) · n)`. That
  is about 10⁵ operations at n = 14, so microseconds to milliseconds in
  Rust. The greedy path costs `O(M · n² )`.
- `reserves`: `O(n)` additions × `O(n²)` Poisson-binomial = `O(n³)`, with
  n ≤ 20.
- `rep`: `O(n²)`.
- The planner is instant for any pool we will see. Cap the enumeration
  and fall back to greedy beyond the cap, so that it stays instant at 100
  nodes.

**Controller.** This is the only state, and it is held in the hub. It
splits every change into three classes.

| Class | What | When |
|---|---|---|
| R: repair | A main-copy member is gone (past its grace) or infeasible | At once. Swap in `rep(i)`; if that node runs a small copy, that copy dissolves. If `rep(i) = ⊥`, or a second loss happens in the same window, step down to `plan(E, models, ∅)`. A small copy that loses a member dissolves. |
| D0: no restart | Reserves, `rep`, staging downloads, small copies on idle nodes | Every pass. They are sticky through tie-breaks. A small copy on an idle node waits a short join quiet period (about 2 min). |
| D1: restarts a serving copy | A new main model or member set, or a repack | Only when all four hold: `σ(target) ≻_X σ(current)`; the candidate set has been unchanged for `T`; no other D1 is in flight (one copy at a time); and the target's files are already staged (make before break). |

`≻_X` is lexicographic order, with one exception. The tps component
counts only when `tps_new > (1+X)·tps_cur`; within that band the two are
treated as equal and the comparison moves to the next component.
Suggested defaults: `X = 20 %`, and `T = upgrade_after` (10 min).

**Repair grace.** With a warm `rep(i)`, the repair can trigger after a short
grace (≈ 45 s; INT-6 nodes redial within 25 s), instead of the 10 min
`reconnect_grace`. A false alarm costs one reload of about a minute, and
the returning node becomes the reserve. Without a warm rep, keep the long
grace, because the repair then needs a download. This is the step that
actually delivers "service back in under 2 minutes".

**Why it cannot oscillate**
1. *Fixed inputs.*
   - `plan` is idempotent: `plan(I, plan(I, P)) = plan(I, P)`. Ties go to
     the incumbent, and nothing else depends on `current`.
   - Each D1 moves to that fixed point, so within one input epoch there
     are at most `#copies` D1 steps.
   - Even across epochs with identical inputs, every D1 raises `σ` by a
     discrete rank step, by a whole margin bit, or by a factor `1+X` in
     tps. `σ` takes values in a finite set, so no cycle `A → B → A` can
     exist: it would need `σ(B) ≻ σ(A) ≻ σ(B)`.
2. *Changing inputs.*
   - A D1 needs `T` of quiet first. Over any interval of length `t`,
     `#D1 ≤ #copies · (1 + t/T)`, whatever the input sequence.
   - A node that flaps faster than `T` produces no D1 at all.
3. *Repairs.*
   - A repair fires only on a member departure, so `#R ≤ #member
     departures`.
   - A departed member that comes back becomes a reserve, never a member
     again. Rejoining the copy is a D1, so it needs `T` of quiet.
   - So a flapping node costs at most one repair until the pool stays
     stable. Its `λ̂` also rises, which ranks it last as member and as rep.
   - Simulated over 4 h with one main-copy member flapping every 3 min:
     1 repair and 0 voluntary changes. The negative control (no
     hysteresis) makes 39 voluntary changes in the same run.

### 3. Churn margin (POOL53)

The margin must cover the losses that can happen before a consumed margin
is restored. Call that time the window `W`: the time to stage a new reserve
or for the node to come back. The default is `W = 1 h`, about a share
download over a home link.

**Inputs**
- Per node, `p_i = 1 − e^{−λ_i W}`.
- `X`, the number of nodes in `U = S₀ ∪ R` that leave within `W`. It
  follows a Poisson-binomial distribution; the exact distribution comes
  from an `O(|U|²)` DP.
- `k_wc(U)`, the largest `k` such that `Σ_U m − (sum of the k largest m)
  ≥ F` and `|U| − k ≥ 2`. These are the losses `U` survives whichever
  nodes go.

**Condition**

    P_fail(U) = P(X > k_wc(U)) ≤ ε          (ε default 1 %)

**Closed form for equal nodes.**
`k* = min{k : P(Bin(n,p) > k) ≤ ε}` and `c* = k*/n`. This is POOL53's
`lent ≥ F / (1 − c*)`. For small `p`, `k*` is the `(1−ε)` quantile of
`Poisson(nλW)`, which is approximately `nλW + z_{1−ε}·√(nλW)`.

`c*` with `ε = 1 %`:

| λW | n=4 | n=6 | n=8 | n=10 | n=16 | n=20 |
|---|---|---|---|---|---|---|
| 0.01 | 25 % | 17 % | 12 % | 10 % | 12 % | 10 % |
| 0.02 | 25 % | 17 % | 25 % | 20 % | 12 % | 10 % |
| 0.04 | 25 % | 33 % | 25 % | 20 % | 19 % | 15 % |
| 0.08 | 50 % | 33 % | 38 % | 30 % | 25 % | 25 % |

**Reading the 25 % figure.** At n = 10, `k* = 2` (20 %) holds up to
`λW ≈ 0.048`, and `k* = 3` (30 %) up to `λW ≈ 0.097`. With `W = 1 h`,
25 % therefore corresponds to about one departure per machine per
10–20 h. That is a sensible prior for home machines today.

The fraction falls as the pool grows (law of large numbers). A fixed 25 %
over-provisions at 20+ nodes and under-provisions at 4–6. Use the
formula, not the constant. Keep `HYVERK_POOL_CHURN_PCT` only as an
override.

**Estimating λ_i** (deterministic: a function of the session history the
hub already keeps):

    λ̂_i = (a + d_i) / (b + T_i)      a = 1, b = 24 h   (prior: 1 departure per day)

- `d_i` counts departures: sessions that ended and did not return within
  the grace. Announced updates or restarts do not count.
- `T_i` is hours online.
- Both are decayed with a half-life of 7 days.
- A new node starts at the prior; a node that is always on tends to `d/T`.

**Today's pool**, using the hub's live budgets: 35, 35, 11 and 6.7 GiB.
The worker PC counts its VRAM only, because RAM is not counted until every node can
use it (POOL28).
- 125B (60 GB) runs on the two big Macs.
- There is no warm reserve and no margin: if a Mac leaves, the other three
  hold 52.7 < 60. So `rep = ⊥` for both Macs, and the failover plan is the
  step-down. 35B-Q8 (43.5 GB) fits on the Mac that is left plus the small
  Mac and the worker PC, so its files are staged on those three.
- No small copy: the small Mac and the worker PC (17.7) do not hold 35B-Q6 (33.7).
  Both sit idle as step-down members.

**With RAM counted (POOL28 on)**, assuming the worker PC lends 16 GB of RAM
(6.7 + 16 = 22.7):
- 125B stays on the two Macs.
- The margin holds, but only just: `P_fail ≈ 0.95 %` with `λ = 1/24 h`.
- Losing a Mac is covered without a step-down, but no single node can
  replace it: 35 + 22.7 = 57.7 < 60. The replacement must be the small Mac
  and the worker PC together (68.7 GB). This is why `rep` is a set.
- The small Mac and the worker PC run a preemptible 35B-Q6 copy, which fits only
  just (33.7 of 33.7).

So warm failover on the same model, the margin and the small copy all
depend on POOL28. Without it, phase 1 still pays off: it pre-stages the
35B-Q8 step-down, so a loss costs a step-down of about a minute instead of
a download.

### 4. Tests for the hub (each with a negative control)

1. **Determinism.** The same input in any node order gives the same plan,
   and repeated calls agree. *Control:* order-dependent tie-breaking
   fails it.
2. **Idempotence.** `plan(I, plan(I, P)) == plan(I, P)`.
3. **Monotonicity.** The main rank never falls when a node is added, when
   any `m_i` grows, or when any `λ_i` falls. *Control:* the strict
   margin-first ordering fails it.
4. **No oscillation.**
   - A member flapping with period < `T` gives at most 1 repair and 0
     D1. *Control:* without hysteresis, more than 10 D1.
   - A flap slower than `T` gives `#D1 ≤ 1 + t/T`.
5. **Failover coverage.** For every member `i`: if some node outside
   `S₀` exists such that `S₀ \ {i} ∪ {r}` fits, then `rep(i) ≠ ⊥` and
   `rep(i)` is staged.
6. **Margin (POOL53).** 10 × 8 GB holding a 60 GB model survives 2
   losses on the same model. *Control:* 8 × 8 GB does not survive one.
7. **Make before break.** No D1 targets a plan whose files are not
   staged on every member.
8. **Preemption.** A failover whose `rep` runs a small copy dissolves
   only that copy, and the main copy keeps its model.
9. **Repair latency** (on our machines, phase 1). Kill a main-copy member
   with a warm rep: the copy serves again in under 2 min.

### Phase mapping

- **Phase 1:** `rep`, staging, and the short grace with a warm rep.
- **Phase 2:** `λ̂`, `P_fail` and the reserve choice. This replaces the
  fixed 25 %.
- **Phase 3:** small copies, `σ`, and the D1 rules.
- **Phase 4:** `B_i` and bandwidth-first shares (POOL21).

## Phase 1 shipped (2026-12-01)

- `placement::failover` is a pure function. For each member of a serving
  copy it finds `rep`: the smallest single reserve that holds the model
  with the rest, otherwise the smallest greedy set. Only when no reserve
  keeps the model is the step-down plan (`fallback`) computed.
- The hub (`stage_failovers`, on every reconcile) sends
  `Prefetch { generation: 0 }` for those files, once per node and session.
  Its progress shows in the monitor ("staging … for a failover, N%",
  "failover model … ready").
- Guard (not in the design): a node is asked only when it has
  `weights + 15 GiB` of free disk. The node's download deletes other models
  to make room, and that must never hit the model it serves.
- A member whose reserve already holds the model is "warm" and gets a 45 s
  grace instead of 10 min.
- Tests:
  - determinism (any order);
  - coverage (a single rep is found whenever one exists; the negative
    control with the single search disabled fails);
  - today's pool (the step-down is staged);
  - staging once with progress, then warm;
  - the disk guard (negative control);
  - no staging while a copy is forming.
- Left for phases 2 and 3: the probabilistic margin, the D1 rules with
  monotonicity, no-oscillation tests and small copies.

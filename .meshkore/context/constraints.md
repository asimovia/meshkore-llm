---
title: Constraints
updated: 2026-11-27
---

# Constraints

- Never commit or print API keys, tokens, wallet secrets or `.meshkore/credentials/`.
- The wallet secret never goes to Fly, Workers or the machines.
- The public monitor never shows hostnames, IPs, paths or wallet ids next to a machine.
- No self-imposed limits on loads, downloads, uploads or answers. Security
  and anti-abuse limits stay.
- No money: credits are not bought or sold.
- A machine on a managed (corporate) network installs only our signed
  builds or readable source.
- Before a version bump, release or deploy, answer the W1 gate in writing.
  Node releases go canary first.
- Do not bind ports 5570–5589 or add a per-repo MeshKore daemon.
- Do not decrypt or republish the retired private archive.
- Do not claim a MeshKore assurance level above L0 without an evidence record.

## Lending machines: standing facts

- **The second Mac** (48 GB Apple Silicon) lends **50%** of its memory, and
  that is never raised: larger shares made it swap and hung the engine.
  - No plan may need more than that 50% from it.
  - It is never the canary of a release.
- **The head-capable Mac, any additional Mac and the worker PC** lend close
  to their maximum.
  - The head-capable Mac is the preferred head when the model fits there.
- **No swap on any host:** a budget that makes a machine swap is too big,
  whatever the machine.
- Lending machines are not driven over the MeshKore cluster.
  - No agent on them is asked anything.
  - Everything about them comes through the node ↔ hub channel
    (telemetry, POOL73), and every order goes through it.

## The pool never stops serving: planner invariant

- **The small model (the 35B) is always ready:** its pieces are on disk,
  within each owner's cap, on the machines needed to serve it, before the
  pool tries the big one.
- **More resources:** the small model keeps serving while the big one
  loads, and the switch happens only when the big one is ready
  (make-before-break, POOL72).
- **Fewer resources:** if the big one no longer fits, the pool switches to
  the small one at once, from files already on disk, and waits.
- Apart from a cold start, there is always a copy serving.
- Tests:
  - `whenever_a_copy_fits_one_serves` (property, joins, leaves and
    crashes);
  - `a_serving_copy_waits_for_the_next_model_on_disk`;
  - `a_step_down_prefers_what_is_on_disk`;
  - the staged fallback within the cap (POOL72).

## Version changes ship with a migration

- A node keeps serving the old setup while it prepares the new one, and
  switches only when the new one is ready. If it lacks the capacity for
  both, it updates on its own, one machine at a time.
- The hub coordinates every turn (the update lease), also when the owner
  presses "Check for updates" and for automatic updates.
- Nodes 1–3 versions behind: the hub decides whether they join a
  compatible copy, are ordered to update, or stay apart.
- Availability comes before everything else.
- The design is POOL75 (the planner advisor: formal model and test
  scenarios). It is implemented in 0.1.38 at the latest.
- Until then: no global release. Every update is manual, one machine at a
  time, coordinated by the llm session.

## Acceptance for 0.1.38: autonomous availability

- The pool keeps itself up with no human intervention while 2–4 machines
  connect, disconnect and change what they lend.
- Apart from a cold start, at least one copy always serves.
- A switch between models loads only from disk, in under 2–3 min. Both
  models (the 35B and the 125B) are staged by shares on every machine of
  each plan, and the admin view shows it per node.
- Before using an approved gap (`gap_ok`), the controller first tries to
  form the 35B on machines outside the serving copy. A gap happens only
  when that is impossible, and it is announced.
- Tests: a POOL75 property simulation runs random join, leave, crash and
  memory-change sequences over 2–4 nodes and checks both rules above.
- Production: at least 2 h of soak on the real machines before
  "ALL READY".

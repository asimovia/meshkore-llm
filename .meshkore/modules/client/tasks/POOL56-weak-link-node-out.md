---
id: POOL56
title: "Keep a node out of the copy when its link breaks it (2026-11-30)"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-30
updated: 2026-11-30
tags: [pool, placement, reliability, hub]
depends_on: [POOL54]
blocks: []
---

## Problem

A head can abort (SIGABRT) repeatedly because one worker's link is weak. The
signature: `send failed (bytes_sent=0)` to that worker, then `failed closing
path LastOpenPath`, then the ggml-rpc abort; the worker's own logs are clean
and it stops a few seconds after the head, so it reacts to the abort rather
than causing it. With POOL54's "second abort in 30 min benches the head"
rule, the pool went idle.

The typical weak link: a worker on Wi-Fi with a small (8 GB VRAM) share,
whose disk cannot hold its share, so the head pushes the share over the link
(20 to 75 minutes per copy), with link waits about twice those of the other
members (1.66 s vs 0.86 s per wait).

Measured: the same model on the two 48 GB Macs alone (70 GiB lent for a
55.9 GiB model) formed in 3.5 min and answered at 3.8 tok/s, against about
2.7 tok/s with the weak worker included.

## Rule (done, hub v97, commit c85d734)

Hub placement leaves a node out while the fixed model fits without it, in
two cases: its disk cannot hold its share (`disk_short`), or it has broken
copies repeatedly. Strikes:

- **Who takes a strike:** a node takes one whenever it breaks a copy. On a
  head SIGABRT it is the likely worker: the one with a short disk, else a
  clear link outlier (1.5×), else the only worker. It is also the member
  that was away when the head failed, a worker whose engine failed, or a
  member that stalled a copy.
- **Two strikes in 2 h** leave the node out for 30 min, doubling with each
  further strike up to 6 h. Then it comes back on probation.
- **The head:** a peer abort no longer benches it. This replaces POOL54's
  "second abort benches", which could idle the whole pool.
- **Tests:**
  - `a_disk_short_member_is_left_out_when_the_copy_fits_without_it`
  - `head_aborts_strike_the_worker_and_a_repeat_offender_is_left_out`
  - `strikes_back_off_and_age_out`

  Each has a negative control: with the exclusion off, the test fails, and
  when the others can't hold the model, the node stays in.

Verified live: after the deploy the weak worker re-enabled lending, got no
assignment, and the copy kept serving. The hub keeps it out by itself.

## Still open

- [ ] A weak worker rejoins when it helps: either it frees disk for its
      share and moves to a wired connection, or it serves a smaller model
      of its own.
- [ ] A VPN client can drop a node's direct LAN paths from time to time.
      Options: the owner allows local LAN access in the VPN client, or the
      hub prefers as head a node with a steadier session.
- [ ] A copy whose RPC goes through the hub relay loads very slowly and
      dies on every hub deploy. It should re-form or wait for a direct path
      rather than load through the hub.
- [ ] The head's abort report should name the peer whose link failed. Today
      the hub infers it (short disk, then link outlier, then the only
      worker), and with two members that can strike the wrong one. This
      needs a node release.
- [ ] The local API (127.0.0.1:17080) answers 502 `pool head: error sending
      request` when the hub refuses its link as Busy (front-door jobs hold
      the slots, POOL55 reserve). It should wait for a slot, the way the
      front door does, rather than fail.

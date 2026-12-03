---
id: POOL16
title: "Several clusters of the fixed model; split when one can hold two copies"
status: done
priority: high
owner: code-agent
category: coordinator
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, placement, clusters, replication]
depends_on: [POOL11, POOL13]
blocks: []
---

## Policy (2026-11-22)

- **One fixed model**, chosen by us: today `qwen3.6-27b-q8`. The pool runs
  around it and does not climb the model ladder on its own for now.
- **Grow one cluster first.** New machines join the existing cluster.
- **Split when it fits twice.** When the lending machines can hold two
  full copies of the model, each with its own head, split into two
  clusters that both serve. The same rule repeats for three, four and so
  on.
- **Route to free capacity.** Requests go to a cluster with free slots;
  the try-it page uses the strongest cluster available.
- **Bigger models later.** Once capacity sustains a bigger model with
  replication, move to fewer, larger clusters running that model. That is
  a deliberate decision, not automatic.

## Today

`shared/pool/src/placement.rs` makes exactly one plan: the strongest model
that fits on the fewest machines. The hub holds one generation, so extra
machines sit idle as spares.

## Scope

- `Plan` becomes a set of clusters, each with its own generation id, head
  and members. Placement packs the machines into as many full copies of
  the fixed model as fit, fewest machines per copy, with hysteresis so a
  joining or leaving machine does not reshuffle healthy clusters.
- The hub tracks generations per cluster. `route` picks the cluster with
  the most free slots (`requests_active` against `parallel`) and falls
  back to any serving one.
- Stats and the dashboard show one block per cluster. The try-it summary
  already names the cluster (generation and head).
- `HYVERK_POOL_MODEL` fixes the model id. Unset means the model ladder as
  before.

## Built 2026-11-22

- `placement::decide_clusters`: keeps feasible clusters, packs free
  machines into new full copies (a machine that fits alone serves alone,
  the smallest closing machine first), and once stable repacks a
  fragmented pool when that yields more copies.
- The hub holds `clusters: Vec<Generation>`. `route` and the try-it page
  pick the least loaded serving cluster, and losing a member releases only
  its cluster.
- `HYVERK_POOL_MODEL` fixes the model.
- `/pool/v1/stats` has `clusters[]` and `nodes[].cluster`; the dashboard
  has a clusters table.

Verified locally: four nodes with a fixed 7B formed two serving
clusters. Killing a member of one left the other serving, and `/try`
answered.

## Done when

With machines that fit two copies, two clusters serve at once. Taking a
machine away from one cluster leaves the other serving. The dashboard and
`/pool/v1/stats` show both.

## Notes

Prior-art review in progress (2026-11-22): Petals, exo, distributed-llama
and others. Its findings may change the shape of this task, especially
replication of layer ranges versus whole-model clusters.

2026-11-23: the fixed 27B is superseded by POOL26. The hub no longer pins a
model; the catalog holds only Qwen3.6 35B-A3B Q8_0, and every copy runs on
at least two machines.

## Resolution (2026-11-27)

Built: several clusters of the pinned model, split when two copies fit.
Production now uses the spread policy (`HYVERK_POOL_SPREAD=on`, POOL41):
one copy across every lending machine, because the 125B model needs all
three. Check: `/pool/v1/stats` `clusters[]`.

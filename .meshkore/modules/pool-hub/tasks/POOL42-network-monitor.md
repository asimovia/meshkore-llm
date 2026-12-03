---
id: POOL42
title: "Network Monitor: llm.meshkore.com rebuilt as a multi-cluster infrastructure monitor, no host names in public"
status: done
priority: high
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, dashboard, privacy]
depends_on: [POOL38]
blocks: []
---

## Why

The dashboard read as a page about one model and
duplicated the public docs; it must be the public window onto a network
of machines (many clusters, hundreds of nodes), dense, wide, dark, in
MeshKore yellow. And the public feed published host names
(`DESKTOP-…`, `MacBook-Pro-…`) that can identify owners.

## What

The public page at llm.meshkore.com is a monitor of the network: many
clusters and many machines, with no host names. It went through five
specs (v1 to v5, 2026-11-25/26): a state sentence, then general
KPIs, the model card, the history and the machines. What it is now is
under Resolution; the spec history is in git (`git log -- server/pool-hub/site`).

## Done when

`cargo test` green (hub + node dashboard tests); checked at 1280, 1440,
1920, 2560 and phone width with 0 nodes, 1 cluster and 24 clusters /
290 nodes; operator approves merge and deploy.

## Resolution

Merged to main and live at llm.meshkore.com. Hub deploys from v83 carry it.
The last change (session ends) is on main and goes out with the next hub
deploy. The living handoff is `.meshkore/docs/handoff/monitor.md`.

**What it shows**, top to bottom:
- A static title, plus a sentence built from the live frame.
- Five general KPIs that do not depend on traffic at this instant:
  - speed per request;
  - peak output rate (with its date);
  - memory the network can use;
  - machines;
  - tokens served.
- Availability over the last 24 h, beside the model card (context,
  parameters, slots, copies, layer split).
- "Right now", a secondary strip: live input and output, requests per
  minute, slots in use.
- History with a 1h–30d selector: tokens per minute, the network output
  rate, machines, clusters, memory, and errors by cause.
- Machine connections ended, by cause.
- The machines table. Each row opens the machine's hardware and its
  credits.

**Where each figure comes from:**

| Figure | Source |
|--------|--------|
| Live figures | `/pool/v1/stats`, pushed over SSE on `/pool/v1/events` |
| History, 24 h availability, peak, tokens served | `/pool/v1/history?window=` (minutes 6 h, quarters 7 d, hours 30 d, days 10 y; persisted in `HYVERK_HISTORY_FILE`) |
| Lent memory | The placement rule (`ram_counts`: RAM only when `HYVERK_POOL_RAM` is on and every accelerated lender reports a RAM budget) |
| Credits | The ledger (`Ledger::balance`: earned, granted, spent, balance; 1 credit = 1 token) |
| Hardware | The node's hello `caps`, node 0.1.29+ |
| Session ends | `/stats` `session_ends`, hub v86 |

**No wrong data.** A figure the hub does not count is not shown:
- a figure that is missing reads "–" or its block hides;
- a counter that resets on a hub restart says so;
- a peak recorded only from v83 on says "recorded from now on";
- loading progress sums bytes only from machines that are downloading.

What was removed:
- the estimated capacity;
- GiB·h as a contribution (replaced by ledger credits);
- per-request speed shown as network throughput.

**Privacy.**
- Every node in the public feed is `node-<6 hex>` from its key; the name
  it sends never leaves the hub.
- `caps` strings are cut to 64 printable characters and carry no path.
- No IP, hostname, path or wallet ever appears beside a machine.
- History aggregates only: an unknown plan counts as `none`, so no holder
  or key reaches the view.

**How to check:**
- `cargo test` in `server/pool-hub`. It includes the feed-privacy tests,
  `lent_memory_is_what_placement_counts` and the history roll-ups, and
  runs the site tests through `site.rs`.
- `node --test server/pool-hub/site/test/dashboard.test.js` (26 tests,
  each with a negative control where it guards).
- A visual pass at 1280, 1440, 1920, 2560 and phone width, in the serving,
  loading and idle states.

---
id: POOL78
title: "Local networks first: machines behind one router form their copy together"
status: done
priority: high
owner: code-agent
category: pool-hub
initiative: open-llm-pool
created: 2026-12-10
updated: 2026-12-11
completed_at: 2026-12-11T00:00:00Z
tags: [placement, lan, speed, dashboard]
depends_on: [POOL20, POOL21]
---

## Why

Machines in one home talk over the LAN (direct QUIC links, POOL20, already
measured `net=lan`, ~10 ms), while every machine outside adds an internet
round trip per token. Placement did not know which machines share a
network until a copy had formed.

## Done (hub, no client release)

- The hub labels each node's local network from its public address group
  (`site_label`, opaque; the address never shows). Placement rule 8:
  `pack_local_first` packs each network's copies first and mixes networks
  only with what is left; spread keeps to the largest network that holds
  the model.
- `/pool/v1/stats`: `nodes[].network` ("1", "2"… for networks with two
  machines or more) and `clusters[].local_network`. Dashboard: "local
  network N" under the machine's system, "one local network" on the copy.
- Tests: placement `a_local_network_forms_its_copy_before_mixing` (negative
  control: no sites → two mixed copies); hub
  `machines_behind_one_router_show_as_one_local_network`.

- A head's `direct`/`lan` link joins the two address groups (IPv4 and
  IPv6 from one home): `a_measured_lan_link_joins_two_addresses_into_one_network`.
- Live (hub v127): the two 48 GB Macs and the RTX PC show as local network
  1 and their copy as one local network.

## Next

- Measure tok/s of an all-LAN copy against a mixed one (W2 step).
- Confirm sites with the head's link report (`net=lan`) and split a site
  whose links say `internet` (CGNAT, corporate networks).
- Stage pipeline across LAN members (POOL22 follow-up) for multi-hop copies.

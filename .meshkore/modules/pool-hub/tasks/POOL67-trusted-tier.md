---
id: POOL67
title: "Trusted tier: privacy=trusted routes to verified machines"
status: done
priority: high
owner: llm
category: pool-hub
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-01
tags: [trust, credits]
depends_on: []
blocks: []
---

Request field privacy: trusted → only copies made of admitted machines. Default for sensitive callers.

## Done, 2026-12-01

The front door was trusted-only already (SEC-1: `trusted-nodes.txt`,
placement never mixes groups). New: a node's own request with
`"privacy": "trusted"` sends `{"privacy":"trusted"}` in its route lookup;
the hub (`route_with`) answers only with an all-trusted copy or 503, never
a stranger's. Tests: `trusted_privacy_never_routes_to_strangers` (hub,
negative control: the unmarked lookup takes the strangers' copy),
`privacy_trusted_is_read_and_sent` (node). Node 0.1.36.

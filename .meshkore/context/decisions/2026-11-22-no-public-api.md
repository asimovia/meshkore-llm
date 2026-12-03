---
title: No public API; the demo page is the only exception
updated: 2026-11-22
---

# No public API; the demo page is the only exception

> **Superseded by 2026-11-25-hub-front-door and 2026-11-26-network-is-one-agent.**

- Status: accepted.
- Requests enter only through a node on the user's own machine, at its
  loopback endpoint (`127.0.0.1:17080`). Using the pool will be paid with
  credits earned by lending.
- The one exception is `/try` (POOL17), a demo on the strongest cluster
  with these limits:
  - one request at a time;
  - 6 per IP per hour;
  - 2000-character prompts;
  - 400-token answers.
- The hub exposes no MCP. MCP lives in the node (POOL12).

---
title: The hub is the front door, for keyed clients
updated: 2026-11-25
---

# The hub is the front door, for keyed clients

- Status: accepted (2026-11-25). Amends 2026-11-22-no-public-api.
- The request server lives in the cloud and manages the queue: it receives
  a request and returns an answer. Clients never know whether one cluster
  or ten, ten machines or a thousand, are behind it.
- The hub exposes an OpenAI-compatible chat endpoint to clients holding an
  issued API key. No anonymous access; `/try` stays the only
  open demo with its limits.
- The hub owns admission and a bounded FIFO queue. Nothing is queued while
  no cluster serves (503 with Retry-After). An accepted request is answered
  unless the client disconnects.
- A node's loopback endpoint stays for its owner.

---
title: No public API; privacy rules; demo page only
updated: 2026-11-22
---

# No public API; privacy rules; demo page only

- Status: accepted.
- Requests enter only through a node on the user's own machine, at its
  loopback endpoint.
- The one exception is `/try`, a demo on the strongest cluster with these
  limits:
  - one request at a time;
  - 6 per IP per hour;
  - 2000-character prompts;
  - 400-token answers.
- Privacy:
  - the hub stores no request content;
  - public texts must say plainly that the hub and the head still see the
    text;
  - private data runs only on a trusted pool.

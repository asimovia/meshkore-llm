---
title: Hub is a tenant of meshkore-agents-host
updated: 2026-11-22
---

# Hub is a tenant of meshkore-agents-host

- Status: accepted. Live since release v37; v42 at handoff.
- The hub runs as tenant `hyverk-pool-hub` of the existing Fly app
  `meshkore-agents-host`, not as its own app.
- No size upgrade: the load is 50 to 100 requests a day, at about 5 MB
  RSS.
- Everything is permanent, at the lowest cost. Nothing temporary.
- The Meshkore session owns agents-host:
  - warn it before editing agents-host files;
  - after each hub-only redeploy, send it a note with the release number
    and the health check.

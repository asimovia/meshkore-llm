---
title: Keep building MeshKore LLM; borrow from prior art
updated: 2026-11-22
---

# Keep building MeshKore LLM; borrow from prior art

- Status: accepted.
- After the prior-art review ([prior-art.md](../../docs/architecture/prior-art.md)),
  the project keeps its own engine. It does not join Mesh LLM.
- Why: Mesh LLM mostly routes requests to models that fit on one machine.
  Its splits are opt-in, and it has no auto-forming clusters. Its payments
  are Lightning money, not contribution credits.
- Every good idea is imported:
  - direct QUIC links (done, POOL20);
  - a latency-budget planner (POOL21);
  - layer-range downloads (POOL23);
  - an end-to-end encrypted request path;
  - a stage pipeline, if POOL18 shows RPC is too slow (POOL22).
- The priority is the engine that forms and splits clusters dynamically,
  then contribute-to-earn credits.

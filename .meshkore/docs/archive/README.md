# Archive

These documents are superseded and kept for history only. None of them
describes the system as it runs today: read `context/` and `docs/handoff/`
instead. Each archived document starts with a line saying why it is here,
and nothing live should link to it.

| File | Why it is here |
|---|---|
| 2026-11-22-handoff-hub-v43.md | The first handoff (hub v43, Qwen3.6 27B, unsigned app). The living handoffs in `docs/handoff/` replace it. |
| 2026-11-25-handoff-agentic-join.md | The POOL40 branch handoff. That work is merged and shipped; see `docs/handoff/web-and-privacy.md` and `hub-and-node.md`. |
| 2026-11-25-handoff-qwen38-flash-next.md | How Qwen3.8-Flash-Next entered the catalog. It is now the live model; see `docs/handoff/hub-and-node.md`. |
| distributed-inference.md | Describes the legacy Hyverk coordinator (Python layer forward), not the pool. See `architecture/overview.md`. |
| model-tiers.md | A draft model ladder plus the Qwen3.6 measurements from 2026-11-20 to 24. Production pins Qwen3.8-Flash-Next (POOL41). |
| local-cluster.md | The LAN runbook for the legacy coordinator. The pool has no local-cluster mode. |
| legacy-notes.md | A note about the encrypted private-notes archive from before the standard. Nothing depends on it. |
| collaboration-protocol.md | The old legacy-hub polling protocol, replaced by `tools/cluster-link.py` (see `conventions/meshkore.md`). |
| 2026-11-25-code-audit.md, …-proofs.patch | The audit at `ef6f125`. Its findings were fixed in 0.1.19–0.1.20; what remains is POOL15, POOL23 and POOL48. |
| 2026-11-25-coder-handover.md | The hand-over of those fixes. POOL41 superseded several of its values (pong 60 s, grace 600 s, credits on the `/data` volume). |

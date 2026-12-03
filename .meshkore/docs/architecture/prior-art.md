# Prior art: distributed LLM inference (review of 2026-11-22)

Reviewed: Mesh LLM, Parallax, Petals, exo, distributed-llama, prima.cpp,
llama.cpp RPC, LocalAI P2P, SwarmLLM, vLLM with Ray, Hivemind and dnet.
The two closest to us were cloned and read in depth.

## Closest projects

**Mesh LLM** (github.com/Mesh-LLM/mesh-llm): Rust, Apache-2.0, active. It is
an open pool on llama.cpp, the same stack as ours.
- It started like us: llama.cpp RPC, with weights loaded from the local
  GGUF.
- It moved to a stage pipeline called Skippy. Each boundary between stages
  sends one f32 activation per token, over direct iroh QUIC with hole
  punching. A relay forwards packets only when punching fails.
- Its planner sets the number of stages by a decode-latency budget, and
  does not split a model that fits on one machine
  (`skippy/crates/skippy-coordinator/src/topology.rs`, `capacity.rs`).
- Measured over WiFi: 68 tok/s on one node, 21 on two, 12 on three. Those
  numbers are from its RPC era; RPC makes several round trips per token.
- Drawbacks of adopting it: a patched llama.cpp, an experimental ABI, and a
  closed list of supported architectures. It has no stage replication.

**Parallax** (github.com/GradientHQ/parallax, arXiv 2509.26182): Python,
Apache-2.0.
- Placement: it places contiguous layer ranges in proportion to each
  node's power and maximizes the number of complete pipelines
  (`src/scheduling/layer_allocation.py`).
- A joining node covers the weakest layer range. When imbalance passes a
  threshold, it rebalances globally.
- Routing: requests go to pipelines by live RTT and load
  (`request_routing.py`).
- Transport: libp2p with relay and DCUtR, node to node.
- This is the shape POOL16 wants. Its engines (MLX, SGLang, vLLM) do not
  fit our stack, so we take its algorithm, not its code.

Petals was the pioneer of open swarms, with replicated blocks and failover.
It is CUDA only and inactive since 2024. exo and distributed-llama are LAN
clusters.

## What it means for us

- Our "through the relay" numbers were taken on one machine, and RDMA may
  have bypassed the relay. RPC over the internet, with the hub adding its
  own trip to every call, should give single-digit tok/s. Measure it
  before deciding.
- Plan: (A) bring in ideas now; (B) replace the RPC data plane with a stage
  pipeline only if the WAN measurement confirms RPC is too slow.
  Contributing to Mesh LLM instead of keeping our own engine is a real
  option to weigh at that point.

## Tasks

| Id | Task |
|----|------|
| POOL18 | Measure on two machines over the internet and label the path (direct or relay) in the numbers (`session.rs`, `link.rs`, `docs/archive/model-tiers.md`) |
| POOL16 | Several clusters of the fixed model, with a Parallax-style pipeline allocator and router, and a rebalance threshold |
| POOL19 | Fast fail: per-node health with cooldown, short reconnect timeout, heartbeat under 60 s (`hub.rs`, `session.rs`) |
| POOL20 | Direct node-to-node links (iroh QUIC, hub for signaling and as fallback relay) to take the hub out of the token path (`link.rs`, `relay.rs`) |
| POOL21 | Latency-budget planner: number of stages from per-token RTT, KV and memory margin (port the ideas in Mesh LLM's `topology.rs` and `capacity.rs`) |
| POOL22 | Decide whether to replace RPC with a stage pipeline (Skippy), after POOL18 |

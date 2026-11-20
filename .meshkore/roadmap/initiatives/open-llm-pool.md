---
title: "Open LLM pool at llm.meshkore.com"
slug: open-llm-pool
status: in_progress
owner: hyverk-lead
created: 2026-11-20
updated: 2026-11-20
modules: [coordinator, client, inference, deploy, docs]
---

# Open LLM pool at llm.meshkore.com

## Goal

Serve the most capable open-weight reasoning model that the connected
machines can hold, to the people who contribute those machines, without
making any host slow for its owner.

The pool answers general tasks with one input and one output: classify an
email as spam, summarize a text, draft a travel plan. Code generation is not
the target. Our own product is the first client.

There is no public API. The only way in is the node app running on your own
computer: it lends resources to the pool, earns credits, and exposes a local
endpoint where your own programs send requests that are paid with those
credits. It is not a paid service. Anyone can run the node from source or
install the desktop app. As the pool grows, the model
moves up the ladder in [model tiers](../../docs/architecture/model-tiers.md);
later the pool serves several models at once.

## Criteria

These decide every trade-off in this initiative, in this order.

1. **Host comfort first.** A node never takes more than its budget (default:
   50% of memory, low process priority, pause when the owner is busy). A host
   who notices the node will remove it.
2. **Intelligence over speed.** Serve the strongest reasoning model that fits
   the pool with replication, even if it is slower. Benchmarks guide the
   choice; a measured run on our own tasks confirms it.
3. **Survives churn.** Machines come and go. Every layer range lives on at
   least two nodes and a request is routed over whichever replicas are live
   at that moment.
4. **Latency-aware routes.** A route uses as few hops as possible and nodes
   that are close to each other. Past a hop budget the request waits for a
   better route instead of crawling.
5. **Privacy matches the pool.** Nodes see intermediate activations, from
   which input text can be partly recovered. Private data (our product's
   emails, for instance) only runs on a trusted pool of our own machines.
   The open pool serves non-sensitive requests.
6. **Contributors only.** Requests enter through a running node and are paid
   with credits that node earned. No public API, no paid access.
7. **Permissive licenses.** MIT and Apache 2.0 first. A custom license goes
   live only after its terms are checked against a free shared service.
8. **Open source.** Everything needed to run a node, a coordinator or the
   control plane is in this repository.

## Current state

Pool mode (phase 1) runs next to the legacy path:

- `shared/pool` holds the model catalog, the placement rules (strongest
  model that fits, fewest machines, budget-sized layer shares, hysteresis
  before upgrades), Ed25519 node identity with signed requests, and the wire
  protocol.
- The coordinator runs a pool hub at `/pool/v1/*`: signed node sessions,
  generations that start workers first and the head last, a cooldown for
  nodes that fail, and a signed route endpoint.
- `hyverk-node` with `[node.pool] enabled = true` measures its budget,
  supervises `llama-server` and `ggml-rpc-server` at low priority, finds or
  downloads the GGUF with sha256 checks, and serves the OpenAI-compatible
  endpoint on `127.0.0.1`. Lending can be paused and the budget changed at
  runtime without a restart.
- Measured on one M5 Pro: 25.3 tok/s for Qwen3.6-35B-A3B on one node, 22.6
  tok/s split over two nodes. See the Measured section of
  [model tiers](../../docs/architecture/model-tiers.md). Runbook:
  `scripts/POOL.md`.

Legacy path, still in the tree:

- The coordinator and `hyverk-node` split layers of Qwen2.5-Coder-7B (28
  layers, hard-coded) evenly across nodes. The split ignores memory and speed
  of each node.
- Each hidden state hop goes node to coordinator to node, so the coordinator
  is in the per-token path.
- The Python stage server (`inference/node_forward.py`) only knows the Qwen2
  architecture. Every candidate model in the tier table is a different
  architecture (hybrid attention or mixture of experts).
- Cluster membership logic (join, drain, generation switch) has unit tests.
  No measured multi-machine run with a large model exists yet.

## Starting pool

| Machine | Memory | Lends at 50% | Role |
|---------|--------|--------------|------|
| Mac M4 Max | 48 GB unified | ~22 GB | stage |
| Mac M5 | 48 GB unified | ~22 GB | stage |
| Windows, RTX 4060, Ryzen 5 5600X | 8 GB VRAM, 32 GB RAM | 4 GB VRAM | spare or small-model node |

Two Mac units fit tier T0 (Qwen3.8-27B) without replication. That is the first
target. The RTX 4060 adds an extra hop for 4 GB of weights, which costs more
than it gives in the main route; it is more useful serving a small model for
fast tasks (spam triage) or as a draft model for speculative decoding.

## Architecture

```
user's program --> 127.0.0.1 (node app on the user's computer)
                    | OpenAI-compatible /v1/chat/completions, SSE stream
                    | signs the request with the node identity
                    v
                  Control plane at llm.meshkore.com
                    | Cloudflare Worker: node identity, credits ledger (D1),
                    |   rate limits, spend check before routing
                    | Coordinator (Rust, small Fly machine): node registry,
                    |   shard placement, health, route per request
                    v
          node A ----> node B ----> node C      (data plane, direct)
          layers 0-k   layers k-m   layers m-n
                \______ relay on Fly when a node is behind NAT ______/
```

- **Node app is the entry point.** Every request starts at a local endpoint
  served by the user's own node. The node holds a key pair created on first
  run; the control plane only accepts requests signed by a registered node
  with enough credits. It exposes no endpoint for anything else.
- **Lending and spending are separate switches.** A paused node lends
  nothing but still serves its local endpoint, so its owner can spend
  earned credits. Spending needs the daemon running, not lending.
- **Credits are the gate, not the app.** The source is open, so anyone can
  build a client that skips serving. That client still has no credits to
  spend. A small starter balance lets a new node try the pool before it has
  earned anything.
- **Control plane on Cloudflare Workers.** Identity, metering and the spend
  check. A request mostly waits on the pool, so Worker CPU time stays small
  and the $5 plan is enough for the early traffic.
- **Coordinator on Fly.** The existing Rust service, moved out of the
  per-token path: it picks a route and hands it to the first node, then only
  watches health.
- **Shards, not fixed clusters.** The model is cut into layer ranges. Each
  range is held by two or more nodes, preloaded, because loading hundreds of
  gigabytes takes minutes. A route is assembled per request from live
  replicas. When a node drops mid-request, the next token goes to another
  replica of the same range, which rebuilds the KV cache from the prompt.
- **Stage engine on ggml.** Replace the Qwen2-only Python server with a stage
  worker built on llama.cpp / ggml that loads one layer range from a GGUF
  file, on Metal and CUDA. That inherits support for new architectures from
  upstream instead of writing each one by hand.
- **Credits.** Earned per token served, weighted by layers held. Spent per
  request. Random duplicate execution on a second replica catches nodes that
  return garbage.
- **Tools and MCP** run in the node app on the user's side (search, fetch)
  and use the model's function calling. Later phase.

## Node app

One daemon, two ways to run it.

- **Core in Rust.** `hyverk-node` already is a Rust binary: one small
  executable per platform, low memory of its own, no runtime to install. It
  supervises the stage engine (llama.cpp / ggml), applies the host budget,
  talks to the control plane and serves the local endpoint. The source stays
  readable with module docs and a short architecture page per crate.
- **From source:** `cargo run -p hyverk-node` with `config.toml`, as today.
- **Desktop app:** a Tauri shell around the same core, with a tray icon
  (menu bar on macOS, notification area on Windows): on, pause, sleep until
  a time, resource slider, credits balance, model and tier in use. Starts at
  login when the user allows it.

Distribution notes to settle in P2:

- **macOS.** The Mac App Store sandbox limits background services, launching
  helper binaries and downloading large model files outside the container. A
  notarized Developer ID build (direct download) has none of those limits.
  The store build is checked against review rules before we commit to it.
- **Windows.** Microsoft Store accepts packaged desktop apps (MSIX); a signed
  installer from our site is the fallback.
- **Mobile.** Phones do not have the memory to hold layers. A Play Store or
  App Store app can later be a client that spends the credits of the user's
  desktop node; it is not a node.

## Phases

Each phase ends with something that runs and a measured number.

**P0. Spike on the starting pool.** Confirm llama.cpp runs Qwen3.8-27B on
Metal and CUDA. Measure tokens per second on one Mac, on two Macs over the
LAN with llama.cpp RPC, and with the RTX added. Measure the host impact at
the 50% budget. Output: numbers in `model-tiers.md`, go or no-go on T0.

**P1. Trusted LAN cluster.** `hyverk-node` launches and supervises the stage
engine with resource caps (memory budget, priority, pause on owner activity,
schedule). The coordinator reads layer count and sizes from the model config
instead of the hard-coded 28, and splits layers by each node's budget and
speed. OpenAI-compatible endpoint on the coordinator. Our product calls it
over a private network (Tailscale or WireGuard). llama.cpp RPC has no auth,
so it never leaves the private network.

**P2. Control plane and desktop app.** Worker on `llm.meshkore.com` with
node identity, starter credits, the ledger in D1 and rate limits.
Coordinator on Fly. Relay on Fly for nodes behind NAT. TLS between nodes.
Local OpenAI-compatible endpoint in `hyverk-node`. Tauri tray app for macOS
and Windows, signed and notarized.

**P3. Open pool.** Own stage worker on ggml (layer range from GGUF, direct
node-to-node transport). Shard replication, per-request routing over live
replicas, failover mid-request, latency-aware route selection, hop budget.
Placement service that moves ranges when nodes join or leave.

**P4. Credits and trust.** Earn and spend, spot-check verification, node
reputation, abuse limits on the control plane.

**P5. Grow the ladder.** Automatic tier upgrade when the pool sustains the
next row with replication. Several models at once once the pool is large
enough, each with its own replicas. Tools and MCP in the node app.

## Where each part runs

| Part | Host | Why |
|------|------|-----|
| Node identity, credit ledger, rate limits | Cloudflare Worker with D1 (Durable Object if a balance needs strict ordering) | Short requests, no long-lived state of its own |
| Pool hub (coordinator) | One small Fly machine | Holds a WebSocket per node and the live plan in memory; the existing Rust service as is |
| Relay for nodes behind NAT | Fly | Cloudflare proxies HTTP and WebSocket, not the raw TCP between nodes |
| Node to node traffic | Direct, or through the relay | llama.cpp RPC has no authentication or encryption, so it stays on a trusted network until the own stage engine (P3) brings TLS and signed peers |

Cloudflare alone does not cover the coordinator or the data plane. Nothing is
deployed before P2, and P2 only makes sense once strangers can join, which
needs P3. Until then the three owned machines run on the LAN or Tailscale.

## Trust and credits (deferred)

Not designed yet. The threats to cover before any credit is worth something:

- **Claiming work not done.** A node reports tokens it never served.
- **Serving less than promised.** Lower quantization, skipped layers or a
  smaller model behind the same name.
- **Farming.** Fake nodes to collect starter credits, or a node that calls
  itself to mint credits.
- **Reading traffic.** A node sees the activations of the layers it holds.

Starting points, to be tested and not yet decided:

- Credits move from the node that spends to the node that serves, minus a
  fee. They are not minted per token, so a node calling itself gains nothing.
  The only minted amount is a small starter balance.
- Starter balance limited per identity and released after real lending
  hours, to make farming slow.
- Receipts signed by the head and the requesting node; the coordinator only
  credits what both sign.
- Random replay of a request on a trusted node at temperature 0, comparing
  the top tokens (not bitwise, hardware differs). Repeated mismatches
  reduce a node's reputation and then its share.
- A central ledger is enough while we run the coordinator. A blockchain or
  another decentralized ledger only pays off if we give up running it; that
  decision waits until the pool has real outside users.

## Decisions

- 2026-11-20. Host budget is a per-host setting, 50% of memory by default.
- 2026-11-20. Weights stay resident while the node is online. Unload on idle
  can come later as a host option.
- 2026-11-20. Product traffic may use the open pool for non-sensitive tasks.
  Each request carries a `pool` field (`trusted` or `open`); the coordinator
  routes `trusted` only over our own nodes and defaults to `trusted` when the
  field is missing.

## Open decisions

- Credit rules: free quota for new users, exchange rate between tokens served
  and tokens spent.
- Prior art to study before P3: Petals (open swarm of layer servers with
  failover) and exo (dynamic Apple Silicon clusters).

## Tasks

| Id | Module | Title | Status |
|----|--------|-------|--------|
| POOL1 | shared | Pool crate: catalog, placement, identity, protocol | done |
| POOL2 | coordinator | Pool hub with signed sessions, generations and routes | done |
| POOL3 | client | Node pool mode: budget, engine supervisor, model store | done |
| POOL4 | client | Local OpenAI-compatible endpoint on loopback | done |
| POOL5 | inference | Two Macs over the LAN, then the RTX 4060 | todo |
| POOL6 | coordinator | `pool` field (`trusted`, `open`) on routes | todo |
| POOL7 | shared | Qwen3.8-27B catalog entry with verified hashes | todo |
| POOL8 | coordinator | Credit ledger and anti-cheat design (deferred to P4) | deferred |

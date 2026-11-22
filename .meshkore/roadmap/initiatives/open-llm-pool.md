---
title: "Open LLM pool at llm.meshkore.com"
slug: open-llm-pool
status: active
owner: meshkore-llm agent
created: 2026-11-20
updated: 2026-11-22
modules: [coordinator, pool-hub, client, shared, inference]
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

## Where we stand (2026-11-22)

Live:

- **Hub:** https://llm.meshkore.com, tenant `hyverk-pool-hub` of Fly app
  `meshkore-agents-host`, release v42.
- **Site:** dashboard with a clusters table, `/try` demo, FAQ, agent docs
  and `llms.txt`, linked with https://meshkore.com/llm.
- **Model mirror:** R2 bucket `meshkore-data` at `data.meshkore.com`,
  with an `r2.dev` fallback.
- **Desktop app:** 0.1.1 dmg for macOS arm64, unsigned.

Built and measured on one machine:

- Several clusters of the fixed model `qwen3.6-27b-q8` (POOL16). Four nodes
  formed two clusters, and when a member of one died the other kept
  serving.
- Workers seed weights from their own GGUF (POOL13). About 90% of a
  worker's share loads locally; tensors under 10 MiB still cross the link.
- Direct node-to-node iroh QUIC links, with the hub as fallback relay
  (POOL20). Measured `path=direct` with 0 relay bytes, and 36 tok/s on
  `/try`.
- Fast-fail first part (POOL19): 10 s ping, 30 s idle timeout.

Not yet proven:

- No measurement over the internet with two machines. 2 nodes are online
  but only 1 lends (about 24.7 GB), and the model needs about 33 GB, so no
  cluster is serving. The second Mac (on a corporate network) must install
  app 0.1.1 and turn lending on.
- No credits, no signed installer, no Windows installer.

## Pending, in priority order

1. **POOL18** (blocked on the second Mac lending). Two Macs over the
   internet. Record tok/s and the path, direct or relay. Report host RSS to
   the Meshkore session.
2. **POOL22** (blocked on POOL18). Keep llama.cpp RPC, or move to a stage
   pipeline.
3. **POOL19** (active). Per-node health with cooldown.
4. **POOL14** (blocked on a Developer ID certificate from the operator).
   Needs:
   - a signed, notarized dmg;
   - a Windows installer;
   - in-app updates.
5. **POOL21**: latency-budget planner.
6. **POOL23**: workers download only their layer range.
7. **End-to-end encrypted request path** from consumer to head, authorized
   by the hub. Not a task file yet.
8. **POOL8**: credits, contribute to earn.
9. **POOL6, POOL12, POOL15.**
10. **Windows box (RTX 4060)** joins after the two Macs work.
11. **Rename** the remaining "Hyverk" names. The list is in the
    [handoff](../../docs/handoff/2026-11-22.md).

## History of the current state (2026-11-21)


Pool mode (phase 1) runs next to the legacy path:

- `shared/pool` holds the model catalog, the placement rules (strongest
  model that fits, fewest machines, budget-sized layer shares, hysteresis
  before upgrades), Ed25519 node identity with signed requests, and the wire
  protocol (v2).
- `server/pool-hub` is the pool hub, its own crate and binary
  (`hyverk-pool-hub`): signed node sessions, generations that start workers
  first and the head last, a cooldown for nodes that fail, a signed route
  endpoint, relay links between nodes, public stats with SSE, and the site
  (dashboard, `llms.txt`, Markdown docs). The coordinator mounts the same
  routes for local runs.
- `hyverk-node` with `[node.pool] enabled = true` measures its budget,
  supervises `llama-server` and `ggml-rpc-server` at low priority, finds or
  downloads the GGUF with sha256 checks, and serves the OpenAI-compatible
  endpoint on `127.0.0.1`. Lending can be paused and the budget changed at
  runtime without a restart. Engines listen on loopback only; traffic
  between nodes goes through signed hub links, so members can sit on
  different networks behind NAT (POOL9).
- Measured on one M5 Pro, Qwen3.6-35B-A3B Q4_K_M split over two nodes: 49
  to 52 tok/s direct, 40 to 41 tok/s through the relay. These runs share one
  GPU and have no network latency; a real WAN adds the round trip to the hub
  on every RPC call of every token, so expect less. See the Measured section
  of [model tiers](../../docs/architecture/model-tiers.md). Runbook:
  `scripts/POOL.md`; public docs in `server/pool-hub/site/docs/`.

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
user's program --> 127.0.0.1:17080 (node app on the user's computer)
                    | OpenAI-compatible /v1/chat/completions, SSE stream
                    | signed route lookup, then an API link to the head
                    v
                  Pool hub at llm.meshkore.com (one Fly machine)
                    | node sessions, plan, link authorization, relay,
                    | public stats, dashboard and docs
                    v
          head ------ link ------ worker ------ link ------ worker
          llama-server            ggml-rpc-server           ggml-rpc-server
          (loopback)              (loopback)                (loopback)

  every link: node --TLS WebSocket--> hub <--TLS WebSocket-- node
```

This replaces the 2026-11-20 sketch (Cloudflare Worker control plane plus a
Fly coordinator, direct node-to-node data plane). Reasons are in Decisions.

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
- **One provider: Fly.** The hub holds a WebSocket per node and the plan in
  memory, relays links, and serves the site, all from one Rust binary on one
  machine. Cloudflare only keeps the DNS record of meshkore.com.
- **No accounts.** The node identity key is the only credential, created on
  first run. Docs are Markdown on the site so an agent can join without a
  human filling in anything.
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
- **Tools and MCP** run in the node app on the user's side. An MCP server in
  the node (POOL12) lets an autonomous agent use the pool and manage
  lending with tools; the hub exposes no MCP, since that would be a public
  API.

## Node app

One daemon, two ways to run it.

- **Core in Rust.** `hyverk-node` already is a Rust binary: one small
  executable per platform, low memory of its own, no runtime to install. It
  supervises the stage engine (llama.cpp / ggml), applies the host budget,
  talks to the control plane and serves the local endpoint. The source stays
  readable with module docs and a short architecture page per crate.
- **From source:** `hyverk-node pool` with no config (defaults to the public
  hub), or `config.toml` for every key.
- **Desktop app (POOL14, built):** `client/tray`, a Tauri shell with the
  node as a sidecar and llama.cpp b12606 as resources. Menu bar on macOS,
  notification area on Windows: status of the machine and the pool, lend
  on or off, share 25/50/75/90%, dashboard, node log, start at login,
  quit. Lending stays off until the user switches it on. Still to come:
  sleep until a time, credits balance.

Distribution (2026-11-21, details in POOL14):

- **macOS.** Developer ID signed and notarized `.dmg`, downloaded from our
  site. The Mac App Store needs the App Sandbox and reviews against 2.4.2
  (no unrelated background processes, which lending compute is close to),
  so it is a later try with a sandboxed variant, not the launch channel.
- **Windows.** Signed NSIS setup and `.msi` from our site; the same `.msi`
  or `.exe` can go to the Microsoft Store as a Win32 app. Engines ship in the
  package because Store policy forbids downloading code.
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

**P2. Public hub and desktop app.** Hub on Fly at `llm.meshkore.com` with
node identity, relay links for nodes behind NAT, TLS from every node to the
hub, abuse limits, live dashboard and agent docs (POOL9 to POOL11). Local
OpenAI-compatible endpoint in `hyverk-node` (done). MCP in the node
(POOL12). Tauri tray app for macOS and Windows, signed and notarized.
Credits move to P4.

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
| Pool hub: sessions, plan, route, abuse limits | One Fly machine | Holds a WebSocket per node and the live plan in memory |
| Relay links between nodes | Same machine | llama.cpp RPC has no authentication or encryption; wrapping it in signed TLS WebSockets to the hub keeps engines off the internet and crosses NAT |
| Dashboard, `llms.txt`, Markdown docs | Same machine, compiled into the binary | One provider, one deploy |
| DNS for `llm.meshkore.com` | Cloudflare zone of meshkore.com, DNS only | The zone already lives there |
| Credit ledger | Not built (P4) | See Trust and credits |

The relay puts the hub in the per-token path, which the 2026-11-20 plan
wanted to avoid. It is the price of NAT traversal and of never exposing an
engine. `transport = "direct"` remains for machines on one trusted LAN, and
an own stage engine with authenticated peer links (P3) can take the hub back
out of the path.

## Security

The open pool assumes hostile nodes and callers after free compute. Built
(POOL9), and documented publicly in `site/docs/security.md`:

- Identity is an Ed25519 key. Hello signs a challenge; every HTTP call signs
  method, path with query, timestamp, nonce and body hash. Two-minute
  window, nonce replay cache. Only admitted, connected nodes can route or
  open links.
- Engines bind to loopback. The local API refuses non-loopback `Host` and
  `Origin`.
- Links are authorized against the current plan: RPC only from the head to a
  member, API only from a node to the head, both for the current
  generation. The accepting node checks role and generation again.
- The head generates the engine key and keeps it. Its gate serves only the
  two completion endpoints, caps `max_tokens` at 16384 and bodies at 8 MB.
- Limits: 8 nodes per IP, 5000 nodes, 2 link opens per second per node
  with bursts of 40, 4 API links per node, 64 KiB control messages, 4 MiB
  link frames, validated hello fields.
- Models only from the node's own catalog, size and sha256 checked.

Open: prompts are visible to the head and to the hub (TLS ends at the hub,
not end to end); no verification of results; free keys allow many
identities; use is not tied to lending until credits exist; one hub is one
point of failure.

## Trust and credits (deferred)

Not designed yet, on purpose, until the pool runs in public. The site has a
notice (`site/docs/credits.md`): nothing is earned or charged today, lending
will earn in proportion to the tokens a machine helps produce, no cash
value is promised. The threats to cover before any credit is worth
something:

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

Short records in `context/decisions/`.

- 2026-11-20. Host budget is a per-host setting, 50% of memory by default.
- 2026-11-20. Weights stay resident while the node is online. Unload on idle
  can come later as a host option.
- 2026-11-20. Product traffic may use the open pool for non-sensitive tasks.
  Each request carries a `pool` field (`trusted` or `open`); the coordinator
  routes `trusted` only over our own nodes and defaults to `trusted` when the
  field is missing.
- 2026-11-21. Fly is the only provider: hub, relay and site in one binary on
  one machine. Replaces the Cloudflare Worker control plane of the
  2026-11-20 sketch; Workers cannot hold the per-node sessions or relay
  RPC, and one provider is one deploy.
- 2026-11-21. Machines may be on different networks. All node-to-node
  traffic goes through hub links by default; direct RPC only when both ends
  opt in on a trusted LAN.
- 2026-11-21. No registration. The node key is the identity; docs are
  Markdown for agents (`/llms.txt`).
- 2026-11-21. MCP lives in the node, not the hub (POOL12).
- 2026-11-21. The pool pins the official llama.cpp release b12606 instead of
  a source commit, so desktop packages, agents and servers run the same
  build without compiling it.
- 2026-11-21. An installed app does not lend until its owner says so; the
  command line keeps `--lend` for agents and servers.

- 2026-11-22. The hub is a tenant of `meshkore-agents-host` rather than
  its own Fly app: $0 extra at 50 to 100 requests a day. Weights never
  cross it (POOL13); nodes download from the source or from our R2 mirror.

## Open decisions

- Credit rules: free quota for new users, exchange rate between tokens served
  and tokens spent.
- Prior art reviewed 2026-11-22: [prior-art.md](../../docs/architecture/prior-art.md)
  (Mesh LLM and Parallax are the closest).

## Tasks

| Id | Module | Title | Status |
|----|--------|-------|--------|
| POOL1 | shared | Pool crate: catalog, placement, identity, protocol | done |
| POOL2 | coordinator | Pool hub with signed sessions, generations and routes | done |
| POOL3 | client | Node pool mode: budget, engine supervisor, model store | done |
| POOL4 | client | Local OpenAI-compatible endpoint on loopback | done |
| POOL5 | inference | Two Macs over the LAN, then the RTX 4060 | backlog (LAN variant; superseded for now by POOL18) |
| POOL6 | coordinator | `pool` field (`trusted`, `open`) on routes | backlog |
| POOL7 | shared | Qwen3.8-27B catalog entry with verified hashes | backlog (pool is fixed on qwen3.6-27b-q8) |
| POOL8 | coordinator | Credit ledger and anti-cheat design (deferred to P4) | backlog (credits, P4) |
| POOL9 | pool-hub | Pool over the internet: hub relay links, engines on loopback | done |
| POOL10 | pool-hub | Public site: live dashboard and Markdown docs for agents | done |
| POOL11 | pool-hub | Hub on Fly at llm.meshkore.com | done (tenant of agents-host, v42) |
| POOL12 | client | MCP server in the node for autonomous agents | backlog |
| POOL13 | client | Load worker weights from the local GGUF instead of the relay; R2 mirror | done (~90% of the share local; small tensors still relayed) |
| POOL14 | client | Desktop app and installers for macOS and Windows | blocked (macOS 0.1.1 dmg unsigned; needs Developer ID cert from the operator; Windows installer not built) |
| POOL15 | pool-hub | Refuse nodes on another llama.cpp build | backlog |
| POOL16 | coordinator | Several clusters of the fixed model; split when one can hold two copies | done |
| POOL17 | pool-hub | Try-it page, FAQ, CORS for meshkore.com, MeshKore LLM branding | done |
| POOL18 | inference | Two machines over the internet, path labeled (direct or relay) | blocked (only one Mac lends; second Mac must lend with app 0.1.1) |
| POOL19 | coordinator | Fast fail: per-node health, short reconnect timeout | active (10 s ping, 30 s idle; per-node health cooldown left) |
| POOL20 | client | Direct node-to-node links (iroh QUIC), hub as fallback relay | done (local; WAN to measure) |
| POOL21 | coordinator | Latency-budget planner for the number of stages | backlog |
| POOL22 | inference | Decide whether to replace RPC with a stage pipeline, after POOL18 | blocked (waits for POOL18 numbers) |
| POOL23 | client | Workers download only their layer range (HTTP ranges from R2) | backlog |

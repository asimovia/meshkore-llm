---
title: "Open LLM pool at llm.meshkore.com"
slug: open-llm-pool
status: active
owner: meshkore-llm agent
created: 2026-11-20
updated: 2026-11-27
modules: [coordinator, pool-hub, client, shared, inference]
---

# Open LLM pool at llm.meshkore.com


Model ladder (which model next, and when): `model-ladder.md`.

## Main objective (since 2026-11-24): set, not to be reopened

**A pool of 2–3 consumer machines (for example two 48 GB Apple Silicon
Macs and an 8 GB CUDA PC) runs, in parallel, one model that none of them
can hold alone, as fast as possible.**

- Every task in this initiative serves this objective. No parallel or
  opposite directions, and the objective is not asked again.
- Speed comes from everything we know: our own measurements, Mesh LLM
  (stage pipeline, latency planner), Parallax (layer allocation, routing),
  Petals, exo, prima.cpp, distributed-llama ([prior-art](../../docs/architecture/prior-art.md)).
- Order: first the pool fully working on today's code, tuned to the
  connected machines; then speed work (POOL22 stage pipeline, POOL21
  planner, no swap on any host, direct links).
- A single machine never serves a copy: the model is one none of them
  holds alone (decision 2026-11-23-pool-minimum-model).
- Every machine adds or stays out. The pool will
  grow with machines of every kind; a slow or small one is welcome if it
  adds even 2 %, and must never be the bottleneck of a copy. Placement
  measures each node's real stage speed and link, keeps one that slows a
  copy out of it (reserve, or a smaller job), and lets it back in when it
  helps. If it benefits us it goes in; if it drags us down it stops.

## Goal

Serve the most capable open-weight reasoning model that the connected
machines can hold, to the people who contribute those machines, without
making any host slow for its owner.

The pool answers general tasks with one input and one output: classify an
email as spam, summarize a text, draft a travel plan. Code generation is not
the target. Our own product is the first client.

There are two ways in, both paid in credits and never in money: the node
app on your own computer (it lends, earns credits and exposes a local
endpoint), and the MeshKore agent `meshkore-llm` (decision
2026-11-26-network-is-one-agent), where a new identity gets a 50,000-credit
welcome package once. Anyone can run the node from source or
install the desktop app. As the pool grows, the model
moves up the [model ladder](model-ladder.md);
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
6. **Credits only.** Requests are paid with credits earned by lending, plus a
   one-time welcome package. Credits are never bought or sold.
7. **Licenses.** The model's license must allow a free shared service. Our
   own code's license is pending; until then it is "public code".
8. **Open source.** Everything needed to run a node, a coordinator or the
   control plane is in this repository.

## Current state (2026-11-27)

Cold start: `context/overview.md`, then the handoffs in `docs/handoff/`.

- **Serving:** Qwen3.8-Flash-Next 125B-A6B UD-IQ3_XXS, one copy across the
  three machines (head on the Mac with most free memory, the other Mac a
  worker, the worker PC on GPU only). ~1.5–2.5 tok/s; first word ~5 s on `/try`.
- **Hub:** v87 on `meshkore-agents-host` (llm.meshkore.com), from llm main
  4c58394. Session grace 10 min; no self-imposed load, queue or download limits.
- **Node:** 0.1.32 on all three machines, signed and notarized, self-updating
  (canary-first releases, W1).
- **Credits:** POOL46 + POOL47 live: welcome package, wallets, our consumer
  keys spend from our wallet with overdraft.
- **Agent:** `meshkore-llm` registered, heartbeat from the hub, found by the
  Oracle; directory "online" flag still 0.
- **Web:** meshkore.com 0.8.1 (`/llm`, header, FAQ, agent reference);
  monitor v5 at llm.meshkore.com shows only what the hub counts, no
  hostnames.
- **Consumers:** internal MeshKore agents use the pool through issued keys.

## Pending, in priority order

1. **Speed** (main objective): measure with the pool idle after 0.1.32;
   no swap on any host (a Mac was measured swapping 15/16 GB); worker PC
   hop ~200–350 ms/token with no VRAM spill (find why); POOL22 stage pipeline,
   POOL21 planner.
2. **POOL48:** a worker restart must not kill the head (llama.cpp limit);
   until then node releases go out in one quiet window.
3. **Q3_K_XL:** finish mirroring shards to R2, free disk on the Macs, add it
   to the catalog and switch the hub to it.
4. **4th machine** joins with `curl -fsSL https://llm.meshkore.com/install.sh | sh`.
5. **Wallet** on the second Mac (`ctl wallet` with the app binary path).
6. **Directory online flag** for `meshkore-llm`, the way the greeter does it.
7. **License** for `asimovia/meshkore-llm`.

## Starting pool

| Machine | Memory | Role today |
|---------|--------|-----------|
| Head-capable Mac (Apple Silicon) | 48 GB unified | head or worker |
| Second Mac (Apple Silicon, managed network) | 48 GB unified | head or worker |
| Worker PC: Windows, RTX 4060, Ryzen 5 5600X | 8 GB VRAM, 32 GB RAM | worker, GPU only (`RAM=off`) |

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

  RPC links: direct iroh QUIC between nodes (POOL20) when hole punching works;
  otherwise node --TLS WebSocket--> hub <--TLS WebSocket-- node
```

- **Entry points.** A node's local API (`127.0.0.1:17080`), the hub front
  door for our keyed consumers, and the agent skills of `meshkore-llm`. All
  are paid in credits and end at the current head.
- **One copy, placed by the hub.** The hub pins one model and spreads it over
  every lending machine (`SPREAD=on`, `FILL_PCT=85`, `RAM=off` on CUDA). The
  head goes where the owner's work leaves most free memory.
- **Workers load from their own GGUF** (R2 mirror, sha256 checked), with the
  llama.cpp RPC weight cache; only small tensors cross the link.
- **Nodes update themselves** from signed manifests, one at a time, never
  mid-request; releases go canary first (W1).
- **One provider for compute: Fly** (hub tenant of `meshkore-agents-host`);
  Cloudflare keeps DNS and the R2 mirror.
- **No accounts.** The node key is the identity; docs are Markdown so an
  agent can join with no human filling in anything.

## Node app

One daemon, two ways to run it: `hyverk-node pool` from source, or the
desktop app (`client/tray`, Tauri, node as sidecar, llama.cpp b12606 as
resources) on macOS and Windows. Lending stays off in an installed app until
the owner switches it on; agents and servers use `--lend`.

Distribution: Developer ID signed and notarized `.dmg` and a Windows
installer from `data.meshkore.com`, plus `install.sh` / `install.ps1` for
agents. Not in the Mac App Store (sandbox and no self-update) nor, for now,
the Microsoft Store (possible as a Win32 app). Phones are not nodes.

## Where each part runs

| Part | Host |
|------|------|
| Hub: sessions, placement, links, relay, credits ledger, front door, agent, monitor, docs | Fly `meshkore-agents-host`, tenant `hyverk-pool-hub` (:8090) |
| iroh relay for nodes | Same host, tenant `pool-relay` |
| Model mirror and release files | Cloudflare R2 `meshkore-data` → `data.meshkore.com` |
| DNS for `llm.meshkore.com` | Cloudflare zone of meshkore.com |
| Engines | Each node, loopback only |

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
not end to end, POOL24); no verification of results (POOL8); one hub is one
point of failure.

## Trust and credits

Built (POOL46, POOL47; decisions 2026-11-26-network-is-one-agent and
2026-11-26-credits-wallet). Handoff: `docs/handoff/credits-wallet.md`.

- Central ledger in the hub. 1 credit = 1 token; input and output count.
- Machines earn for the tokens they help serve (input included by default).
- A new identity gets 50,000 credits once, limited by network and node key.
- Wallets `mkw_…` (Ed25519) gather several nodes and keys; merge is the only
  move; nothing is bought or sold. Our two consumer keys have overdraft.
- Still open: spot-check verification of results and node reputation (POOL8).

## Decisions

One file per decision in `context/decisions/`. The ones that shape the pool
today: hub tenant of agents-host, R2 model mirror, pool minimum (2 machines),
own network infrastructure, hub front door, the network is one MeshKore
agent, credits wallet.

## Open decisions

- Result verification and node reputation (POOL8).
- Prior art reviewed 2026-11-22: [prior-art.md](../../docs/architecture/prior-art.md)
  (Mesh LLM and Parallax are the closest).

## Tasks

Status and next step live in each task file (`modules/<module>/tasks/`).

| Id | Module | Title | Status |
|----|--------|-------|--------|
| POOL1 | shared | Pool crate: catalog, placement, identity, protocol | done |
| POOL2 | coordinator | Pool hub with signed sessions, generations and routes | done |
| POOL3 | client | Node pool mode: budget, engine supervisor, model store | done |
| POOL4 | client | Local OpenAI-compatible endpoint on loopback | done |
| POOL5 | inference | Two Macs over the LAN, then the CUDA PC | cancelled |
| POOL6 | coordinator | `pool` field (`trusted`, `open`) on routes | cancelled |
| POOL7 | shared | Qwen3.8-27B catalog entry with verified hashes | cancelled |
| POOL8 | coordinator | Credit ledger and anti-cheat design | cancelled |
| POOL9 | pool-hub | Pool over the internet: hub relay links, engines on loopback | done |
| POOL10 | pool-hub | Public site: live dashboard and Markdown docs for agents | done |
| POOL11 | pool-hub | Hub on Fly at llm.meshkore.com | done |
| POOL12 | client | MCP server in the node for autonomous agents | cancelled |
| POOL13 | client | Load worker weights from the local GGUF instead of the relay | done |
| POOL14 | client | Desktop app and installers for macOS and Windows | done |
| POOL15 | pool-hub | Refuse nodes on another llama.cpp build | backlog |
| POOL16 | coordinator | Several clusters of the fixed model; split when one can hold two copies | done |
| POOL17 | pool-hub | Try-it page, FAQ, CORS for meshkore.com, MeshKore LLM branding | done |
| POOL18 | inference | Two machines over the internet, path labeled (direct or relay) | done |
| POOL19 | coordinator | Fast fail: per-node health, short reconnect timeout | done |
| POOL20 | client | Direct node-to-node links (iroh QUIC), hub as fallback relay | done |
| POOL21 | coordinator | Latency-budget planner for the number of stages | done |
| POOL22 | inference | Decide whether to replace RPC with a stage pipeline, after POOL18 | done |
| POOL23 | client | Workers download only their layer range (after Mesh LLM's layer packages) | backlog |
| POOL24 | client | End-to-end encrypted request path from consumer to head | backlog |
| POOL25 | client | Pause lending on battery or Low Power Mode | done |
| POOL26 | client | Pool minimum is the 35B-A3B Q8 on two machines; nodes manage their disk | done |
| POOL27 | client | Our own relay, no third-party network services; safe downloads on managed networks | done |
| POOL28 | client | Lend system RAM next to the GPU (CUDA/Vulkan machines) | done |
| POOL41 | coordinator | Qwen3.8-Flash-Next 125B on the three machines: split GGUFs, spread placement, stable copy | done |
| POOL43 | client | Every node keeps itself current, unattended | done |
| POOL44 | client | A node built from source rebuilds itself from our signed releases | done |
| POOL47 | coordinator | One credits wallet shared by several daemons: binding, merge, rotation | done |
| POOL48 | inference | A worker that restarts does not take its head down | todo |
| REL0124 | client | Node release 0.1.24 | done |
| REL0125 | client | Node release 0.1.25 | done |
| REL0126 | client | Node release 0.1.26 | done |
| REL0127 | client | Node release 0.1.27 | done |
| REL0128 | client | Node release 0.1.28 | done |
| REL0129 | client | Node release 0.1.29 | done |
| REL0130 | client | Node release 0.1.30 | done |
| REL0131 | client | Node release 0.1.31 | done |
| REL0132 | client | Node release 0.1.32 | done |

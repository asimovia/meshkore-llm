# Hyverk

Distributed network for training and serving open-source coding models. Contributors donate compute (CPU/GPU) to collectively fine-tune and serve a shared LLM.

This repository is a **demo / source** tree. There is no required hosted coordinator: run locally, or deploy the stack on any host you choose.

## Architecture

```
Contributors (Mac/Windows/Linux)     Coordinator (your host)
┌──────────────┐                     ┌──────────────────┐
│  GPU Client  │◄──── WebSocket ────►│  Orchestrator    │
│  LoRA Train  │     + HTTP API      │  Task Router     │
│  Inference   │                     │  Dashboard       │
└──────────────┘                     │  Dataset Store   │
┌──────────────┐                     │  Training Mgmt   │
│  CPU Client  │◄──── WebSocket ────►│                  │
│  Synthesis   │                     └──────────────────┘
│  Training    │
└──────────────┘
```

**Coordinator** — Hub you run yourself (LAN or cloud). Manages nodes, training shards, inference routing, and the dashboard.

**Clients** — Run on contributor machines. Connect to the coordinator and contribute compute for training, synthesis, or inference.

## Model

- **Base**: Qwen2.5-Coder-7B-Instruct (7.6B params, 28 layers)
- **Fine-tuning**: Layer-sharded LoRA (rank 16, ~14M trainable params)
- **Inference**: llama.cpp — Metal (Mac) / CUDA (NVIDIA) / CPU fallback
- **Format**: GGUF Q4_K_M (4.4GB) for inference, safetensors for training

## Quick Start

### macOS / Linux

```bash
git clone https://github.com/asimovia/meshkore-llm.git
cd meshkore-llm
bash deploy/setup.sh
```

### Windows

```powershell
git clone https://github.com/asimovia/meshkore-llm.git
cd meshkore-llm
powershell -ExecutionPolicy Bypass -File deploy\setup.ps1
```

### Requirements

| | macOS | Windows | Linux |
|---|---|---|---|
| Rust | ✓ | ✓ + MSVC Build Tools | ✓ |
| CMake | `brew install cmake` | `winget install cmake` | `apt install cmake` |
| GPU | Metal (automatic) | CUDA Toolkit | CUDA Toolkit |

### Run (local cluster)

```bash
bash scripts/prepare-model.sh          # once, on the coordinator host
bash scripts/run-coordinator-local.sh  # HTTP :17000
# on each GPU Mac:
bash scripts/run-node-local.sh http://<coordinator-lan-ip>:17000
```

See `scripts/LOCAL_CLUSTER.md`. Optional: `HYVERK_API_KEY` gates `POST /api/v1/ws-inference`.

### Run (legacy single binary)

```bash
./target/release/hyverk --config ~/.hyverk/config.toml --mode node
```

### Hyverk-node (WS client for distributed inference / training)

```bash
cargo build --release -p hyverk-node
HYVERK_CONFIG=./config.toml ./target/release/hyverk-node
```

Use a **gitignored** `config.toml` with `coordinator_url`, `node.name`, and `hardware_info` (see **Config** below).

### LLM pool

With `[node.pool] enabled = true`, `hyverk-node` lends a share of its memory
(50% by default) and the pool hub serves the strongest catalog model that
fits, split across machines with llama.cpp RPC. Engines listen on loopback;
traffic between machines goes through signed links relayed by the hub, so
members can be on different networks. Each machine calls the model on
`http://127.0.0.1:17080/v1/chat/completions`. No accounts: a node is an
Ed25519 key created on first run.

`hyverk-node pool` starts a node with no config file. The desktop app in
`client/tray` (macOS menu bar, Windows tray) bundles the node and the pinned
llama.cpp build; `scripts/package-macos.sh` and `scripts/package-windows.ps1`
build its installers.

The hub (`server/pool-hub`) also serves a live dashboard and Markdown docs
written for agents (`site/llms.txt`, `site/docs/`). Runbook:
`scripts/POOL.md`.

#### Benchmark: the pool as a text classifier (2026-11-24)

Use case: decide whether a public forum post is worth answering. Each post
goes with a ~6,400-character relevance rubric (about 1,960 input tokens in
all); the model returns JSON with a 0-10 score, the reason and the matching
topic. Score 9 or more makes the post a candidate. Thirty real posts with
known scores, one at a time, streamed, temperature 0, thinking off, against
a large hosted reasoning model as reference; a second strong model judged
the disagreements.

Pool: Qwen3.6 35B-A3B Q6_K on two 48 GB Apple Silicon Macs (an RTX 4060 PC
lending as standby).

| | Baseline | Node 0.1.11 | Hosted reference |
|---|---|---|---|
| Valid JSON at first try | 30/30 | 30/30 | 30/30 |
| Output speed (median) | 2.1 tok/s | 9.0 tok/s (8.2-12.1) | — |
| First token (median) | 26 s | 7 s | — |
| Time per post (median / max) | 70 / 460 s | 16.5 / 21 s | 10 / 19 s |
| Dropped or cut streams | 6 / 2 | 0 / 0 | — |

- Quality was the same in every version: score within ±1 of the reference
  in 22-24 of 30, same candidate decision in 24/30, same topic in 15/15.
  The pool is a little stricter (bias -0.4 to -0.5) and uses ~82 output
  tokens per answer. In the 8 strong disagreements the judge sided with
  the pool in 6, with the reference in 1, one tie.
- The speed-up came from the head keeping its weights resident
  (`--load-mode none`) and a host freed from memory pressure.
- Open: first token still ~7 s although ~1,700 of the ~1,960 input tokens
  hit the prompt cache; thinking-on requests were cut mid-stream.

## MeshKore Standard

This repo adopts the [MeshKore Standard](https://meshkore.com/standard) for agentic collaboration:

- Public cluster identity: `.meshkore/public/cluster.yaml`
- Docs / tasks: `.meshkore/docs/`, `.meshkore/modules/`
- Secrets: `.meshkore/credentials/` and `.meshkore.local` (**never commit**)

```bash
MESHKORE_INVITE='https://api.meshkore.com/agents/invites/<nonce>/join' \
  MESHKORE_HUB_URL=https://api.meshkore.com \
  bash scripts/meshkore-join.sh
python3 scripts/meshkore-dump-inbox.py
```

Ask a lead for an invite URL. Spec for agents: https://api.meshkore.com/v1/standard.md

## Project Structure

```
.meshkore/         MeshKore Standard (docs, modules, public cluster.yaml)
server/
  coordinator/     Orchestrator: HTTP API, WebSocket, gRPC, dashboard
  pool-hub/        LLM pool hub: node sessions, relay links, stats, site
  rag/             Knowledge base (BM25 + SQLite)
  sandbox/         Code verification (compile check)

client/
  node/            Connects to coordinator, trains, infers
  tray/            Desktop app for the LLM pool (Tauri, node as sidecar)
  inference/       llama.cpp wrapper (Metal / CUDA / CPU)
  cli/             Unified CLI entry point
  desktop/         Electron desktop UI

shared/
  core/            Config, errors
  pool/            LLM pool: catalog, placement, node identity, wire protocol
  proto/           gRPC protobuf definitions
  comms/           WebSocket protocol messages
  training/        LoRA fine-tuning (candle)
  synthesis/       Data generation via LLM APIs

inference/         Python: layer-parallel forward pass (runtime)
training/          Python: LoRA training + adapter merge (runtime)
proto/             .proto source files
scripts/           Local cluster + MeshKore helpers
```

## API

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/health` | GET | Health check |
| `/api/v1/nodes` | GET | Connected nodes |
| `/api/v1/cluster/status` | GET | Inference cluster state |
| `/api/v1/inference` | POST | Submit inference task |
| `/api/v1/inference/{id}` | GET | Poll task result |
| `/api/v1/ws-inference` | POST | Distributed inference via WebSocket chain |
| `/api/v1/dataset/stats` | GET | Training dataset statistics |
| `/api/v1/layer-training/rounds` | GET | Training round status |
| `/pool/v1/status` | GET | Pool state: model, members, lent memory |
| `/pool/v1/stats` | GET | Public pool stats: nodes, tokens per second, capacity |
| `/pool/v1/events` | GET | The same stats as server-sent events |
| `/pool/v1/ws` | GET | Pool node session (signed, WebSocket) |
| `/pool/v1/link` | GET | Signed byte link between two nodes, relayed |
| `/pool/v1/route` | POST | Current head for a signed node request |

The pool routes are also served on their own by `hyverk-pool-hub`; the
full protocol is in `server/pool-hub/site/docs/protocol.md`.

## Config

```toml
mode = "node"

[node]
name = "my-machine"
coordinator_url = "http://127.0.0.1:17000"
models_dir = "~/.hyverk/models"
max_concurrent_tasks = 2
hardware_info = "Apple M4 Max, Metal GPU"

[synthesis]
enabled = true

[[synthesis.providers]]
name = "groq"
api_key = "gsk_..."
model = "llama-3.3-70b-versatile"
```

## License

Source-available under the Sustainable Use License 1.0: see [LICENSE.md](LICENSE.md).
Free for personal use, for research and teaching, and inside your own company. Commercial
exploitation needs an agreement with MeshKore.

llama.cpp, shipped inside the node packages, is MIT. Each model carries its publisher's
license, named in `shared/pool/catalog.toml`.

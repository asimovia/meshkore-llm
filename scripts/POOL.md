# LLM pool, phase 1 (trusted LAN)

Machines lend part of their memory; the coordinator picks the strongest model
from `shared/pool/catalog.toml` that fits the lent memory and splits it across
the fewest machines. Each machine's own programs call the model through the
local node on `127.0.0.1`. Plan and criteria:
`.meshkore/roadmap/initiatives/open-llm-pool.md`.

llama.cpp RPC has no authentication. Run phase 1 only on a network you trust
(home LAN, Tailscale, WireGuard).

## 1. Build llama.cpp with RPC

Every node needs `llama-server` and `ggml-rpc-server`. Package builds
(Homebrew) usually ship without RPC.

```bash
git clone https://github.com/ggml-org/llama.cpp ~/.hyverk/src/llama.cpp
cd ~/.hyverk/src/llama.cpp
cmake -B build -DGGML_RPC=ON -DLLAMA_CURL=OFF   # adds -DGGML_CUDA=ON on NVIDIA
cmake --build build --config Release -j --target llama-server ggml-rpc-server
```

## 2. Coordinator

Any machine of the LAN. It holds no weights.

```bash
cargo build --release -p hyverk-coordinator
bash scripts/run-coordinator-local.sh           # HTTP :17000
curl -s http://127.0.0.1:17000/pool/v1/status
```

| Variable | Default | Meaning |
|----------|---------|---------|
| `HYVERK_CATALOG` | built-in | Path to a catalog TOML that replaces the built-in one |
| `HYVERK_POOL_UPGRADE_SECS` | 600 | Stable time before moving to a better plan |
| `HYVERK_POOL_COOLDOWN_SECS` | 300 | Time a node that failed an assignment sits out |
| `HYVERK_POOL_STALL_SECS` | 900 | A generation that does not serve by then is dropped |
| `HYVERK_POOL_MAX_MEMBERS` | 8 | Upper bound of machines in one split |

A plan that stops fitting (a node leaves or stops lending) is replaced at
once, without waiting for `HYVERK_POOL_UPGRADE_SECS`.

## 3. Node

Gitignored `config.toml` on each machine:

```toml
mode = "node"

[node]
name = "studio-mac"
coordinator_url = "http://192.168.1.20:17000"
hardware_info = "Apple M4 Max, Metal GPU"

[node.pool]
enabled = true
lend = true                 # pause lending; the local endpoint keeps working
memory_fraction = 0.5       # 0.1 to 0.9 of RAM (Apple) or VRAM (CUDA)
local_api_port = 17080
rpc_port = 50052            # must be reachable from the head machine
head_port = 18200           # must be reachable from the other nodes
engine_dir = "~/.hyverk/src/llama.cpp/build/bin"
# advertise_host = "192.168.1.21"   # detected when left out
# state_dir = "~/.hyverk"           # identity key, settings, logs, models

# Optional: use a GGUF already on disk instead of downloading it.
# [node.pool.model_files]
# "Qwen3.6-35B-A3B-Q4_K_M.gguf" = "/data/gguf/Qwen3.6-35B-A3B-Q4_K_M.gguf"
```

```bash
cargo build --release -p hyverk-node
HYVERK_CONFIG=./config.toml ./target/release/hyverk-node
```

Model files are looked up, in order, in `node.pool.model_files`, under
`<state_dir>/models/<model-id>/`, and in the local Ollama blob store by
sha256. Size and sha256 are checked once and cached in `verified.json`.
Missing files are downloaded with resume.

Budget per node: Apple, `min(fraction x RAM, 75% of RAM) - 1 GiB`; NVIDIA,
`fraction x VRAM - 512 MiB`; CPU only, nothing (it can still spend).

## 4. Use it

From the same machine as the node, with any OpenAI client:

```bash
curl -s http://127.0.0.1:17080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"pool","messages":[{"role":"user","content":"Spam or ham: You won a cruise"}],"stream":true}'
```

The node signs a route request to the coordinator and forwards the call to
the current head. It listens on loopback only and rejects other Host or
Origin headers.

| Endpoint | Method | Use |
|----------|--------|-----|
| `/v1/chat/completions`, `/v1/completions` | POST | OpenAI-compatible, streaming |
| `/v1/models` | GET | Model the pool serves now |
| `/status` | GET | Node identity, budget, engine state, pool state |
| `/control/settings` | POST | `{"lending": bool, "memory_fraction": 0.5}`, persisted |

## Two nodes on one machine

Useful to check a split without a second computer: two configs with distinct
`state_dir`, `local_api_port`, `rpc_port` and `head_port`,
`advertise_host = "127.0.0.1"`, and a `memory_fraction` low enough that no
single node fits the model (0.3 on a 48 GB Mac for the 35B-A3B entry).

## Logs

`<state_dir>/logs/engine-head.log` and `engine-worker.log` hold the llama.cpp
output of each generation.

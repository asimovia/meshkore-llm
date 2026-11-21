# LLM pool runbook

Machines lend part of their memory; the hub picks the strongest model from
`shared/pool/catalog.toml` that fits the lent memory and splits it across
the fewest machines. Each machine's own programs call the model through the
local node on `127.0.0.1`. Plan and criteria:
`.meshkore/roadmap/initiatives/open-llm-pool.md`. Public docs for people
and agents joining: `server/pool-hub/site/docs/`.

Engines listen on loopback. All traffic between nodes goes through signed
links relayed by the hub, so machines can be on different networks, behind
NAT, with no open ports. On a trusted LAN, `transport = "direct"` lets the
head reach a worker's RPC server without the hub.

## 1. Build llama.cpp with RPC

Every node needs `llama-server` and `ggml-rpc-server`, at the same commit on
every member (the RPC wire format changes between versions). Package builds
(Homebrew) usually ship without RPC.

```bash
git clone https://github.com/ggml-org/llama.cpp ~/.hyverk/src/llama.cpp
cd ~/.hyverk/src/llama.cpp
git checkout 8e7862411da14d8cc342611f37e15ee05d97bfd3
cmake -B build -DGGML_RPC=ON -DLLAMA_CURL=OFF   # adds -DGGML_CUDA=ON on NVIDIA
cmake --build build --config Release -j --target llama-server ggml-rpc-server
```

## 2. Hub

The hub holds no weights. Two ways to run it:

```bash
# Hub only: pool API, relay, dashboard and docs on :8080
cargo build --release -p hyverk-pool-hub
HYVERK_HUB_BIND=0.0.0.0:8080 ./target/release/hyverk-pool-hub
curl -s http://127.0.0.1:8080/pool/v1/status

# Or inside the legacy coordinator, same routes on :17000, no site
bash scripts/run-coordinator-local.sh
```

| Variable | Default | Meaning |
|----------|---------|---------|
| `HYVERK_HUB_BIND` | `0.0.0.0:8080` | Listen address (hub binary) |
| `HYVERK_CLIENT_IP_HEADER` | unset | Header with the client address behind a proxy (`fly-client-ip` on Fly) |
| `HYVERK_CATALOG` | built-in | Path to a catalog TOML that replaces the built-in one |
| `HYVERK_POOL_UPGRADE_SECS` | 600 | Stable time before moving to a better plan |
| `HYVERK_POOL_COOLDOWN_SECS` | 300 | Time a node that failed an assignment sits out |
| `HYVERK_POOL_STALL_SECS` | 900 | A generation that does not serve by then is dropped |
| `HYVERK_POOL_MAX_MEMBERS` | 8 | Upper bound of machines in one split |
| `HYVERK_POOL_MAX_NODES` | 5000 | Nodes admitted at once |
| `HYVERK_POOL_MAX_NODES_PER_IP` | 8 | Nodes admitted from one address |
| `HYVERK_POOL_MAX_API_LINKS` | 4 | API links one node may hold open |

A plan that stops fitting (a node leaves or stops lending) is replaced at
once, without waiting for `HYVERK_POOL_UPGRADE_SECS`.

## 3. Node

Gitignored config on each machine. Every key not shown has a default.

```toml
[node]
name = "studio-mac"                          # dashboard label, 1 to 48 characters
coordinator_url = "http://192.168.1.20:8080" # the hub; https:// for a public one

[node.pool]
enabled = true
lend = true                 # pause lending; the local endpoint keeps working
memory_fraction = 0.5       # 0.1 to 0.9 of RAM (Apple) or VRAM (CUDA)
engine_dir = "~/.hyverk/src/llama.cpp/build/bin"
# local_api_port = 17080
# rpc_port = 50052          # loopback, or advertise_host with direct transport
# head_port = 18200         # loopback only
# transport = "direct"      # trusted LAN only; both ends must opt in
# advertise_host = "192.168.1.21"
# state_dir = "~/.hyverk"   # identity key, settings, logs, models

# Optional: use a GGUF already on disk instead of downloading it.
# [node.pool.model_files]
# "Qwen3.6-35B-A3B-Q4_K_M.gguf" = "/data/gguf/Qwen3.6-35B-A3B-Q4_K_M.gguf"
```

```bash
cargo build --release -p hyverk-node
HYVERK_CONFIG=./config.toml ./target/release/hyverk-node
```

A config file that does not parse stops the node with the error; a missing
file means defaults (pool mode off). The node stops its engines on SIGTERM
and Ctrl-C.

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

The node signs a route request to the hub, then sends the call to the head
over an API link (or straight to its own engine when it is the head). The
head allows only the two completion endpoints and caps `max_tokens` at
16384. The local API listens on loopback only and rejects other Host or
Origin headers.

| Endpoint | Method | Use |
|----------|--------|-----|
| `/v1/chat/completions`, `/v1/completions` | POST | OpenAI-compatible, streaming |
| `/v1/models` | GET | Model the pool serves now |
| `/status` | GET | Node identity, budget, engine state, pool state |
| `/control/settings` | POST | `{"lending": bool, "memory_fraction": 0.5}`, persisted |

## Two nodes on one machine

Useful to check a split without a second computer: two configs with distinct
`state_dir`, `local_api_port`, `rpc_port` and `head_port`, and a
`memory_fraction` low enough that no single node fits the model (0.3 on a
48 GB Mac for the 35B-A3B entry). Traffic goes through the hub links as it
would between two networks; add `transport = "direct"` and
`advertise_host = "127.0.0.1"` to both to compare.

## Logs

`<state_dir>/logs/engine-head.log` and `engine-worker.log` hold the llama.cpp
output of each generation. The dashboard of a hub binary is on `/`, the raw
feed on `/pool/v1/stats`.

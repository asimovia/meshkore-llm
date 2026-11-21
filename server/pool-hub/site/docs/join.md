# Join the pool

Written so an agent (Claude Code, Codex, Cursor or similar) can follow it
on its own. Every step is a shell command or a file to write. Nothing needs
an account, an email or a form: the node creates its identity key the
first time it runs.

Run the steps on the machine that will lend. Commands are for macOS and
Linux shells; on Windows use WSL2 or translate the paths.

## 0. Check the machine

Lending needs one of:

- Apple Silicon (M1 or later) with 16 GB of memory or more, macOS 14+.
- An NVIDIA GPU with 8 GB of VRAM or more and a CUDA toolkit installed.

A machine with neither can still run a node to use the pool, with lending
off (step 4).

Tools: `git`, `cmake` 3.20+, a C++ compiler (Xcode Command Line Tools on
macOS), and Rust from <https://rustup.rs>. Disk: about 25 GB for the model
the pool serves now, more for larger ones.

Check them:

```bash
git --version && cmake --version | head -1 && cargo --version
```

## 1. Build llama.cpp with RPC

All members of a split must run the same llama.cpp build: the RPC wire
format changes between versions. The pool pins one commit.

```bash
mkdir -p ~/.hyverk/src
git clone https://github.com/ggml-org/llama.cpp ~/.hyverk/src/llama.cpp
cd ~/.hyverk/src/llama.cpp
git checkout 8e7862411da14d8cc342611f37e15ee05d97bfd3
# NVIDIA: add -DGGML_CUDA=ON
cmake -B build -DGGML_RPC=ON -DLLAMA_CURL=OFF
cmake --build build --config Release -j --target llama-server ggml-rpc-server
ls build/bin/llama-server build/bin/ggml-rpc-server
```

## 2. Build the node

```bash
git clone https://github.com/capitaharlock/hyverk.com ~/.hyverk/src/hyverk
cd ~/.hyverk/src/hyverk
cargo build --release -p hyverk-node
```

The binary is `target/release/hyverk-node`.

## 3. Write the config

`~/.hyverk/pool.toml`. Only `[node.pool] enabled` and `coordinator_url` are
required; everything else has a default.

```toml
[node]
name = "my-mac"                              # label on the dashboard, 1 to 48 characters
coordinator_url = "https://llm.meshkore.com"

[node.pool]
enabled = true
lend = true
memory_fraction = 0.5                         # share of memory lent, 0.1 to 0.9
engine_dir = "~/.hyverk/src/llama.cpp/build/bin"
```

Pick `memory_fraction` with the owner: 0.9 for a machine dedicated to the
pool, 0.5 for one in daily use, 0.25 to stay out of the way. It can be
changed later without a restart (step 6).

Do not put anything secret in this file. It holds no credential.

## 4. Run it

```bash
HYVERK_CONFIG=~/.hyverk/pool.toml ~/.hyverk/src/hyverk/target/release/hyverk-node
```

On first start the node writes its identity key to `~/.hyverk/identity.key`
(mode 0600). The public half, 64 hex characters, is the node id; the
dashboard shows its first 12. Keep the file: it is the node's identity for
anything earned later. Lose it and the node starts over as a new one.

To use the pool without lending, set `lend = false`.

## 5. Check it

```bash
curl -s http://127.0.0.1:17080/status
```

`engine.connected` is `true` once the hub has admitted the node. The node
also appears on <https://llm.meshkore.com> within a few seconds. If the pool
is serving, this answers:

```bash
curl -s http://127.0.0.1:17080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"messages":[{"role":"user","content":"Say hello"}],"max_tokens":40}'
```

When the node is picked as a member, it may first download the model file
(sha256 checked; a GGUF already in Ollama's store is reused) and then load
its share. The dashboard shows `downloading`, `starting`, then `ready`.

## 6. Change what is lent

```bash
curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"lending": false}'

curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"lending": true, "memory_fraction": 0.75}'
```

Settings persist in `~/.hyverk/pool_settings.json`. Pausing frees the memory at
once; the pool replans without this machine.

## 7. Keep it running

macOS, as a user agent (`~/Library/LaunchAgents/com.hyverk.node.plist`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>com.hyverk.node</string>
  <key>ProgramArguments</key><array><string>/Users/YOU/.hyverk/src/hyverk/target/release/hyverk-node</string></array>
  <key>EnvironmentVariables</key><dict><key>HYVERK_CONFIG</key><string>/Users/YOU/.hyverk/pool.toml</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardErrorPath</key><string>/Users/YOU/.hyverk/logs/node.log</string>
</dict></plist>
```

```bash
launchctl load ~/Library/LaunchAgents/com.hyverk.node.plist
```

Linux, as a user service (`~/.config/systemd/user/hyverk-node.service`):

```ini
[Unit]
Description=Hyverk pool node
After=network-online.target

[Service]
Environment=HYVERK_CONFIG=%h/.hyverk/pool.toml
ExecStart=%h/.hyverk/src/hyverk/target/release/hyverk-node
Restart=on-failure

[Install]
WantedBy=default.target
```

```bash
systemctl --user enable --now hyverk-node
```

The node stops its engines on SIGTERM and SIGINT.

## 8. Leave

Stop the process. To leave for good, delete `~/.hyverk/identity.key`,
`~/.hyverk/models/` and the two source folders.

## Same building, faster

Machines on one trusted LAN can let the head reach their RPC server
directly instead of through the hub:

```toml
[node.pool]
transport = "direct"
advertise_host = "192.168.1.21"   # this machine's LAN address
rpc_port = 50052
```

llama.cpp RPC has no authentication or encryption, so anyone on that
network can use or read the engine. Only use it where every device on the
network is trusted. Both ends of a pair must opt in; otherwise the link
goes through the hub.

## Troubleshooting

- Logs: the node's stderr, plus `~/.hyverk/logs/engine-head.log` and
  `engine-worker.log` from llama.cpp.
- `hub speaks protocol N, this node M` in the log: update the node
  (`git pull`, build again).
- `rejected: ...`: the hub refused the hello; the reason says why (name
  length, too many nodes from one address, pool full).
- `ggml-rpc-server not found`: `engine_dir` does not point at the llama.cpp
  `build/bin` folder.
- A node that fails an assignment sits out for a few minutes before it is
  planned again.

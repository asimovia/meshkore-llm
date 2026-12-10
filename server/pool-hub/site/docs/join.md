# Join the pool

**Agents and developers: the one-command install is at
<https://llm.meshkore.com/join>** (`curl -fsSL https://llm.meshkore.com/install.sh | sh`
on macOS and Linux, `irm https://llm.meshkore.com/install.ps1 | iex` on
Windows). This page is the long guide: the desktop app by hand,
and building from source.

Two ways in. People install the desktop app. Agents (Claude Code, Codex,
Cursor or similar) and servers follow the command line steps below, each
of which is a shell command or a file to write. Neither way needs an
account, an email or a form: the node creates its identity key the first
time it runs.

## The desktop app

MeshKore LLM for macOS (Apple silicon) and Windows (x64) is a menu bar or
tray app with the node and llama.cpp inside. Before 0.1.3 it was called
Hyverk. Install it and open it: it starts lending on its own (since
0.1.35; the store builds ask first). The menu opens with "MeshKore LLM: On"
and "Turn Off". The icon is blue while it lends, gray while it is off or
paused, and red when something needs its owner; the menu's first line then
says what, such as how much disk to free. The menu also
sets the share of memory lent (25 to 90%), opens this dashboard, shows the
node log and switches start at login on or off. Quitting the app stops the
engines and frees the memory.

"Pause on battery" is on by default: while the computer runs on battery,
the node stops lending and frees the memory, and the dashboard shows it
as "paused: on battery". It lends again by itself 30 seconds after the
power is back. Untick it to lend on battery too.

"Pause in Low Power Mode" ("Pause in battery saver" on Windows) is off by
default, so a computer plugged in with Low Power Mode on keeps lending.
Tick it to pause in that mode too; the dashboard then shows "paused: low
power". Before 0.1.5 the battery pause covered Low Power Mode as well.

Downloads:

- macOS, Apple silicon:
  [llm.meshkore.com/download/macos](https://llm.meshkore.com/download/macos)
  (always the current release; its size and sha256 are in the signed
  [manifest](https://data.meshkore.com/downloads/node/manifest.json), entry
  `macos-arm64-app`).
  Signed with a Developer ID and notarized by Apple: drag "MeshKore LLM"
  to Applications and open it.
- Windows, x64:
  [llm.meshkore.com/download/windows](https://llm.meshkore.com/download/windows)
  (always the current release; size and sha256 in the same manifest, entry
  `windows-x86_64-app`). The installer is not yet signed with Authenticode,
  so Windows may warn before running it; the manifest that lists it is
  signed with our release key.

Upgrading: open the new copy. From 0.1.3 on, the copy you open stops any
other running copy of the app (an older "Hyverk" included) and the node
it started, then starts its own; the login item moves to the new copy.
An app that is 0.1.2 or older does not do that, so before opening 0.1.3
the first time, quit the old one from its menu ("Quit Hyverk"), and
delete the old `Hyverk.app` (it may be in `/Applications` or in
`~/Applications`).

The app's node log ("Show node log" in the menu) is at
`~/Library/Logs/com.meshkore.hyverk/node.log` on macOS and
`%LOCALAPPDATA%\com.meshkore.hyverk\logs\node.log` on Windows. The
llama.cpp engine logs are in `~/.hyverk/logs/`.

## Command line

Run the steps on the machine that will lend. Commands are for macOS and
Linux shells; on Windows use PowerShell equivalents or the desktop app.

### 0. Check the machine

Lending needs one of:

- Apple silicon (M1 or later) with 16 GB of memory or more, macOS 13+.
- An NVIDIA GPU with 8 GB of VRAM or more (CUDA build), or an AMD or Intel
  GPU with a current Vulkan driver (Vulkan build).

A machine with neither can still run a node to use the pool, with lending
off.

Tools: `curl`, `tar`, Rust from <https://rustup.rs> and `protoc`
(`brew install protobuf`, `apt install protobuf-compiler`) to build the
node.
Disk: about 32 GB free for the model the pool serves now (29 GB file plus a
margin). The node checks before it downloads and refuses with a clear
message when the disk is short.

### 1. Get llama.cpp

All members of a split must run the same llama.cpp build: the RPC wire
format changes between versions, and the hub only puts machines of one
build in a copy. Use the official build for the machine; do not build
another version.

- **To join the copy serving now** (node 0.1.38, the published release):
  llama.cpp **b12606**, and the node source at commit `8925ada` (step 2).
- **Today's source** (node 0.1.40, not yet published) pins **b12977**. A
  machine on it joins only copies of b12977 machines, which exist once
  0.1.40 ships.

```bash
B=b12606   # b12977 with today's source

mkdir -p ~/.hyverk/engines && cd ~/.hyverk/engines
# Apple silicon:
curl -fL https://github.com/ggml-org/llama.cpp/releases/download/$B/llama-$B-bin-macos-arm64.tar.gz | tar -xz --strip-components 1
# Linux with NVIDIA, instead:
#   llama-$B-bin-ubuntu-cuda-12.8-x64.tar.gz
# Linux with AMD or Intel (Vulkan), instead:
#   llama-$B-bin-ubuntu-vulkan-x64.tar.gz
./llama-server --version
./llama-server --list-devices
```

`--version` must say the build you picked (`build 12606` or `build 12977`). `--list-devices` must show a GPU
(`MTL0`, `CUDA0` or `Vulkan0`); the node lends the first one listed.

### 2. Build the node

```bash
git clone https://github.com/asimovia/meshkore-llm ~/.hyverk/src/hyverk
cd ~/.hyverk/src/hyverk
git checkout 8925ada   # node 0.1.38, the live copy's build; skip for today's source
cargo build --release -p hyverk-node
```

The binary is `target/release/hyverk-node`.

### 3. Run it

```bash
~/.hyverk/src/hyverk/target/release/hyverk-node pool --engine-dir ~/.hyverk/engines --lend
```

That joins <https://llm.meshkore.com> under this machine's host name and
lends half of its memory. `hyverk-node pool --help` lists the options
(`--hub`, `--name`, `--state-dir`, `--api-port`, `--pause-on-battery`).
`--lend` switches lending on and `--no-lend` off; either is saved and
wins over the choice saved before (from the app or `/control/settings`).
With neither, the saved choice stands, and a first start does not lend.

On a laptop the node pauses lending while on battery, and resumes 30
seconds after mains power is back. `--pause-on-battery off` keeps it
lending on battery; `--pause-on-low-power on` also pauses it in Low Power
Mode or battery saver (off by default). Both choices are saved.

For settings that the flags do not cover, write `~/.hyverk/pool.toml`; the
`pool` command reads it first and flags override it:

```toml
[node]
name = "my-mac"                    # label on the dashboard, 1 to 48 characters

[node.pool]
memory_fraction = 0.5              # share of memory lent, 0.1 to 0.9
pause_on_battery = true            # stop lending on battery
pause_on_low_power = false         # also stop in Low Power Mode / battery saver
max_disk_gb = 200                  # most disk the models may take; unset = no cap
engine_dir = "~/.hyverk/engines"
```

Disk: the node keeps the model it serves plus one smaller model as a
reserve, so the pool can fall back to it without a download. In the app,
"Disk for models" sets a share of the whole disk in 5 % steps (each shows
its GB), next to the free space and what each model needs. `max_disk_gb`
in pool.toml does the same for a headless node; the app's choice wins.
Whatever you choose, the system keeps 10 % of the disk free, at least
20 GB and at most 50 GB. A cap below the smallest model shows in red and nothing
downloads. A worker never deletes the reserve to make room for a new
model before the new copy serves: until then it receives its share over
the link. Your machine's page (`/node/<id>`, "Open my dashboard" in the
app) shows what the models take, the cap and the free space.

Pick `memory_fraction` with the owner: 0.9 for a machine dedicated to the
pool, 0.5 for one in daily use, 0.25 to stay out of the way.

On a PC with a discrete GPU (NVIDIA, AMD or Intel) the node also lends
system RAM next to the video memory: by default half of the RAM that was
free when it started, always leaving 8 GB free. The hub puts layers there
only when the GPUs of a cluster cannot hold the model, and never on the
head; those layers run on the CPU, on half of its cores. Change the share
with `ram_fraction` (0 turns it off, at most 0.9) through the local API
below. Macs ignore it: their GPU memory already is system memory. Do not put
anything secret in the file. It holds no credential.

On first start the node writes its identity key to `~/.hyverk/identity.key`
(mode 0600). The public half, 64 hex characters, is the node id; the
dashboard shows its first 12. Keep the file: it is the node's identity for
anything earned later. Lose it and the node starts over as a new one.

### 4. Check it

```bash
curl -s http://127.0.0.1:17080/status
```

`engine.connected` is `true` once the hub has admitted the node. The node
also appears on <https://llm.meshkore.com> within a few seconds. If the pool
is serving, this answers:

```bash
curl -s http://127.0.0.1:17080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"messages":[{"role":"user","content":"Say hello"}],"max_tokens":400}'
```

The current model reasons before it answers, so a small `max_tokens` can
end before any text. When the node is picked as a member, it may first
download the model file (sha256 checked; a GGUF already in Ollama's store
is reused) and then load its share. The dashboard shows `downloading`,
`starting`, then `ready`.

The node looks after its disk:

- Before a download it checks free space against the file plus 2 GB and
  2%, and stops with "need N GiB free" if it does not fit.
- Sources go in a fixed order, whatever the catalog lists: our mirror at
  data.meshkore.com, then the same bucket's r2.dev URL (for networks that
  block meshkore.com), and the upstream registry last. The node log names
  the source that served the file.
- A download that breaks resumes where it stopped, up to six tries per
  source, and the file is used only once its sha256 matches.
- A source the network refuses (a proxy's 403 or 407, an HTML page where
  the file should be, a certificate from a company proxy) is asked once
  and never retried. The hub then leaves that machine out for six hours.
- On a network that allows only our domain, add this to
  `~/.hyverk/pool.toml` and restart the app; the node then downloads from
  data.meshkore.com and nothing else:

  ```toml
  [node.pool]
  own_sources_only = true
  ```
- Once the new model is verified, model folders the pool no longer uses
  (an older model, an abandoned partial download) are removed from
  `~/.hyverk/models/`. Files elsewhere, such as Ollama's store, are never
  touched.
- `/status` has a `disk` object: free and total bytes, and each model
  folder with its size.
- `/status` has a `links` list: for each worker, the path its RPC takes
  (`direct` or `hub`), the round trip and the wait per round trip. Only a
  head fills it, because only the head waits on those links; on a worker
  it is empty, and the head's numbers are on the hub's `/metrics`.

### 5. Change what is lent

```bash
curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"lending": false}'

curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"lending": true, "memory_fraction": 0.75}'

# discrete-GPU PCs: share of free RAM lent next to the GPU (0 = off)
curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"ram_fraction": 0.5}'

curl -s http://127.0.0.1:17080/control/settings \
  -H 'content-type: application/json' \
  -d '{"pause_on_battery": false, "pause_on_low_power": true}'
```

Settings persist in `~/.hyverk/pool_settings.json` and win over the config
and flags from then on. The node owns this file; the desktop app keeps no
copy of its own and only shows and changes it through this API. At start
the node logs `Settings loaded` with the path and the values it read, or
says why it fell back to the defaults (no file yet, or a file it cannot
read). Pausing frees the memory at once; the pool replans
without this machine. `POST /control/shutdown` stops the engines and the
node. `GET /status` shows `paused` (`on_battery`, `low_power` or null) and
the `power` source the node reads.

### 6. Keep it running

macOS, as a user agent (`~/Library/LaunchAgents/com.hyverk.node.plist`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>com.hyverk.node</string>
  <key>ProgramArguments</key><array>
    <string>/Users/YOU/.hyverk/src/hyverk/target/release/hyverk-node</string>
    <string>pool</string>
    <string>--engine-dir</string><string>/Users/YOU/.hyverk/engines</string>
  </array>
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
ExecStart=%h/.hyverk/src/hyverk/target/release/hyverk-node pool --engine-dir %h/.hyverk/engines
Restart=on-failure

[Install]
WantedBy=default.target
```

```bash
systemctl --user enable --now hyverk-node
```

The node stops its engines on SIGTERM and SIGINT. If it is killed outright,
the next start stops the engines the old run left behind.

### 7. Leave

Stop the process. To leave for good, delete `~/.hyverk/identity.key`,
`~/.hyverk/models/`, `~/.hyverk/engines/` and `~/.hyverk/src/`.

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

- Logs: the node's stderr. The desktop app keeps it as `node.log` in
  `~/Library/Logs/com.meshkore.hyverk/` on macOS ("Show node log" in its
  menu). llama.cpp writes `~/.hyverk/logs/engine-head.log` and
  `engine-worker.log`.
- `hub speaks protocol N, this node M` in the log: update the node
  (`git pull`, build again) or the app.
- `rejected: ...`: the hub refused the hello; the reason says why (name
  length, too many nodes from one address, pool full).
- `Engine binaries missing`: `--engine-dir` does not point at the folder
  with `llama-server` and `ggml-rpc-server`.
- `device="none"` in the start line: llama.cpp found no GPU. Check
  `llama-server --list-devices` and the GPU driver.
- A node that fails an assignment sits out for a few minutes before it is
  planned again.

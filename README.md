# MeshKore LLM — client

The open part of [MeshKore LLM](https://llm.meshkore.com): the node and the
desktop app that let a machine lend part of its memory to a shared pool that
serves one open model too large for any single member.

This repository holds what runs on contributors' machines, so anyone can read
exactly what it does:

```
client/node/       hyverk-node: lends memory, runs its share of the model, local API
client/tray/       desktop app (macOS menu bar, Windows tray) bundling the node
client/desktop/    desktop web UI
shared/pool/       wire protocol, model catalog, memory budget, node identity,
                   end-to-end encryption of relayed links, signed releases
shared/proto/      shared message definitions
shared/core/       configuration and common types
shared/comms/      transport helpers
packaging/         installers and store packaging
scripts/package-*  installer builds
```

The pool hub at `llm.meshkore.com` (scheduling, placement, relays,
dashboard) is operated by MeshKore and is not part of this repository.

## Join the pool

Install the desktop app from <https://llm.meshkore.com>, or build the node:

```
cargo build --release -p hyverk-node
./target/release/hyverk-node pool
```

`hyverk-node pool` starts a node with no config file. It lends a share of
the machine's memory (50% by default); each program on the machine calls the
model on `http://127.0.0.1:17080/v1/chat/completions`. Engines listen on
loopback, and links between machines are either direct (same local network)
or relayed and end-to-end encrypted. No accounts: a node is an Ed25519 key
created on first run.

Packaging: `scripts/package-macos.sh`, `scripts/package-windows.ps1`,
`scripts/package-node.sh`.

## License

See [LICENSE.md](LICENSE.md).

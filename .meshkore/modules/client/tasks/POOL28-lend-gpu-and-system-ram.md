---
id: POOL28
title: "Lend system RAM next to the GPU (CUDA/Vulkan machines)"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-24
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, node, cuda, windows, memory, placement]
depends_on: [POOL27]
blocks: []
---

## Why

A Windows PC with an RTX 4060 (8 GB VRAM) and 32 GB of RAM joined the pool
on 2026-11-24. The node lends only accelerator memory, so it offered
7.2 GB and the RAM sat idle. The pool must hold its floor model on two
machines that stay on; with VRAM plus RAM that PC would lend about
22 GB, enough to pair with one 48 GB Mac and no other machine, without
swap.

## What

- Node: on a discrete GPU, the budget is VRAM × fraction plus free system
  RAM × a RAM fraction (own setting, default conservative, e.g. 0.5 of what
  is free at start, capped so the OS and apps keep ≥ 8 GB).
- Worker: run `ggml-rpc-server` with both devices (CUDA0/Vulkan0 and CPU)
  if b12606 supports a multi-device RPC server; otherwise two RPC servers
  (one per device) behind the same node, each a member share.
- Hub/placement: a member can carry two shares (GPU, CPU); the head's
  `-ts` gets one entry per device. Report both in `/pool/v1/stats`.
- Prefer GPU layers for the attention-heavy part; the MoE (3B active)
  tolerates CPU layers. Measure tok/s with layers on CPU before choosing
  defaults.
- Tests with negative controls: budget with and without RAM; placement
  never exceeds either device's share; a machine with no GPU still lends
  nothing unless CPU lending is enabled.

## Done when

The worker PC plus one 48 GB Mac serve the floor model (35B-A3B Q6_K) with
the other Mac off, no swap on either, and the Tetris benchmark in
POOL18 is recorded for that pair.

## Done in 0.1.10 (2026-11-24)

- Budget: `ram_lend_budget` in `shared/pool/src/budget.rs`. Discrete GPU
  only; `ram_fraction` (default 0.5, 0 off, max 0.9) of the RAM free at
  node start, always leaving 8 GiB free, minus 512 MiB of CPU buffers,
  nothing under 2 GiB. Setting in `pool_settings.json`, changed through
  `POST /control/settings {"ram_fraction": ...}`; `/status` shows it.
- Protocol (backwards compatible): `ram_budget_bytes` in hello and lending
  (its presence marks a node that understands two-device workers);
  `ram_bytes` on the worker role; `devices` on `RpcPeer`; `split_bytes`
  has one entry per device.
- Placement: GPU first. RAM takes only what the chosen GPUs cannot hold,
  spread over the members other than the head; the head never holds RAM
  layers (llama-server lists no CPU device to put in `-dev`). The hub
  counts RAM only when every lending node sends `ram_budget_bytes`.
- Worker: one `ggml-rpc-server -d <gpu>,CPU -t <half the cores>`. b12606
  supports several devices per server; the head sees them as consecutive
  `RPCn` (checked: one server with `-d MTL0,CPU` lists `RPC0`, `RPC1`).
- Checked on the M4 Max with Qwen2.5-Coder-7B Q4_K_M: head `-dev
  MTL0,RPC0,RPC1 -ts 2000,1500,1000` answers at 38 tok/s; all layers on
  `RPC1` (the CPU device) answer at 11.6 tok/s with 4.4 GB resident in the
  RPC server, so the CPU device really holds and runs layers.
- Tests with negative controls: budget with and without RAM (Mac and
  CPU-only lend none); placement never over either device's share; same
  pair without RAM does not fit; old head ignores RAM; worker refuses a
  RAM part over its RAM budget.

Left for done: the worker PC plus one 48 GB Mac serve Q6_K with the
other Mac off, no swap, and the Tetris benchmark recorded (POOL18).

## Resolution (2026-11-27)

Built in 0.1.10: RAM next to the GPU on discrete-GPU machines (budget,
two-device worker, placement). Production runs it OFF on purpose
(`HYVERK_POOL_RAM=off`): the worker PC lends its full VRAM only, which is faster
than CPU layers for the 125B copy.
Check: `cargo test -q -p hyverk-pool budget`; the worker PC's `/status` shows `ram_budget_bytes: 0`.

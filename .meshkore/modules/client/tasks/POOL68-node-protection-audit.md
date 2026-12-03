---
id: POOL68
title: "Node protection audit"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-03
tags: [trust, credits]
depends_on: []
blocks: []
---

No prompt/output logged to disk, model output never executed, every input bounded. Sandbox for llama-server (sandbox-exec / Job Object) as next phase.

## Audit, 2026-12-01

- **No content on disk.** Node and hub code log sizes, token counts and
  ids, never bodies (`git grep` of every log macro). The head's llama-server
  runs at its default level, which logs no request: a 556 KB real head log
  on a Mac holds no prompt or answer. Guard:
  `head_engine_logs_no_request_content` (engine.rs) fails if a verbose,
  log-file or slot-save flag is ever added; negative control included.
- **Model output is never executed.** The head proxies the engine's
  stream to the caller; no path hands output to a shell, an interpreter or
  a file. `--jinja` runs the model's chat template in llama.cpp's own
  template engine, not code. The only processes the node starts are its
  pinned engines, `nvidia-smi`, `pmset`, and git/cargo for source installs.
- **Inputs bounded.** Head bodies 8 MB, `max_tokens` capped and set,
  control messages 64 KiB, link frames 4 MiB, hello fields bounded.
- **Left:** a sandbox around llama-server (sandbox-exec on macOS, a Job
  Object with low integrity on Windows). Next phase.

## Phase 2, 2026-12-03: Windows engines run in a job object

- `client/node/src/pool/sandbox.rs`: every engine the node starts
  (`llama-server` head, `ggml-rpc-server` worker) is assigned to a Job
  Object right after spawn. Limits: one active process (the engine cannot
  start a shell or any other program), kill on job close (the engine dies
  with the node, even on a hard kill), die on unhandled exception, and UI
  restrictions (no clipboard, desktop, global atoms, foreign user handles,
  display or system settings, no logoff/shutdown). The jail lives inside
  `Engine` and is dropped after the process stops.
- Failure to confine is logged and not fatal: an unconfined engine serves
  as before.
- Tests (Windows only): a confined process cannot start a program
  (negative control: the same script unconfined does); dropping the jail
  kills the process. Checked by hand on a Windows worker with an 8 GB CUDA
  GPU, with the shipped b12606 binaries: confined `llama-server` lists
  `CUDA0`, confined `ggml-rpc-server -d CUDA0` listens and dies with its
  jail.
- Not confined yet: file system and network. A low-integrity token would
  break the worker's tensor cache (`-c`) and needs a writable low-IL cache
  folder first.
- Left: macOS `sandbox-exec` profile (deny process-exec except the engine,
  writes only to the logs and cache folders), tested on a Mac canary; then
  Linux (seccomp or a user namespace). Engine handover across node updates
  (POOL75 phase 2) must keep the job open or hand it over.
- Ships with the next node release (W1 canary first).


## Release (2026-12-03)

Code on main; ships with node 0.1.39 (version bumped, built and signed from the Mac) and the next hub deploy. Plan and checks: `.meshkore/context/live-state.md`, "Release 0.1.39". Close this task once the canary and the live checks pass.

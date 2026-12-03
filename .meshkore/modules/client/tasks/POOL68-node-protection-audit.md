---
id: POOL68
title: "Node protection audit"
status: in_progress
priority: high
owner: llm
category: client
initiative: pool-trust-and-balance
created: 2026-12-01
updated: 2026-12-01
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

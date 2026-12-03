---
id: POOL29
title: "Hub front door: keyed chat API, FIFO queue, honest 503, never lose an accepted request"
status: done
priority: critical
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, production]
depends_on: [POOL16]
blocks: []
---

## Why

Clients send requests to the cloud hub and get answers back, without knowing whether one cluster or a thousand machines serve them. Today requests enter through a node's loopback endpoint and `/try` is a rate-limited demo.

## What

- `POST /pool/v1/chat/completions` (OpenAI-compatible, streaming and not), authorised by API keys the operator issues (no anonymous use; decision 2026-11-25-hub-front-door).
- Admission: when no cluster serves, answer 503 at once with `Retry-After` and a clear message; nothing is queued while the pool is down.
- Queue: a FIFO per model in the hub, bounded (size and wait), dispatched to clusters by free slots (`parallel` per head). Three at once go one, two, three.
- An accepted request is always answered: if its cluster fails before the first byte, it is re-sent to another cluster or to the reformed one; if it fails mid-stream, the client gets a clean error event (the stream cannot be replayed). A client that disconnects frees its slot and is cancelled at the head.
- Generalise `demo.rs` (the hub already opens API links to heads); `/try` becomes a thin caller of it.

## Done when

Tests cover: 503 when down (no queue), FIFO order under load, re-dispatch on head failure before first byte, cancel on client disconnect; an internal consumer runs through the hub with a key.

## Done 2026-11-25 (hub v59, `ca7c590`)

Live checks: no key / bad key → 401; key → 200 at 9.6 tok/s; three streamed
requests at once → two run in the two engine slots, the third waits its turn
and is answered; none lost. First key issued to an internal consumer (the raw key stays in the
cluster's private credentials folder; only its sha256 is in api-keys.txt).
Rule added: an answer never exposes the head's local model file path; the
engine serves the model under `--alias` (0.1.13). Left: a live 503 check
with the pool down belongs to the POOL30 chaos run.

## Resolution (2026-11-27)

Built: keyed chat API, FIFO queue, honest 503, re-dispatch before the
first byte. Live on hub v87; the internal keys are bound to the shared wallet (POOL47).
Check: `cargo test -q -p hyverk-pool-hub front`.

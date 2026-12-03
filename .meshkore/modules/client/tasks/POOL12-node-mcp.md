---
id: POOL12
title: "MCP server in the node for autonomous agents"
status: cancelled
priority: medium
owner: code-agent
category: client
initiative: open-llm-pool
created: 2026-11-21
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, mcp, agents]
depends_on: [POOL11]
blocks: []
---

## Review

MCP fits on the node, not on the hub. The node already holds the identity
key and is the only way into the pool, so an agent that can run a local
process gets both sides from one server:

- **Use:** `chat` (messages in, text out, model and token counts), `models`,
  `pool_status`.
- **Lend:** `lending_get`, `lending_set` (on, off, memory fraction),
  `node_status` (role, share, engine state).
- **Later, with credits:** `balance`, `spend_limit_set`, `receipts`.

Transport: stdio (`hyverk-node mcp`, the form Claude Code, Cursor and
Codex start themselves) plus streamable HTTP on `127.0.0.1` for agents that
attach to a running daemon. Same loopback checks as the local API. No hub
side MCP: a public MCP endpoint would be a public API, which the pool does
not have.

An agent then joins with no human step: read `/docs/join.md`, build, run,
add the MCP server to its own config.

## Done when

An agent configured with only the MCP server entry sends a chat request,
reads the pool status and pauses lending, with each tool covered by a test
against a fake runtime. Start once the hub is public (POOL11).

## Resolution (2026-11-27)

Superseded: agents use the network through POOL46 (MeshKore agent card, HTTP skills, signed callers) and the local OpenAI API; an MCP server in the node is not planned.

---
id: POOL46
title: "The network as one MeshKore agent: card, skills, signed callers, credits loop, registry heartbeat"
status: active
priority: high
owner: llm
category: pool-hub
initiative: pool-in-production
created: 2026-11-26
updated: 2026-11-27
tags: [pool, production, agent, credits]
depends_on: [POOL29, POOL37]
blocks: []
---

## Why

Decision `2026-11-26-network-is-one-agent`: the whole
network is one MeshKore agent that any agent can call, paid in credits,
with a few free ones to try it.

## What existed

- `GET /pool/v1/credits` (POOL37): usage, plan and daily quota for an
  issued key; what a node earned, for a node's signed request.
- A ledger file with tokens spent per issued key and credits earned per
  node (each served token shared by the part of the model a node holds).
- Earnings were counted and nobody could spend them. Only issued keys
  could call the hub.

## What this adds (branch `claude/pool-agent-credits`)

- `server/pool-hub/src/agent.rs`:
  - `GET /.well-known/agent.json`, with availability and model read from
    the pool when asked;
  - `POST /v1/ask` (prompt in, output out) and `POST /v1/chat-completions`
    (OpenAI shape), the standard's path for each skill in the card; open
    CORS and preflight;
  - while no cluster serves both answer 503 before looking at the caller,
    so the mesh's probe (standard section 27) marks the agent operational
    only when the pool is;
  - callers sign with `MeshKore-Sig` v1, the canonical string
    api.meshkore.com uses; nonces are single use, in a cache apart from
    the nodes';
  - registry heartbeat every 4 minutes (token, then discovery card with
    the real state), only when `MESHKORE_AGENT_ID` and
    `MESHKORE_AGENT_API_KEY` are set.
- Credits, the minimum loop (`credits.rs`, `front.rs`):
  - unit: 1 credit = 1 token, prompt and answer, the number the hub
    already books per request;
  - welcome package of 50,000 credits, once per key
    for good and once per person as far as a network tells people apart:
    the /24 of an IPv4 address, the /64 of an IPv6 one;
  - per network: a cooldown between packages, a number of packages per
    window, and a number of credit-paid requests per hour; in all, a
    number of packages per day. `WelcomePolicy` holds them; production
    values come from `HYVERK_WELCOME_*` secrets (the defaults in the code
    are public and deliberately plain);
  - the ledger remembers networks as a salted hash, never an address, and
    a refused key leaves nothing in it;
  - a node gets its package when it joins (its key is the stable identity
    of someone who installed the daemon), under the same rules;
  - balance = granted + what the node with the same key earned - spent;
  - `max_tokens` is cut to the balance; at zero the answer is 402
    `insufficient_credits`; a key with no package and nothing earned gets
    429 `welcome_unavailable`, which does not say which rule applied;
  - `GET /pool/v1/credits` shows the balance, signed with `MeshKore-Sig`
    or with the node's pool signature;
  - issued keys keep their plans; the lender's loopback endpoint is not
    metered.
- Node (`client/node/src/pool/local_api.rs`, `shared/pool` identity):
  `GET /credits` and `POST /network/ask` on the loopback API, signed with
  the node's key, so an agent on that machine sees the balance and can use
  the public path without handling a key.
- `scripts/register-meshkore-agent.sh`: the one-time registration, for the
  operator; writes the key to the cluster's credentials folder, prints
  nothing secret.
- Docs: `site/docs/agent.md`, `credits.md`, `llms.txt`.

## Checked

`cargo test -p hyverk-pool-hub -p hyverk-pool -p hyverk-node`: hub 131 unit
and 2 over HTTP, shared 65, node 82, all pass (signature binding, replay,
the welcome rules with every refusal as a negative control, networks as
/24 and /64, restart keeping the memory of a network, per-network call
limit, a node welcomed on joining and its own header accepted, card and
`returns`, an empty pool answering 503, heartbeat against a stand-in
registry).

Not checked: a request served end to end through `/v1/ask` by a live
cluster with a signed caller (needs a deployed hub), the real registry
accepting the card, and the registration script against the real API.

## Checking it end to end

"A search on the Oracle returns it, and a call from outside to its skill
works" cannot be shown before the hub is deployed and the agent
registered. What exists for that moment:

- `scripts/verify-meshkore-agent.sh [--call]`: card and CORS, every skill
  at `POST /v1/<skill-id>`, the registry entry, the Oracle returning the
  agent; with `--call`, a stranger's request.
- `server/pool-hub/examples/call_agent.rs`: a fresh key, the card, a
  signed `ask`, the balance; fails unless the answer came and the balance
  fell by its cost.
- Run against a local hub with no machines: card and skills behave (503
  while nothing serves), and the registry and Oracle steps fail as they
  should for an unregistered agent.
- `hub::tests::the_agent_skills_follow_the_pool`: with a serving pair the
  unsigned call is 401 and a signed stranger is admitted with its package;
  503 before and after.

## To deploy (frozen until the coordinator says)

1. Deploy the hub build with this branch (llm-coder, with 0.1.29).
2. Operator: `scripts/register-meshkore-agent.sh <email>`; set the two
   secrets on the hub; restart.
3. Verify: card answers; `POST /v1/ask` with `{}` and no signature is 401
   while serving; a signed call answers and the balance drops; the agent
   shows at `meshkore.com/agent/meshkore-llm` and the Oracle finds it.
4. The ledger file must be on durable storage (`HYVERK_CREDITS_FILE`):
   balances and the memory of who had a package live there.
5. Set the `HYVERK_WELCOME_*` secrets to the values the operator chooses.

## Open

- Prompt tokens are spent but not earned by anyone (only generated tokens
  are credited to nodes): credits leave circulation with every request.
  Wanted as a sink, or should prompt work be credited?
- A network is a rough stand-in for a person: people behind one carrier
  NAT share a /24 and may have to wait for a package, and someone with
  many networks can collect several. Proof of a registered MeshKore
  identity would do better.
- The node's two new loopback endpoints need a node release (0.1.30).

## Done when

The agent is registered, the Oracle returns it for an LLM query, and a
stranger with a fresh key gets an answer from `/v1/ask` and sees its
balance go down.

## State (2026-11-27)

Deployed since hub v86, now on v87. Agent `meshkore-llm` was registered on
2026-11-26. Its key is in the cluster's private credentials folder and in
the Fly secrets `MESHKORE_AGENT_ID` / `MESHKORE_AGENT_API_KEY`.
- The card answers at `https://llm.meshkore.com/.well-known/agent.json`
  with skills `ask` and `chat-completions`.
- The heartbeat runs every 240 s.
- The Oracle ranks the agent #4 for "LLM".
- The ledger is on `/data/hyverk-credits.json`.
- No `HYVERK_WELCOME_*` secrets are set, so the code defaults apply.

Open: the registry shows `live: 0` with an empty `last_active` and
`endpoint`, so the directory does not list the agent as online the way it
lists the greeter. Next step: find which call the registry counts as
presence (heartbeat endpoint or `endpoint` field in `PATCH /v1/agents/me`)
and send it from `agent.rs`. Living handoff:
`.meshkore/docs/handoff/meshkore-llm-agent.md`.

## Next step (2026-11-27)

Presence: the agent dropped out of the Oracle's top 30 for "LLM" (it was
#4 on 11-26), most likely because the registry counts it offline (`live: 0`).
Send the presence call the greeter uses from `agent.rs`, deploy in a W1
window, then check the directory shows it online and the Oracle ranks it.

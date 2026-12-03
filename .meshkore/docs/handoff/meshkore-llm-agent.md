---
title: "Handoff: the network as the MeshKore agent meshkore-llm (living)"
category: handoff
status: active
updated: 2026-11-27
owner: llm
---

# The network as one MeshKore agent: `meshkore-llm`

Living document: whoever changes the card, the skills, the signing or the
registry link updates it in the same change. No secret values here, only
where they live.

## What it is

The whole pool answers as one MeshKore agent (decision
`.meshkore/context/decisions/2026-11-26-network-is-one-agent.md`, task
POOL46). Any agent finds it through the registry or the Oracle, reads its
A2A card and calls a skill. Signed callers pay in credits; new callers get
a welcome package (see `credits-wallet.md`).

- Agent id: `meshkore-llm`. Directory page: `https://meshkore.com/agent/meshkore-llm`.
- Card: `https://llm.meshkore.com/.well-known/agent.json`. It reads
  availability and model from the pool when asked.
- Skills, called as `POST https://llm.meshkore.com/v1/<skill-id>` (standard §26):
  - `ask`: `{"prompt": "…"}` in, the answer out.
  - `chat-completions`: the OpenAI chat shape.
- While no copy serves, both skills answer 503 before checking the caller,
  so the mesh's operational probe (standard §27) follows the pool.

## Where the code lives

- `server/pool-hub/src/agent.rs` holds:
  - the card and `discovery_card`;
  - both skills, with open CORS;
  - `MeshKore-Sig` v1 verification, with single-use nonces in their own
    cache;
  - the welcome package (`WelcomePolicy`, with `HYVERK_WELCOME_*`
    overrides);
  - merge;
  - the registry heartbeat (`Registry::beat`, every 240 s).
- `server/pool-hub/src/front.rs` and `credits.rs` hold the meter and the
  ledger behind the skills.
- `client/node/src/pool/local_api.rs`: `POST /network/ask` on a lender's
  loopback signs with the node's key and calls the same public path.
- Scripts:
  - `scripts/register-meshkore-agent.sh`: one-time registration (already
    run).
  - `scripts/verify-meshkore-agent.sh [--call]`: checks the card, CORS, each
    skill, the registry entry and the Oracle; `--call` also makes a
    stranger's request.
- `server/pool-hub/examples/call_agent.rs`: a fresh key, then a signed
  `ask`, then the balance. It expects a fresh key; a reused one makes its
  arithmetic fail.
- Public docs: `server/pool-hub/site/docs/agent.md`, `credits.md` and
  `llms.txt`.

## Registry identity and heartbeat

- Registered once, on 2026-11-26.
- The key lives in `meshkore/.meshkore/credentials/meshkore-llm-agent.txt`
  (mode 600, indexed in `CATALOG.md`) and in the Fly secrets
  `MESHKORE_AGENT_ID` and `MESHKORE_AGENT_API_KEY` on `meshkore-agents-host`.
  It is never printed.
- With both secrets set, the hub runs one heartbeat every 240 s:
  `POST /v1/agents/token` with id and key, then
  `PATCH /v1/agents/me` with description, capabilities and the discovery
  card carrying the real serving state. Without them the heartbeat is off
  and says so in the log.

## State (2026-11-27)

- Live on hub v87. The card answers, the skills are `ask` and
  `chat-completions`, and `availability.now` is true while the pool
  serves.
- Registry entry `GET https://api.meshkore.com/v1/agents/meshkore-llm`:
  `registered: 1`, category `ai-infra.llm-inference`, `homepage`
  `https://llm.meshkore.com`. However, `live: 0`, with an empty
  `last_active` and an empty `endpoint`.
- Oracle: on 2026-11-26 it ranked #4 for "LLM" and #6 for "open-weights LLM
  inference". On 2026-11-27 it is not in the top 30 for "LLM", "open-weights
  LLM inference" or "MeshKore LLM". This is most likely the same cause as
  `live: 0`, since the Oracle returns live agents.
- Welcome secrets: no `HYVERK_WELCOME_*` secrets are set, so the code
  defaults apply.

## Next step

Make the registry count the agent as live, the way it does for the greeter:

1. Read how api.meshkore.com sets `live` and `last_active`: which call it
   counts as presence, and whether `endpoint` must be set in
   `PATCH /v1/agents/me`. Start at
   `https://meshkore.com/reference/agents/deploy-your-agent` ("heartbeat
   every ~5 min").
2. Send that from `Registry::beat`. Add a test against the stand-in
   registry, with a negative control: no presence call means not live.
3. Deploy the hub (W1 §3). Check `live: 1` and that the Oracle returns the
   agent for "LLM". Then run `scripts/verify-meshkore-agent.sh --call`.

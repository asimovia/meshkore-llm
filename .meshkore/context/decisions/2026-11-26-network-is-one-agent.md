---
title: The whole network is one MeshKore agent, paid in credits
updated: 2026-11-26
---

# The whole network is one MeshKore agent, paid in credits

- Status: accepted (2026-11-26). Amends 2026-11-25-hub-front-door ("no
  anonymous access") and criterion 6 of open-llm-pool ("contributors only").
- The whole network is one MeshKore agent; any agent can call it.
- Individual nodes are not agents. The agent is the service: one card, one
  URL, whichever machines hold the model answer.
- Payment is in credits, never money, tokens or crypto. A new caller gets a
  few free credits to try it.
- Who may call the hub now:
  - a key we issue (unchanged: our own systems free, others with a daily
    quota);
  - any caller that signs with its own Ed25519 key (`MeshKore-Sig`), paying
    with its credit balance. The key is the account.
- A machine that lends keeps its loopback endpoint, free for its owner.
- Still true: nothing is stored, and the hub and the head can read a
  request while it runs.
- Welcome package: 50,000 credits,
  1 credit = 1 token of prompt or answer, about thirty to forty requests
  like ours (measured on the hub: some 1,150 prompt and 150 answer tokens
  each). Once per person, not per key: filtered by network (/24, /64) and
  by the node's key where there is a daemon. The limits that would help
  someone farm packages are set as hub secrets and written down nowhere
  public.
- Onboarding is autonomous: the agent prompt installs the daemon, the node
  joins, gets its key and its package, and lending earns by itself.
- Still open: whether prompt tokens should be credited to anyone, and
  everything in `docs/architecture/credits-ledger.md` about a ledger others
  can verify.

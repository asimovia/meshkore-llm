---
title: One credits wallet shared by several daemons
updated: 2026-11-26
---

# One credits wallet shared by several daemons

- Status: **accepted** (2026-11-26): option B, merge only, localhost
  free. Task POOL47.
- Settled on approval:
  - The pool's own wallet secret lives only in the cluster's credentials
    folder. Internal consumer keys are bound to that wallet in the hub and
    have no free tier; at zero balance those consumers fall back to their
    secondary LLM provider, as they do when the pool is down.
  - A request is charged prompt plus answer. Machines are credited for the
    prompt tokens too, not only the answer, so serving earns what it
    charges.
  - No low-balance alert (built and removed).

## What is proposed

- A **wallet** is an Ed25519 key pair. Its public key is its name. No
  account, no email, as with everything else in the pool.
- A **daemon keeps its own id** (its node key) and keeps earning as today.
  What it earns goes to the wallet named in its settings. With no wallet
  set, the wallet is the node's own key: exactly today's behaviour, so
  nothing breaks and nobody has to do anything.
- **Several daemons can name the same wallet**: several machines of one
  owner earn into one balance.
- A daemon needs only the wallet's **public** key to earn into it.
  Receiving needs no permission. The wallet's secret stays wherever its
  owner spends from; it is not copied to every machine.
- **Spending** is charged to the wallet that signs the request
  (`MeshKore-Sig`), which is how a caller is already identified on the
  POOL46 branch: the signer's key is the account.
- **Changing the wallet**: the owner edits the daemon's setting. From then
  on that daemon earns into the new wallet. What it earned before stays in
  the old one.
- **Transfers**: the source wallet signs "move N credits to wallet W".
  Only earned credits move; welcome credits never do.

## Three points settled on approval

1. **Transfers change what a credit is.** Everything public says credits
   "cannot be bought, sold or moved". A credit that can be moved to any
   wallet can be sold outside the pool, whatever we say. Two honest ways
   out: (a) no free transfers, only "merge": a wallet moves **all** it
   earned into another and retires, which covers changing wallet and
   consolidating machines but not paying someone; (b) free transfers of
   earned credits, and we stop saying they cannot be moved. Recommended:
   (a) now. **Settled: (a), merge only.**
2. **Localhost.** The brief says spending on localhost is charged to a
   wallet. The decision of 2026-11-26 says a lender's own machine uses the
   model free. They cannot both hold. The hub also cannot meter it today:
   a local request goes from the node to the head over a link and the hub
   never sees its tokens. Recommended: keep it free; charging it needs the
   head to report usage per requesting node (new protocol work).
   **Settled: free.**
3. **Issued API keys.** Our own keys are free and stay so. A metered key
   could be tied to a wallet (one more field in the key file) instead of a
   daily quota. Recommended: leave issued keys as they are; wallets are for
   signed callers. **Settled: internal keys are bound to the pool's own
   wallet (see Status).**

## Abuse and safety

- **Welcome package**: stays one per person, decided by network and key as
  on POOL46. It is given to the wallet, once per wallet, and a network
  that already had one gets no second by making another wallet. Ten
  daemons on one wallet get one package. Welcome credits cannot be
  transferred or merged, so farming packages on many networks does not
  pile up in one wallet.
- **Spending order**: welcome credits are spent first, earned ones after,
  so what remains transferable is only what was earned.
- **Earning into someone else's wallet** is allowed and harmless: it is a
  gift of real work.
- **Rebinding** a daemon is limited to once per period, so earnings cannot
  be sprayed across wallets to dodge a limit.
- **Signed and single use**: a transfer or merge carries the source
  wallet's signature over source, destination, amount, time and a nonce,
  with the replay rules requests already have.
- **Rotation**: "merge into the new wallet", signed by the old key, moves
  everything earned and marks the old wallet retired; the daemons are then
  pointed at the new one.
- **Loss of the wallet's secret**: the credits in it can no longer be
  spent, and nobody can recover them (there is no account to appeal to).
  The daemons can be pointed at a new wallet and keep earning. This must
  be said plainly where the wallet is created.
- **Theft of the secret**: the thief can spend and merge. Same as any key.
  Keeping the secret off the lending machines (they only need the public
  key) is the main protection, and the reason for that design.
- **A daemon that should spend from the shared wallet** (its local
  `/network/ask`) without holding the secret: later, the wallet signs a
  permission for that node key with a daily cap, revocable. Not in the
  first step.

## How it fits what exists

- `credits.rs` today: `nodes[node_id]` (earned, per machine), `keys[...]`
  (spent, per holder), `accounts[pubkey]` (welcome grant), and
  `balance(pubkey) = granted + nodes[pubkey].credits - spent`.
- With wallets: `nodes[node_id]` stays as the per-machine figure the
  monitor shows. New: `bindings[node_id] = wallet`, and per wallet
  `earned`, `merged_in`, `merged_out`. `credit()` adds a member's share to
  its node entry and to its bound wallet.
  `balance(wallet) = welcome + earned + merged_in - merged_out - spent`.
- Migration is nil: a node with no binding is bound to itself, which gives
  the same numbers as today.
- The MeshKore agent is unchanged: the caller's key is its wallet. The
  card keeps saying one credit is one token.
- The node's `hello` gains one optional field (the wallet's public key);
  older nodes simply omit it.

## Options considered

| | What | Verdict |
|---|---|---|
| A | Today: each node key is its own account; add transfers | Covers "at least transfer" and nothing else; three machines mean three balances and constant moving |
| B | Wallet named by public key in each daemon; merge instead of free transfer | **Recommended.** One balance for many machines, secret off the machines, no migration |
| C | B plus free transfers of earned credits | Works; makes credits tradable in practice. Rejected (point 1) |
| D | Copy one node key to every machine | Breaks the pool: two machines with one id replace each other's session |
| E | Hub-side accounts with a login | Against "no accounts"; a database of people |
| F | An on-chain token | Against "never tokens or crypto" (2026-11-26) |

## Scope of B

- Hub: bindings and wallet balances in the ledger, credit to the bound
  wallet, rebinding limit, merge endpoint with signature and replay check,
  balance view, tests with negative controls.
- Node: `wallet` setting (file, CLI flag, tray menu), field in `hello`,
  `/credits` showing machine and wallet. Needs a node release.
- Monitor and docs: a wallet line per machine without exposing who shares
  a wallet (sharing links machines to one owner: show it only to the
  owner).
- C on top of B: transfer endpoint and the change of public wording.
- Permission for a daemon to spend from the shared wallet: later.

## Privacy note

Machines that share a wallet are visibly the same owner to the hub. The
public monitor must not publish wallet ids next to machines.

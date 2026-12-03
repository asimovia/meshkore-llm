---
id: POOL47
title: "One credits wallet shared by several daemons: binding, merge, rotation"
status: done
priority: medium
owner: llm
category: coordinator
initiative: open-llm-pool
created: 2026-11-26
updated: 2026-11-27
tags: [pool, credits, wallet]
depends_on: [POOL46]
blocks: []
---

## Why

Daemons keep their own ids and earn; what they earn is received and spent
from one key pair that can be set as the same on every daemon. The user can
change it, or at least transfer the credits.

## Decided (2026-11-26)

1. Option B: merge only.
2. Localhost stays free for a lender.
3. Our internal issued keys are bound to our wallet; other keys stay on
   quotas.
4. Machines are credited prompt tokens as well as generated ones (now the
   default; `HYVERK_EARN_PROMPT=0` returns to generated only). Reason, kept
   as a test (`crediting_the_prompt_is_what_makes_a_closed_loop_break_even`):
   with answers only, three machines serving our own traffic earn a ninth
   of what that traffic spends.
5. No low-balance alert. At zero a bound key gets 402 and the consumer
   falls back to its other provider, as when the pool is down.

## Design (option B)

- Ledger: `bindings[node_id] = wallet`, per-wallet earned / merged in /
  merged out; a node with no binding is bound to itself (no migration).
- Hub: credit a member's share to its bound wallet; limit rebinding; a
  signed, single-use merge; welcome credits never move and are spent first.
- Node: `wallet` setting (file, flag, tray), optional field in `hello`,
  `/credits` showing machine and wallet.
- Monitor: never publish which machines share a wallet.

## Built

- Ledger (`credits.rs`): `bindings` (node to wallet, with a daily limit on
  changing), `wallets` (earned by named machines, charged by bound keys,
  merged in and out, retired into), `balance` over all of it; a machine's
  own figure stays whole for the monitor. No migration: a node that names
  nothing earns into its own key as before.
- Issued keys bound to a wallet: `wallet=mkw_<hex>` on the key's line.
  The key identifies, the wallet pays, the free tier is gone for that key,
  and at zero the answer is 402. `GET /pool/v1/credits` with such a key
  shows the wallet's balance and what each of its machines earned.
- `POST /pool/v1/credits/merge`, signed by the source wallet, single use.
- The hub refuses to start with a wallet secret (`mkwsec_`) in its
  environment or key file. The node refuses a secret as its wallet setting.
- Node: `wallet` in `pool.toml`, `--wallet`, `HYVERK_WALLET`; sent in the
  hello; shown in `/status`. Welcome package goes to the wallet, once.
  Node 0.1.31 and later has `ctl wallet` (it saves the setting and rejoins,
  no restart).
- `examples/wallet.rs`: `new` (writes the secret 0600, never overwrites,
  prints only the public id), `id`, `balance`, `merge`.

## Overdraft for internal consumers

Our own consumers must never be blocked by the wallet. A bound key whose
line also carries `overdraft` is served with its wallet at zero or below,
with no cap on the answer; the debt is in the balance and the wallet's
later earnings pay it down. Any other bound key still gets 402 at zero.
Key file line shape:
`<internal-key-name> <hash> internal wallet=mkw_<wallet-id> overdraft`

## Tests

`cargo test -p hyverk-pool-hub -p hyverk-pool -p hyverk-node`: hub 141 and
2 over HTTP, shared 65, node 83. Negative controls: an unbound key charges
no wallet; a machine naming no wallet earns only for itself; a bound key
with an empty wallet is refused and the same key unbound is not; a secret
in the key file, the environment or the node's setting is caught; a merge
unsigned, replayed, into itself or into a retired wallet is refused; a
second machine on a wallet brings no second welcome package; a rebinding
inside the wait is refused.

## Done when

Our machines earn into one wallet set by its public key on each; a
request signed by that wallet spends from it; changing a daemon's wallet
moves its future earnings; a merge signed by the old wallet moves what it
earned; a replayed or unsigned merge is refused; a second wallet from the
same network gets no second welcome package.

## State (2026-11-27)

Live since hub v85/v86 and node 0.1.31.
- `server/pool-hub/api-keys.txt` binds the internal keys to the shared
  wallet with `overdraft`; they keep serving in overdraft.
- The wallet is set on every pool machine.
- The wallet secret lives only in the cluster's private credentials
  folder, never in Fly or any environment.

Check it with `GET /pool/v1/credits` using a bound key; it shows the
wallet's balance and what each machine earned. Living handoff:
`.meshkore/docs/handoff/credits-wallet.md`.

Not part of this task: an owner view of the wallet in the monitor
(privacy: no wallet ids next to machines in public).

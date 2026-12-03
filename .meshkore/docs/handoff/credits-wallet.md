---
title: "Handoff: credits and the shared wallet (living)"
category: handoff
status: active
updated: 2026-11-27
owner: llm
---

# Credits and the shared wallet

Living document: whoever changes the ledger, the key file or a machine's
wallet updates it in the same change. No secret values here, only where
they live.

## What it is

The hub keeps one ledger of credits. 1 credit = 1 token, prompt plus
answer.
- **Lenders earn.** Every token a copy processes is shared among its
  machines in proportion to the part of the model each holds.
- **Callers spend.** A caller is either an issued key or a signed MeshKore
  agent.

Nothing is money: credits are never bought or sold, and the only way to
move them is a merge between two wallets.

Our own setup (POOL47): every machine earns into **one wallet**, and our
two internal consumer keys spend from it with **overdraft**, so they are
never stopped.

## Where the code lives

- `server/pool-hub/src/credits.rs` is the ledger:
  - accounts, welcome packages, quotas;
  - `bindings` (node → wallet, with a once-a-day change limit);
  - `wallets` (earned, merged in and out, retired);
  - `balance`.
  It is persisted as JSON in `HYVERK_CREDITS_FILE`, which in production is
  `/data/hyverk-credits.json` on the agents-host volume and survives
  deploys.
- `server/pool-hub/src/front.rs` handles the issued keys. Each line of
  `server/pool-hub/api-keys.txt` is `name <sha256 of key> <plan> [daily=N]
  [wallet=mkw_…] [overdraft]`, with plan `internal`, `metered` or `demo`.
  The front door also serves `GET /pool/v1/credits`.
- `server/pool-hub/src/agent.rs` covers the signed callers (`MeshKore-Sig`
  v1), the welcome package and `POST /pool/v1/credits/merge`, which must be
  signed by the source wallet and can be used once.
- `client/node/src/pool/local_api.rs` and `ctl.rs` on the node:
  - `GET /credits` and `POST /network/ask` on `127.0.0.1:17080`, signed
    with the node's key;
  - `hyverk-node ctl wallet mkw_…`, which saves `<state>/wallet` and
    rejoins the hub without a restart (0.1.31+).
- `server/pool-hub/examples/wallet.rs` has `new`, `id`, `balance` and
  `merge`. `new` writes the secret with mode 0600, never overwrites it and
  prints only the public id.
- Public docs: `server/pool-hub/site/docs/credits.md` and `agent.md`.

## Rules in force

- Merge only. Localhost is free for a lender.
- Prompt tokens are credited to lenders as well as answer tokens
  (`HYVERK_EARN_PROMPT=0` would turn that off). A closed loop breaks even
  only this way; a test holds that.
- A bound key with `overdraft` is served at zero or below: the debt shows
  in the balance and later earnings pay it down. Any other bound key gets
  402 at zero.
- There is no low-balance alert, by design.
- The hub refuses to start with a wallet secret (`mkwsec_`) in its
  environment or key file. The node refuses a secret as its wallet setting.
- The public monitor never shows which machines share a wallet.

## Our wallet

- Public id: recorded in the private credentials index (`CATALOG.md`), not
  here.
- Secret: only in `meshkore/.meshkore/credentials/llm-wallet.secret`
  (indexed in `CATALOG.md`). It never goes into Fly, an environment
  variable or a repo.
- Bound keys: the two internal consumer keys in `api-keys.txt`, both
  `internal wallet=<id> overdraft`.
- Machines that earn into it: all three pool machines (bound from 0.1.31),
  with `ctl wallet` confirmed in each `/status`.

In overdraft, requests are still served, as intended.

## Operating it

- Balance and per-machine earnings: `GET https://llm.meshkore.com/pool/v1/credits`
  with either bound key (`Authorization: Bearer …`). The keys are with
  their consumers; the hub only holds their hashes.
- Set or change a machine's wallet: `hyverk-node ctl wallet mkw_…`. On a
  Mac the binary is `/Applications/MeshKore LLM.app/Contents/MacOS/hyverk-node`
  (it is not on PATH). Changing is allowed once a day.
- Bind a new key: add its line to `api-keys.txt`, commit, and deploy the
  hub (W1 §3).
- Move credits to a new wallet: `cargo run -p hyverk-pool-hub --example wallet -- merge …`,
  signed with the old wallet's secret, on a machine that holds it.

## State

POOL47 and POOL46 are in review and live on hub v87 with node 0.1.32 on
all three machines. Tests: `cargo test -q -p hyverk-pool-hub credits`
(17 tests, with negative controls for unbound keys, empty wallets,
secrets, replayed merges and a second welcome package).

## Next step

- The coordinator reviews POOL47 and moves it to done.
- Monitor (POOL42's owner): show the owner's view, earned by the three
  against spent, from `GET /pool/v1/credits` with a bound key. Never show
  it publicly.
- Watch whether the overdraft shrinks as the machines earn. If our own
  traffic always exceeds what the three earn, that is expected (the loop
  is our own consumption) and needs no fix.

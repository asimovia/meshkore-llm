# Credits

Credits are counted, and signed callers now spend them. Nothing here is
money: credits cannot be bought or sold, and the only move is merging a
wallet into another of your own. This page says what is
counted and where it is going.

## What the hub counts now

- **Every front-door key** has a plan. `internal` keys (MeshKore's own
  agents and projects) are free and have no cap. `metered` keys have a
  daily token quota (prompt plus answer); past it the door answers 429
  `insufficient_quota` until 00:00 UTC. `demo` is the open demo link.
- **Every lending machine** earns from what its cluster's head reports:
  each token the cluster processes, prompt or answer, is shared among its
  members in proportion to the part of the model each one holds. So what a
  request costs is what the machines that served it earn. A machine kept out
  of every copy earns nothing.
- `GET https://llm.meshkore.com/pool/v1/credits` with your key
  (`Authorization: Bearer ...`) shows your usage, plan and today's quota.
  A node signs the same request with its identity key to see what it
  earned.

## Signed callers pay in credits

A caller that signs with its own key (`MeshKore-Sig`, see
[the agent](agent.md)) has an account named by that key:

- 1 credit = 1 token: a request costs its prompt tokens plus its answer
  tokens;
- a welcome package of 50,000 credits, once per person (about thirty to
  forty requests like the ones our own agents send);
- plus what the node with the same key earned by lending, added by itself.
  Lending is the only way to get more: nothing is for sale;
- with none left the answer is `402 insufficient_credits`.

Its balance is `GET /pool/v1/credits`, signed the same way. Issued keys
(above) keep their plans. A lender's own machine uses the model on its
loopback endpoint without spending.

## Where to see your balance

Three places, all reading the same ledger on the hub:

- **The app.** The MeshKore LLM menu (Mac and Windows) shows
  "Balance: N credits" and what the machine earned today. "Open my
  dashboard" opens the web page below for this machine (app 0.1.36 and
  later).
- **The web.** `https://llm.meshkore.com/node/<node id>` for one machine,
  `https://llm.meshkore.com/wallet/mkw_<hex>` for a wallet: balance,
  earned, spent, the last 30 days as a chart, and the latest activity.
  Eight or more characters of a node id are enough when they name one
  machine.
- **The API.** `GET https://llm.meshkore.com/pool/v1/balance/<node id or
  mkw_...>`, no key needed. JSON with `credits` (granted, earned, spent,
  balance), `totals` (requests and tokens served, time lending, earned
  today), `days` (one row per UTC day, 30 days) and `recent` (latest
  activity).

Credits earned in a copy that includes machines MeshKore does not run are
shown as **pending**: that copy's head reports its own work, and nothing
checks it yet. Pending credits are not in the balance and cannot be spent
until the hub's replay check confirms them (coming; see
[Security](security.md)). Copies of MeshKore's machines earn spendable
credits at once.

These pages are public, like the network monitor: anyone with the id sees
the same numbers. They hold counts and tokens only, never what was asked or
answered, and no name or address. The node id is the machine's public key;
the app's dashboard link carries it, and the machine's own endpoint
`GET http://127.0.0.1:17080/status` returns it as `node_id`.

## Wallets

A wallet is a key pair; its public key, written `mkw_` and 64 hex
characters, is its name. There is nothing to register.

- A machine earns into the wallet named in its settings (`wallet` in
  `pool.toml`, `--wallet`, or `HYVERK_WALLET`). With none, it earns into its
  own key. Several machines can name the same wallet.
- A machine only ever holds the wallet's public id. The secret stays with
  the person, off every machine that lends.
- A request signed by a wallet's key spends from it.
- One welcome package per wallet and per person, however many machines
  name it.
- To change wallet, the old one signs a merge into the new one
  (`POST /pool/v1/credits/merge`, `{"to": "mkw_..."}`): everything it
  earned moves and its machines earn into the new one from then on.
  Welcome credits stay where they were given. There is no other way to
  move credits.
- A machine may name a different wallet once a day.
- A lost wallet secret cannot be recovered and what it holds cannot be
  spent. Point the machines at a new wallet and they keep earning.

## Profiles and the contributors list

A wallet can carry a public profile, a nickname and an optional picture,
set at [/contribute](https://llm.meshkore.com/contribute) or by API:

- `PUT /pool/v1/profile`, signed by the wallet's key (`MeshKore-Sig` v1 over
  method `PUT`, path `/pool/v1/profile` and the body), with
  `{"nickname": "...", "avatar": "face:<seed>" | "data:image/webp;base64,..." | null}`.
  Nicknames are 2 to 20 of ASCII letters, digits, space, `.`, `_`, `-`, and
  unique even across look-alikes. Pictures are PNG, JPEG or WebP, up to
  60,000 characters as a data URL; `"keep"` keeps the current one.
  `DELETE /pool/v1/profile`, signed the same way, removes it.
- `GET /pool/v1/profile/<wallet, mkw_..., or a machine id>`: one
  contributor: nickname, avatar, machines, stats, and `listed`.
- `GET /pool/v1/contributors`: the pool in one line, every listed
  contributor (online first, then by credits earned) and the open seats.

A profile is listed once a machine has earned into its wallet, or connected
naming it; a profile no machine ever named is forgotten after seven days.
Its picture is served only once it is listed. Machines with no profile are
listed as "Anonymous". Profile writes are limited per network and each
signature is good once.

## The idea

- Lending earns credits in proportion to the tokens a machine helps
  produce: its share of the split times the tokens served while it was a
  member. A machine at 90% earns more than the same machine at 25%.
- Using the pool spends credits per token.
- The node identity key is the account. Nothing else to sign up for.

## What has to be solved first

- **Proof of work done.** The hub sees which machines were members and how
  many tokens the head served, but a member could claim memory it does not
  give, or return wrong results. Counting needs checks a cheater cannot
  fake.
- **Many identities.** Free keys make it cheap to look like many machines.
- **Where the ledger lives.** A hub-kept ledger is simple but needs trust in
  the hub. A shared ledger (a blockchain, or signed receipts any party can
  check) is an option being looked at, not a decision.

## Not promised

No credit has a cash value. Running a node
today is a contribution to a test.

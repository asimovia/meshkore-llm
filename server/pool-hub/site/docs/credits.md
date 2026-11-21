# Credits

Not built yet. Today using the pool is free for any running node, and
lending earns nothing. This page says where it is going so nobody is
surprised later.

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

No credit has a cash value, and none is being counted now. Running a node
today is a contribution to a test.

---
id: POOL49
title: "Paying in Solana for more use than a machine earns, if the network opens to the world (future)"
status: backlog
priority: low
owner: llm
category: coordinator
initiative: pool-in-production
created: 2026-11-27
updated: 2026-11-27
tags: [pool, credits, solana, future]
depends_on: [POOL47]
blocks: []
---

## Why

For now the credit system stays easy and simple. Paying in Solana is on the
roadmap for the future: if the network opens to the world, or someone needs
more use than they can earn themselves, they should be able to pay in SOL.

Today credits are simple on purpose and this task changes nothing: 1 credit
is 1 token, earned by lending, never bought or sold (decisions
`2026-11-26-network-is-one-agent` and `2026-11-26-credits-wallet`). Nothing
public mentions Solana, tokens or payment, and nothing should until this
task is taken up.

## When to take it up

Either of two things, decided by the operator:

- the network is opened to callers who do not lend; or
- someone needs more use than their machines earn.

## What it would be

Buying in, and only that: a caller with no machine, or not enough, pays in
SOL or USDC and the hub credits its wallet. MeshKore's agent network
already uses x402 on Solana, and a wallet here is an Ed25519 key, the same
curve as a Solana account, so the wallet that spends could be the one that
pays, with no new identity. Spending stays as it is, against the balance.

## Kept from the earlier design

The design this replaces is in commit `0463d3b`
(`.meshkore/docs/architecture/credits-ledger.md`, never merged). Its
branch was discarded; the commit is kept under the tag
`archive/credits-ledger-solana-design`. It went further than is wanted now. What is worth keeping from it:

- **Never one transaction per request.** A request is worth a fraction of a
  cent; a chain write costs more, adds latency and publishes a timeline per
  key, which breaks "counters and totals only". Account off chain, settle
  on chain rarely.
- **Only buying in touches the chain.** Deposit on chain, spend off chain.
- **A ledger others can check, without a token:** per period the hub
  publishes a Merkle root of the balances, each wallet can fetch its leaf
  and proof, and the root can be anchored on Solana for cents a month. This
  is separate from payment and could come first or never.
- **Loops:** a head and a caller serving each other must lose credits, not
  make them, once credits can be bought.
- **Legal review before anything transferable.** A credit with a price is a
  different product (securities and consumer rules in the EU and the US,
  tax for whoever earns). Paying out to lenders, or a token, is not part of
  this task.

Dropped from that design: claimable SPL tokens for lenders.

## Before building

- A purchased credit contradicts today's public sentence "nothing is for
  sale" on meshkore.com/llm, `/docs` and `llm.md`. The wording changes in
  the same release, not before.
- Price, refunds, and who is the seller (Asimovia) are the operator's.
- Whether bought credits can be merged like earned ones (POOL47).

## Done when

Not defined: this is a placeholder with the reasoning kept. It gets a real
"Done when" the day the operator takes it up.

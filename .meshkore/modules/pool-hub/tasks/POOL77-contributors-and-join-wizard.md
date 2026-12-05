---
id: POOL77
title: "Monitor for people: contributors, rankings, profiles and a join wizard"
status: done
priority: high
owner: code-agent
category: pool-hub
initiative: pool-in-production
created: 2026-12-05
updated: 2026-12-05
tags: [site, profiles, onboarding, wallets]
depends_on: []
---

## Why

The monitor reads as an engineering dashboard: it does not say who is in the
pool, how to join or how to use it. A visitor has to be able to tell in a few
seconds what the pool is, who lends to it, and how to join.

## Scope

- `/` has two big sections. **Contributors** comes first: the pool status, the
  people as avatars with an online ring, a JOIN spot and rankings. **Network**
  follows and holds the technical dashboard, unchanged.
- The `/contribute` wizard has four steps:
  1. A nickname and a picture.
  2. A wallet key pair made in the browser and published as a signed profile.
  3. Install with the wallet.
  4. Link the machine, then a live check.
- The hub keeps profiles (`profiles.rs`) beside the credits ledger. The API:
  - `GET /pool/v1/contributors`
  - `GET /pool/v1/profile/{id}`
  - `PUT /pool/v1/profile` and `DELETE /pool/v1/profile`, signed with the
    wallet (MeshKore-Sig).
  - `PUT /pool/v1/admin/profiles`: profiles the operator sets.
- The installers take `--wallet` / `MESHKORE_WALLET`.
- The FAQ explains anonymity.
- No node update is needed. The binding uses the node's existing wallet
  setting (POOL47).
- Rollback: tag `monitor-classic-2026-12-05`.

## Acceptance

- [x] Profile writes are accepted only when signed by the wallet key. A nonce
  is good once. Nicknames are unique and checked. Avatars are only raster
  data URLs or `face:` seeds, within the size limit.
- [x] A profile with no machine stays out of the public list unless the
  operator set it.
- [x] Contributors group machines by the wallet they earn into.
- [x] Tests cover each rule above, each with a negative control. The dashboard
  JS tests stay green.
- [x] Deployed: `/`, `/contribute` and the API answer on llm.meshkore.com.

## Outcome

Deployed to the hub on 2026-12-05. `/`, `/contribute`, `/pool/v1/contributors`
and `/pool/v1/status` answer 200. The operator's curated profiles were seeded,
each claiming its own machine through `nodes`, and production was checked in
headless Chrome with no CSP or console errors.

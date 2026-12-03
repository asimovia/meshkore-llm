---
title: Living handoff — public web and privacy
updated: 2026-11-27
---

# Living handoff — public web and privacy

Living document: correct it in place, do not append dated notes. It covers
what visitors read about the pool outside the hub, on `meshkore.com`. The
hub's own pages (`llm.meshkore.com`) are in `monitor.md`.

## Pages and where their code lives

All in the `asimovia/webapp` repo (private), branch `main`. Not in this repo.

| Page | File | Note |
|---|---|---|
| `/llm` | `src/html/llm.html` | GENERATED. Edit `tools/build_llm_page.py` and run `cd tools && python3 build_llm_page.py` |
| `/llm.md` (agent twin) | `public/llm.md` | Hand-written; carries the detail the landing omits |
| Home, `#llm` section | `src/html/home.html`, `public/page-js/home.js` | Figures read from `/pool/v1/stats` and `/pool/v1/history` |
| `/docs#llm` | `src/html/docs.html` | Joining, calling the network as an agent, links to hub docs |
| `/connect`, `.cx-llm` box | `src/html/connect.html` | |
| `/privacy#llm` (section 4) | `src/html/privacy.html` | |
| `/faq#q-llm` | `src/html/faq.html` | |
| Header (`LLM`) and contextual row | `src/components/Nav.tsx` and its copy `public/_nav.js` | `scripts/check_nav_sync.py` requires them to match |
| Footer, "Shared LLM" column | `src/components/Layout.tsx` | |
| Agent reference | `public/reference/agents/index.md`, `index.html` | LLM rows and card |
| Images | `public/img/llm/` | `llm-hero`, `llm-arch`, `llm-growth`, `llm-og.jpg` |
| Model name on `/llm` | `public/page-js/llm.js` | Read from `/pool/v1/status` |

`/how-it-works` and the white paper (`src/html/whitepaper.html`,
`public/whitepaper.md`) name the LLM as a MeshKore layer.

## State

- In production: webapp 0.8.2, `main` `cf4a99d4`. Windows and Linux show as
  "coming soon" on `/llm`, `/docs` and `llm.md`, because the 0.1.32 signed
  manifest carries macOS only.
- Built, not deployed: webapp branch `claude/llm-node-0133` (`c124d9a9`,
  0.8.3). It downloads the Mac build through
  `https://llm.meshkore.com/download/macos` (the hub redirects to the current
  version; the page no longer states version, size or sha256) and restores
  the Windows and Linux commands. Do NOT deploy it before node 0.1.33 is
  published.

## Picking this up

The only open piece is deploying that branch once node 0.1.33 ships. It is
written step by step (four pre-checks, deploy, verification, close) in the
monorepo: `meshkore/.meshkore/modules/webapp/tasks/llm-10-web-after-node-0133.md`.

Publishing 0.1.33 is not web work: it is POOL40
(`.meshkore/modules/client/tasks/POOL40-agentic-join.md`), done as
`hub-and-node.md` says under "Releases (W1) and the canary rule".

## What is promised

- An open-weights model no single machine can load, split by layers across
  machines that lend memory.
- The whole network is one MeshKore agent: one card, two skills, calls
  signed with the caller's key.
- Credits, never money: 1 credit = 1 prompt or answer token. 50,000 welcome
  credits, once per person. Lending is the only way to get more. They are
  not bought or sold; they only merge into another wallet of your own.
- No account: the machine is a key pair it creates itself.
- Free local API for lenders (`127.0.0.1:17080`).
- Public beta.

## What is NOT claimed

- Privacy. "Nothing is stored or logged" ALWAYS goes with "the machines
  running a request can read it while it runs". Never "private",
  "anonymous" or "end-to-end encrypted".
- Speed and benchmarks. No fixed figure; point to `/pool/v1/stats` and the
  monitor.
- Model name and machine count as fixed text: they are read live.
- Money, tokens (as currency), crypto, blockchain.
- "Open source". The repo is public under the Sustainable Use License,
  which is source-available. The web says "public source code" and names
  the license.
- How "once per person" is decided, or the anti-abuse limits.
- Wallets shared between machines: the monitor does not publish them.

The build has a guard (`scripts/check_public_claims.py`); it does not cover
all of the above, so review by hand.

## How it deploys

Monorepo runbook W2 (`meshkore/.meshkore/workflows/`). In short:

1. Work on a branch of the `webapp` worktree; `npm run build` must pass its
   guards (nav, claims, layout, CSS classes).
2. Bump the version in `package.json`.
3. Review the diff, fast-forward merge to `main`.
4. `npm run deploy:prod` (Cloudflare Pages, project `meshkore-web`).
5. Verify live: every touched URL returns 200 and keeps the analytics tag
   (`gtag`).

A production deploy needs the operator's yes given in the session that
deploys. A message from another session does not count.

Local preview of a build: `npx wrangler pages dev dist`. SolidStart `dev`
mode fails to hydrate the header; do not use it to verify.

## License

- Rule for all our public code: personal, academic and in-company use, yes;
  commercial exploitation without an agreement with us, no.
- This repo carries the Sustainable Use License 1.0 (`LICENSE.md`, on `main`
  since `4c6671e`), with MeshKore as licensor.
- It is source-available, not "open source". On the web and in READMEs:
  "public source code" with the license named.
- The public repos `asimovia/daemon` and `asimovia/architect` have no
  license yet; the same rule applies to them (not this front's work).
- Unreviewed: the served model is listed in `shared/pool/catalog.toml` as
  `Qwen-Community-1.0`, while `llm.md` says "Open weights, permissive
  licenses. Apache 2.0 and MIT first". Someone must read that license and
  adjust the sentence if it is not permissive.

## Privacy: settled

- `/privacy`, section 4 (`#llm`): what the hub sees, what the head machine
  sees, what the others see, and that no content is stored, only counters.
- The "once per person" filter is described as a salted hash of the
  caller's network, without stating the network size or the limits.
- Every page in the table above repeats the pair "nothing stored" +
  "readable while it runs".
- Open: nothing in progress. The next real change depends on the hub
  (end-to-end encryption or execution the machine cannot read); when it
  exists, the "not private yet" sentence is revised on every page at once.

## Next step

1. Monorepo task `llm-10` (see "Picking this up").
2. Review the model-license sentence (see "License").
3. App stores: POOL50, once POOL48 is done.

## Branches

`webapp` repo: live `claude/llm-node-0133` (waits for 0.1.33).
`claude/llm-stable-download` is its first commit and is redundant once
merged. The rest (`claude/llm-marketing`, `llm-landing-redesign`,
`llm-docs-connect`, `llm-agent-messaging`, `llm-visibility`,
`llm-docs-cleanup`) are in `main` and can be deleted.

This repo: `claude/code-audit-33e44b`, `claude/pool-wallets` and
`claude/license` are in `main`. `claude/pool-agent-credits` was superseded
by `pool-wallets` and is not merged. `claude/spare-116c10` (a Solana-anchored
credits ledger) was discarded; its only commit, `0463d3b`, is kept under the
tag `archive/credits-ledger-solana-design`, which POOL49 cites.

## App stores and Solana

- Stores, distributed as transparently as possible: POOL45 is the study;
  POOL50 the app's `store` variant; POOL51 Microsoft Store (MSIX); POOL52
  Mac App Store. Order: 50, 51, 52. POOL51 depends on a packaged Windows app
  (POOL40).
- Solana: out of everything public. POOL49 (backlog) keeps the idea for when
  the network opens up or someone needs more usage than they generate. Until
  then the web says "nothing is for sale".

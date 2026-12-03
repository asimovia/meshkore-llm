# Network monitor (llm.meshkore.com) — living handoff

Owner: llm (pool-hub). Tasks: POOL42 (the monitor, done) and POOL38
(observability, in progress). Keep this file current; it replaces the
2026-11-25 handoffs on the dashboard and on the docs inventory.

## What it is

The public page at `https://llm.meshkore.com/` shows the MeshKore LLM pool:
machines that each lend part of their memory so that, together, they serve
a model none of them could hold alone. It is a monitor, not a documentation
portal. The human landing page is meshkore.com/llm (webapp repo), and the
agent docs are `/llms.txt` and `/docs/*.md` on this same host.

Page order:
1. Title and a live sentence.
2. Five general KPIs: speed per request, peak output, memory available,
   machines, tokens served.
3. 24-hour availability beside the model card.
4. "Right now", a secondary strip.
5. History with a 1h–30d selector, and errors by cause plus machine
   connections ended.
6. The machines table, with hardware and credits on each row.

There are three page states: serving, loading the model, and idle.

## Where the code lives

| Path | What |
|------|------|
| `server/pool-hub/site/index.html` | Page markup |
| `server/pool-hub/site/app.js` | Pure functions (exported for the tests) plus `boot()` |
| `server/pool-hub/site/style.css` | Styles |
| `server/pool-hub/site/try.html`, `try.js` | `/try`, which shares the header |
| `server/pool-hub/src/site.rs` | Serves the files above; `app.js` and `style.css` are versioned by content and the page is `no-cache` |
| `server/pool-hub/src/hub.rs` | The public feed: `PoolStats`, `public_alias`, `ram_counts`, `NodeCreditInfo` |
| `server/pool-hub/src/history.rs` | History buckets and totals |
| `server/pool-hub/src/api.rs` | Routes |
| `server/pool-hub/site/test/dashboard.test.js` | Dashboard tests (also run from `cargo test`) |

The site files are compiled into the hub with `include_str!`. The CSP is
`default-src 'self'`, which rules out inline `style=` attributes and
external fonts or scripts. Setting styles from JS through CSSOM is
allowed.

## Hub endpoints it reads

- `GET /pool/v1/events` (SSE): a stats frame at least every 5 s. A
  watchdog reconnects after 10 s of silence and falls back to polling
  `/pool/v1/stats`.
- `GET /pool/v1/history?window=1h|6h|24h|7d|30d|all`: aggregates only, plus
  `totals`, `totals_all` (peak `tps_max`/`tps_max_at`) and `available`.
  Persisted in `HYVERK_HISTORY_FILE` (`/data/hyverk-history.json` on Fly).
- `session_ends` and the error counters reset when the hub restarts. The
  page says so.

## Rules that must not break

- **No wrong data.** Show only what the hub counts:
  - a missing figure reads "–" or its block hides;
  - lent memory follows the placement rule;
  - credits come from the ledger.
- **Privacy.**
  - Each node shows as `node-<6 hex>`.
  - No hostname, IP, path or wallet appears beside a machine.
  - `caps` are sanitized in the hub. The tests that guard this are in
    `hub.rs` and `protocol.rs`.

## How it deploys

The page ships with the hub, so there is no separate deploy. Follow W1
(`.meshkore/workflows/W1-release-and-deploy.md`), hub deploy section:
1. Create a clean worktree of `agents` at origin/main.
2. Run `HYVERK_SRC=<llm checkout> ./deploy.sh` in `infra/agents-host`.
3. Check it with `fly releases -a meshkore-agents-host`.

Only llm-coder deploys the hub, unless the operator orders a deploy.

To check a change before deploying:
- `cargo test` in `server/pool-hub`;
- `node --test server/pool-hub/site/test/dashboard.test.js`;
- a look in a browser at desktop and phone width.

## Current state (2026-11-27)

- Live since hub v83.
- On main but not deployed yet: the "machine connections ended" block
  (`session_ends`, `dcc1e2f`). It goes out with the next hub deploy.

## Next steps and owners

- **Web marketer** (webapp, meshkore.com/llm): human versions of the FAQ
  and of the security model. The landing page has neither today; it links
  `/docs/security.md` directly. Before copying the lending range, check
  it: the old monitor said 10–90 % and `docs/join.md` says 25–90 %.
- **llm (monitor)**: `/try` still names the model as fixed text ("The model
  is Qwen3.6 35B-A3B"). It should read the name from `/pool/v1/status`.
- **llm (POOL38)**: operator alerts with a forced-failure test, and a
  per-node health history. When either exists, the monitor can show it.

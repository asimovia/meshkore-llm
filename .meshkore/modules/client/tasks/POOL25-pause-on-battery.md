---
id: POOL25
title: "Pause lending on battery or Low Power Mode"
status: done
priority: high
owner: llm
category: client
initiative: open-llm-pool
created: 2026-11-22
updated: 2026-11-27
completed_at: 2026-11-27T00:00:00Z
tags: [pool, node, desktop, power]
depends_on: [POOL3, POOL14]
blocks: []
---

## Why

Serving a 27B model drains a laptop battery in a short time. Owners who
find their battery empty will blame the pool. The node should stop lending
by itself and come back by itself.

## Decision (2026-11-22)

A setting `pause_on_battery`, **on by default**. While it is on and the
machine runs on battery or in a power-saving mode, the node stops lending:
it tells the hub, the hub replans without it, and its engine stops and
frees the memory. When mains power is back (and power saving is off) it
lends again on its own.

## Scope

- Node: power watcher (macOS IOKit time-remaining estimate and
  `NSProcessInfo.isLowPowerModeEnabled`; Windows `GetSystemPowerStatus`
  with battery saver; Linux `/sys/class/power_supply` and
  `platform_profile`). Pause right away, resume after power has been fine
  for a short while, so a loose cable does not reload the model.
- Setting in `pool_settings.json`, the local API (`POST /control/settings`
  `{"pause_on_battery": bool}`, `GET /status` shows `paused` and `power`),
  `[node.pool] pause_on_battery` in `pool.toml`, CLI
  `--pause-on-battery on|off`.
- Protocol: `paused` reason on `hello` and `lending` (optional field, old
  hubs ignore it). Hub keeps it per node and the dashboard shows
  "paused: on battery" instead of a bare "paused".
- Desktop app: "Pause on battery" check item; status line says why the node
  is paused.
- Docs: join.md, faq.md, use.md, protocol.md.

## Done when

- Unit tests for the debounce, the effective lending rule, settings
  defaults and migration, CLI parsing, the hub's handling of `paused`.
- Run on a Mac on battery: the node reports `paused: on_battery` and
  lends nothing; plugged in, it lends again.
- Shipping (new dmg, hub deploy) only after release approval.

## State (2026-11-22)

Built and tested locally, not committed, not shipped.

- Unit tests pass (node, hub, pool crate, tray app).
- End to end against a local hub, with the power source faked through
  `HYVERK_FAKE_POWER_FILE`. Lending on AC; battery pauses at once and the
  hub shows `paused: on_battery`; back on AC it stays paused for 30 s,
  then lends. Low Power Mode pauses with the setting on and not with it off.
  The choice persists.
- The real macOS reading on a test Mac (on battery, Low Power Mode on) gives
  `on_battery: true, low_power: true`.
- The Windows code is written but not compiled here: there is no Windows
  target on that Mac. The first CI or Windows build checks it.
- Still to do: a new dmg (0.1.2) and a hub redeploy for the dashboard
  label, both after release approval. Old hubs ignore the `paused` field
  and show a bare "paused", so the node works against the hub that is live now.

## Shipped (2026-11-22)

- Code `ef8ae77`, join.md `ec4f27d` on main.
- Desktop app 0.1.2: `downloads/meshkore-llm-0.1.2-macos-arm64.dmg` on
  `data.meshkore.com`, 28,345,730 bytes, sha256 in `site/docs/join.md`.
  0.1.1 stays available.
- Hub: agents-host release v43, hub-only redeploy. With a Mac on battery, the live dashboard showed this node as
  `paused: on_battery`.

## Follow-up (2026-11-23): Low Power Mode is its own flag

Rule: Low Power Mode alone must not pause by default. `pause_on_low_power` (default off) joins `pause_on_battery` (default on) in settings, config, CLI (`--pause-on-low-power`), local API and the tray menu ("Pause in Low Power Mode" / "Pause in battery saver"). Ships in 0.1.5.

## Resolution (2026-11-27)

Built: pause on battery and, as a separate setting, on Low Power Mode.
Shipped since 0.1.5. Check: `hyverk-node ctl battery on|off`; on battery `/status` shows `paused: on_battery`.

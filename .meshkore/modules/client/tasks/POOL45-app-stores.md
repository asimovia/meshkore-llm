---
id: POOL45
title: "Desktop app in the Microsoft Store and the Mac App Store"
status: active
priority: medium
owner: llm
category: client
initiative: pool-in-production
created: 2026-11-25
updated: 2026-11-27
tags: [pool, production, distribution]
depends_on: [POOL32]
blocks: [POOL50, POOL51, POOL52]
---

## Why

Today the app is downloaded from our own page. Listing it,
free, in the Mac App Store and the Microsoft Store would let people find it
where they look for apps and make the project look more professional.

## Decision (2026-11-27)

Be in the Apple and Microsoft stores, as transparently as possible. This task stays as the study and the
umbrella. The work is in POOL50 (store build of the app), POOL51 (Microsoft
Store) and POOL52 (Mac App Store), in that order.

"Transparent" is taken to mean two things, and both are requirements of the
three tasks: the owner does nothing they would not do for any store app
(install, open once, agree to start at login), and the listing and the
notes for the reviewer say plainly what the app does with the machine.

## Verdict

| Store | Go? | Why |
|---|---|---|
| Microsoft Store, as MSIX | **Go, do it first** | Free account, Microsoft signs the package, so the missing Windows certificate (POOL32) stops blocking a Windows release. One review risk (10.2.6). |
| Microsoft Store, listing our own installer | No | Needs our own Authenticode certificate anyway, which is the thing we do not have. |
| Mac App Store | **Possible only as a second, sandboxed build; decide after Windows** | The sandbox does not forbid the app, but it needs real changes, and review may read lending compute as an "unrelated background process" (2.4.2). No volunteer-computing client is in that store today. |

The direct downloads stay in both cases: the notarized dmg with its own
updater, and the one-line installers.

POOL32 says the Mac App Store sandbox "forbids spawning engines". That is
not accurate: a sandboxed app may run helper tools embedded in its bundle
when they are signed to inherit its sandbox. The real obstacles are the
ones listed below.

Policy facts were read on 2026-11-25 from the official pages (links at the
end) by a research pass, not re-read line by line here. Check them again
before submitting.

## Microsoft Store

Facts:

- Registration is free for individuals (since September 2025) and for
  companies (since May 2026).
- An MSIX is hosted and re-signed by Microsoft after certification, and
  Windows updates it. No certificate of ours is needed.
- Listing an EXE or MSI we host (policy 10.2.9) needs an HTTPS link to an
  immutable versioned file, silent install, an offline installer, and the
  installer and every executable in it signed with a certificate from a
  trusted CA. Microsoft does not sign it.
- Tauri 2 builds NSIS and MSI only. For MSIX, Microsoft's `winapp` CLI has a
  Tauri guide (`winapp init`, `winapp pack`).
- Policies that touch us: 10.2.6 bans apps that mine cryptocurrency on the
  device (nothing is written about lending compute in general); 10.2.2 bans
  changing what the app does through downloaded code; 10.2.4 asks to
  disclose dependencies on non-integrated software; 10.2.7 asks for a clean
  uninstall.

What the app needs for an MSIX build:

1. **No self-update.** The Store updates the package. `update.rs` and the
   "Check for updates" menu item are compiled out or switched off; the
   node's coordinated update turn is not used. Open question: the hub's
   rolling-update logic assumes it can stagger machines, and Store updates
   arrive on Windows' schedule. Check that a member restarting on its own
   is handled as an ordinary member loss (POOL30 says it is).
2. **Start at login** through the `windows.startupTask` manifest extension
   instead of the registry key `tauri-plugin-autostart` writes. The user
   must open the app once, and a task the user turned off cannot be turned
   back on by code: the menu item has to say so.
3. **State directory.** A packaged app's writes to `%LOCALAPPDATA%` are
   redirected into the package folder and removed on uninstall. Fine for
   key and settings; for 30 to 90 GB of model files decide whether losing
   them on uninstall is wanted (it satisfies 10.2.7) and say it in the
   description.
4. **Engines.** `llama-server.exe`, `ggml-rpc-server.exe` and their DLLs go
   inside the package. They are part of the reviewed package, so 10.2.2 is
   met. Model weights are data and are checked by sha256 against the
   built-in catalog; say that in the certification notes.
5. **Firewall.** The engines bind to loopback and links are outbound, so no
   inbound rule should be needed. Confirm on a clean Windows box, since a
   firewall prompt on first run reads badly.
6. **`takeover.rs`** is macOS-only code and does not apply.

Review risk and how to meet it: write the listing and the notes for the
tester so that nobody can read the app as a miner. It runs an open-weights
language model, lending is a visible switch the owner controls, credits are
not a currency, have no cash value and cannot be transferred, and nothing
is paid. Link the source.

## Mac App Store

Facts:

- App Sandbox is mandatory.
- Embedded helper tools are allowed when signed with exactly
  `com.apple.security.app-sandbox` and `com.apple.security.inherit`.
- `network.client` and `network.server` cover the loopback API and the QUIC
  links (UDP needs both).
- `SMAppService` (macOS 13 and later, our minimum) registers a login item
  from inside the sandbox, with the user's approval.
- The app may read and write freely inside its container; no size limit is
  documented.
- Guidelines: 2.4.2 (no draining battery or straining resources, no
  unrelated background processes "such as cryptocurrency mining"), 2.4.5
  (iii) no auto-launch without consent and no processes left running after
  quit, 2.4.5 (iv) and 2.5.2 no downloading code or resources that change
  what was reviewed, 2.4.5 (vii) updates only through the store, 3.1.5 (v)
  no currency for completing tasks.
- A catalogue search on 2026-11-25 found no client for BOINC,
  Folding@home, exo, Salad, Golem, Petals or Bittensor in the Mac App
  Store. One app was removed in 2018 under 2.4.2 for mining.
- Tauri 2 documents the Mac App Store build (sandbox entitlements,
  provisioning profile, `productbuild`, upload). It does not cover signing
  sidecars to inherit the sandbox; we do that ourselves, as
  `scripts/package-macos.sh` already does for the engines.
- The existing Apple Developer Program membership covers it; new
  certificates (Apple Distribution, Mac Installer Distribution) and a
  provisioning profile are needed.

What the app needs for a sandboxed build, from the code:

| Today | In the sandbox | Change |
|---|---|---|
| State in `~/.hyverk` (`StateDir::default_root`, `client/node/src/lib.rs`) | No access to the home folder | Pass `HYVERK_STATE_DIR` pointing inside the container. Existing users' models (tens of GB) are not visible from the store build: they download again, or the owner picks the old folder once and we keep a security-scoped bookmark. |
| Login item as a plist in `~/Library/LaunchAgents` (`tauri-plugin-autostart`, `MacosLauncher::LaunchAgent`) | Cannot write there | `SMAppService.mainApp`. No turning it on by itself at first run (2.4.5 iii): ask. |
| `takeover.rs` runs `/bin/ps`, signals other copies, removes `Hyverk.plist` | Blocked | Compile out. Two copies (store and direct) on one machine must be detected another way: the direct one already holds port 17080. |
| Self-update (`update.rs`, Tauri updater) | Forbidden (2.4.5 vii) | Compile out. |
| Node sidecar and engines signed with Developer ID, hardened runtime | Must be signed with sandbox + inherit | New signing step; engines load their own dylibs from the bundle, to be tested under the sandbox. |
| Reads Ollama's model folder to reuse weights (`pool/models.rs`) | Blocked | Off in this build. |
| Source builds call `git`, `cargo`, `nvidia-smi`, `python` | Blocked or absent | Not reached in a packaged Mac build; confirm. |
| Node keeps running if the app quits | 2.4.5 (iii) | Quit stops the node, as `stop_node` already does; verify nothing survives. |
| Memory lent to a shared model while the owner works | 2.4.2 | Lending off until the owner turns it on in this build; battery pause on by default (it is). |

Review risk: higher than on Windows and not removable by engineering. Two
readings can sink it: "unrelated background process" (2.4.2) and "resources
downloaded after review" for the model files (2.4.5 iv). The argument is
the same as for Microsoft, plus: the model is the app's stated purpose, not
a hidden side job, and weights are data with pinned checksums. Expect at
least one rejection and an appeal. Plan for the case where the answer
stays no.

## Order

1. POOL32 Windows part first as far as an installable, tested Windows app
   (tray, node, engines, login start). The Store needs a working app, not a
   certificate.
2. `store` build variant of the tray (a Cargo feature): no updater, no
   takeover, no automatic login item. One variant serves both stores.
3. MSIX with `winapp`, startup task, package-folder state. Test install,
   update and uninstall on a clean Windows 11 box.
4. Operator: Partner Center account, reserve the name, listing, submit.
5. Read Microsoft's review result. If it passes, decide on the Mac build
   with that evidence.
6. Mac: container state directory with migration, `SMAppService`, sandbox
   and inherit signing, `productbuild`, TestFlight for Mac, submit.

## Only the operator can do

- Microsoft Partner Center account (free) and Apple certificates and
  provisioning profile in the existing team.
- Accept each store's agreements.
- Listing text, category, screenshots, support and privacy URLs
  (`https://meshkore.com/privacy#llm` exists), age rating forms, export
  compliance for encryption (the app uses TLS and QUIC).
- Decide the publisher name. Tauri's Store notes ask for a publisher name
  different from the product name, and `tauri.conf.json` has
  `publisher: "MeshKore"` next to product "MeshKore LLM": different, but
  the legal owner of the accounts is Asimovia.
- Whether a rejection is appealed, and how far.

## Not done here

No code changed. The `store` feature touches `main.rs`, `update.rs` and the
packaging scripts, and the Tauri app was not built or run in this pass, so
it is left as step 2 rather than added untested.

## Done when

The app can be installed from the Microsoft Store on a clean machine,
starts at login after the owner agrees, lends, and updates through the
Store; and the Mac App Store question is closed with either a listing or a
written no from Apple.

## Sources (read 2026-11-25)

- Microsoft Store policies 7.20: https://learn.microsoft.com/en-us/windows/apps/publish/store-policies
- Win32 apps in the Store: https://learn.microsoft.com/en-us/windows/apps/distribute-through-store/how-to-distribute-your-win32-app-through-microsoft-store
- EXE/MSI package requirements: https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msi/app-package-requirements
- Code signing options: https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options
- Free registration, individuals: https://blogs.windows.com/windowsdeveloper/2025/09/10/free-developer-registration-for-individual-developers-on-microsoft-store/
- Free registration, companies: https://blogs.windows.com/windowsdeveloper/2026/05/07/publish-to-microsoft-store-as-a-company-now-with-free-registration-and-faster-onboarding/
- `winapp` CLI with Tauri: https://learn.microsoft.com/en-us/windows/apps/dev-tools/winapp-cli/guides/tauri
- Startup task extension: https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/desktop-to-uwp-extensions
- Tauri, Microsoft Store: https://v2.tauri.app/distribute/microsoft-store/
- App Review Guidelines: https://developer.apple.com/app-store/review/guidelines/
- App Sandbox: https://developer.apple.com/documentation/security/app-sandbox
- Helper tools in a sandboxed app: https://developer.apple.com/documentation/xcode/embedding-a-helper-tool-in-a-sandboxed-app
- SMAppService: https://developer.apple.com/documentation/servicemanagement/smappservice
- Tauri, App Store: https://v2.tauri.app/distribute/app-store/

Not confirmed by any source: whether either store counts pooled inference
for credits as mining; whether `/bin/ps` fails under the sandbox (assumed);
how Apple treats tens of GB of weights downloaded after install.

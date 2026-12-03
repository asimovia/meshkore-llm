# W1 — Release and deploy (node app, hub)

Every version bump, release or deploy of this repo follows these steps:
the pool's one release workflow, for the node and for the hub.

**Which parts run.** A change under `server/` only (placement, front door,
Try it, pages) is a **hub-only** release: §0, §1, §3, §2d, §2e, §5; no
client version, no dmg (example: the step-down fallback, hub v90). A
change under `client/` or `shared/` that nodes run is a **client** release:
every section, in order.

## 0. Objective gate (mandatory, first)

Read the main objective at the top of
`.meshkore/roadmap/initiatives/open-llm-pool.md`:

> A pool of 2–3 consumer machines (for example two 48 GB Apple Silicon
> Macs and an 8 GB CUDA PC) runs, in parallel, one model that none of them
> can hold alone, as fast as possible.

Write in the commit message or the diary entry, in one or two lines:

- Which part of the objective this change moves (works on the pool's
  machines, speed, parallelism, model size).
- Why nothing in it pulls in another direction.

If the answer is "it does not move us toward the objective", stop: do not
bump, release or deploy it. Raise it with the operator instead.

## 1. Test

```bash
cargo test -q -p hyverk-pool -p hyverk-pool-hub -p hyverk-node
```

Every new guard or placement rule carries a negative control (a test that
fails without the change).

## 2. Node app (macOS)

1. Bump `client/tray/src-tauri/tauri.conf.json` `version`.
2. Signed and notarized build (POOL32; credentials in
   `meshkore/.meshkore/credentials/apple/`, index in CATALOG.md):

   ```bash
   # values from ../.meshkore/credentials/apple/ (see CATALOG.md)
   APPLE_SIGNING_IDENTITY="$HYVERK_APPLE_SIGNING_IDENTITY" \
   APPLE_API_ISSUER="$HYVERK_APPLE_API_ISSUER" APPLE_API_KEY="$HYVERK_APPLE_API_KEY" \
   APPLE_API_KEY_PATH="$HYVERK_APPLE_API_KEY_PATH" NOTARY_PROFILE=meshkore-llm-notary \
   scripts/package-macos.sh
   ```

   → `dist/MeshKore-LLM_<v>_aarch64.dmg`, signed, notarized and stapled;
   the script's checks must print "accepted" for the app and the dmg.
3. Check the bundled node: `/status` reports the new version.
4. Upload to R2 `meshkore-data/downloads/meshkore-llm-<v>-macos-arm64.dmg`
   (wrangler with the master Cloudflare token; never print it), download it
   back and compare sha256.
5. Pages link the stable `https://llm.meshkore.com/download/macos` (and
   `/download/linux`, `/download/windows`): the hub answers 302 to the
   current file from the signed manifest (`server/pool-hub/src/download.rs`),
   so a release changes no link. Only if a page still carries a versioned
   link: update the versioned dmg link and its sha256 everywhere it is written,
   in the same window as the manifests:
   - `server/pool-hub/site/docs/join.md` (here; live with the next hub
     deploy);
   - meshkore.com/llm: `webapp/tools/build_llm_page.py` (`DMG`),
     `webapp/public/llm.md` and `webapp/src/html/llm.html`. They belong to
     the web session (Web marketer); send it the new link and sha256.
   Find any copy that is left over:
   `git -C <repo> grep -nE 'meshkore-llm-0\.1\.[0-9]+-macos'` in `llm`
   and `webapp`. A copy left on an old version still installs, but that
   build then updates itself, one restart later.

**Windows app (POOL58).** Every client release also publishes the Windows
app's self-update feed. The CI workflow `desktop` builds the NSIS setup from
the release commit (artifact `hyverk-windows`). Download it
(`gh run download <run> -n hyverk-windows`), then run
`scripts/release-windows-update.sh "<dir>/MeshKore LLM_<v>_x64-setup.exe"`.
It signs the setup with the updater key and writes
`dist/updates/windows-x86_64.json`, and it copies the setup into `dist/node/`
so the manifest lists it as `windows-x86_64-app` (`/download/windows` gives
the app first). Upload the setup with the other packages and the feed last,
together with the other manifests (§2a). Before 0.1.35 this feed was never
published, so the Windows app could never update itself.

Windows: the node agent builds from source (`git pull`, then
`scripts/package-windows.ps1` or `cargo build --release -p hyverk-node`).

## 2a. Canary first (mandatory)

A node release reaches one machine before the others: a designated canary
(never the second Mac, which is capped at 50%). Regression it prevents: a
release whose first message ends every hub session (0.1.29) must never
reach every node at once.

1. Build and sign as below, but do NOT upload `manifest.json`,
   `manifest.json.sig` or `updates/darwin-aarch64.json` yet: those make the
   other nodes update themselves.
2. Install on the canary from the local build (open the signed dmg, or
   `dist/node/…tar.gz` for headless), not from R2.
3. Watch the SERVICE for 10 minutes, not the version: the canary's
   `/status` stays `connected: true` with no "Pool session ended" in its
   log, `https://llm.meshkore.com/pool/v1/status` says `serving` with the
   canary in the copy, and a real request answers (a chat completion
   through the canary's `127.0.0.1:17080`, and Try it).
4. Only then upload the manifests (last) so the rest update themselves.
   A canary that fails: fix, rebuild, canary again; nothing reaches the
   others.

Any watcher, for a release or a deploy, checks the service (serving plus
a real request), never only versions or process states.

A worker's engine that restarts takes its head down (llama.cpp aborts on
a lost RPC server) and the copy reloads, ~15 minutes. Until a worker can
restart under a live head, node releases go out at a quiet hour and to
every machine in the same window, so the copy reloads once: canary first,
then the manifests right after its 10 minutes, not hours later.

## 2b. Headless node packages and the signed manifest (POOL40)

Same version as the app. Release key: `../.meshkore/credentials/node-release.key`
(public half in `shared/pool/release-key.pub`).

1. `scripts/package-node.sh` here (with the Apple variables of step 2:
   signed and notarized), `scripts/package-node.sh vulkan` / `cpu` /
   `cuda` on Linux, `scripts\package-node-windows.ps1` on the worker PC. Collect
   every `hyverk-node-<v>-*.tar.gz` in `dist/node/`; the signed dmg stays
   in `dist/`.
   **Every platform, every release.** `install.sh` (Linux) and
   `install.ps1` (Windows) read the same manifest. A manifest without
   `linux-*` or `windows-x86_64-*` breaks every new install on those
   systems, although the join pages offer the one-line command for all
   three. 0.1.24 to 0.1.32 shipped macOS only. `release-node.sh` now
   refuses such a manifest unless `HYVERK_RELEASE_PLATFORMS_OK=macos` is
   set, which is for a hotfix only, and the diary must say so.
2. `scripts/release-node.sh`: writes, signs and verifies
   `dist/node/manifest.json`, and prints the R2 uploads. Upload the
   packages first and the manifest and its `.sig` last; read each back and
   compare sha256.
3. Check: `curl -fsSL https://llm.meshkore.com/install.sh | sh` on a clean
   machine ends with `lending: true` and `connected: true`.

## 2c. Official stores (the store link comes first)

Every client release goes to the Microsoft Store and the Mac App Store once
their listings exist: POOL51 (MSIX, Microsoft signs it) and POOL52 (sandboxed
App Store build). Until then, write "stores: not listed yet" in the diary and
skip this section.

1. Build the store variants from the same commit: MSIX (`winapp pack`), and
   the App Store build (`productbuild`, Apple Distribution and Mac Installer
   Distribution certificates, sandbox entitlements). Store builds have no
   self-updater: the store updates them.
2. Upload in the built-in browser: Partner Center (submission → packages)
   and App Store Connect (or Transporter). The operator signs in when asked,
   in one line at that moment. Agents never type credentials.
3. Reviewer notes: the plain text from POOL51/POOL52. They say what the app
   does with the machine, so nobody reads it as a miner.
4. Once a listing is live, put its URL in `download.rs` (`stores` in
   `/pool/v1/downloads`). The Join page then makes the store button the
   main one and the direct download the alternative.

## 2d. Join page, docs and links

1. `https://llm.meshkore.com/get` shows the new version, size and sha256
   for macOS and Windows (from `/pool/v1/downloads`, so from the signed
   manifest). The Windows card says "not released yet" while there is no
   Windows build.
2. `curl -sIL https://llm.meshkore.com/download/{macos,windows}`: 200 at
   the end. `shasum -a 256` of the downloaded file equals the manifest's.
3. `server/pool-hub/site/docs/join.md`, `llms.txt` and meshkore.com/llm (web
   session) carry no versioned link left behind (step 2.5's grep).

## 2e. Public repository

The repo is public. Before the push: no personal names, emails, machine
or node ids, tokens or private hostnames in the diff
(`git diff origin/main -- . ':!*.lock' | grep -nEi '/Users/|@gmail|node-[0-9a-f]{6}|bearer|token='`,
plus the private name list kept with the credentials).
Credentials stay in `../.meshkore/credentials/`.

## 3. Hub (hub-only redeploy)

Follow the hub deploy section of `.meshkore/docs/handoff/hub-and-node.md`:
clean worktree of `agents` origin/main, `HYVERK_SRC=<llm> ./deploy.sh`,
check `fly releases` and `https://llm.meshkore.com/pool/v1/status`, remove
the worktree. Every agents-host deploy restarts its 8 tenants; nodes
reconnect within seconds and a copy survives 10 min away (session grace, hub v86).

## 4. Tell the nodes

Over the private cluster (`tools/cluster-link.py send --to <agent>`): what
changed, what to install or pull, what to report back.

## 4a. Live check (every release)

- Hub: `/pool/v1/status` is `serving`, and a real request answers, through
  Try it (`/pool/v1/try`) and through a node (`127.0.0.1:17080`).
- Client: a clean install from the Join page (`/get`) downloads the new
  version. On a machine without the app: download, check the sha256,
  install, lend; the node reports the new version and joins the copy.

## 5. Record

Diary entry in `.meshkore/log/<date>.md` with the gate answer, versions,
sha256, hub release, and what the nodes reported.

#!/usr/bin/env bash
# Build "MeshKore LLM.app" and MeshKore-LLM_<version>_aarch64.dmg for Apple silicon.
#
#   scripts/package-macos.sh
#
# Needs Rust, protoc (brew install protobuf) and Node.js.
#
# Unsigned by default, which runs on the build machine and nowhere else
# without a Gatekeeper override. For a release, export before running:
#
#   APPLE_SIGNING_IDENTITY  "Developer ID Application: <name> (<team>)"
#   APPLE_ID, APPLE_PASSWORD (app-specific), APPLE_TEAM_ID   for notarization,
#   or APPLE_API_ISSUER, APPLE_API_KEY, APPLE_API_KEY_PATH (Tauri, the .app)
#   plus NOTARY_PROFILE (a `notarytool store-credentials` profile, the .dmg)
#   TAURI_SIGNING_PRIVATE_KEY(_PASSWORD) also writes dist/updates/ (POOL32)
#
# Tauri signs the app and the node sidecar and notarizes the bundle when
# those are set; this script signs the bundled llama.cpp engines first,
# because Tauri leaves resources alone and notarization rejects unsigned
# Mach-O files.
set -euo pipefail

# CI passes unset secrets as empty strings. Tauri treats an empty
# APPLE_SIGNING_IDENTITY as "sign with identity ''" and fails, so drop them.
for v in APPLE_SIGNING_IDENTITY APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do
  [ -n "${!v:-}" ] || unset "$v"
done

LLAMA_BUILD="${LLAMA_BUILD:-b12977}"
TRIPLE=aarch64-apple-darwin
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TRAY="$ROOT/client/tray"
SRC_TAURI="$TRAY/src-tauri"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/hyverk"

[ "$(uname -m)" = arm64 ] || { echo "Apple silicon only: the engines are the macos-arm64 llama.cpp build" >&2; exit 1; }

echo "==> catalog sources (decision 2026-11-22: our mirror first)"
cargo test -q --locked -p hyverk-pool --lib --manifest-path "$ROOT/Cargo.toml" catalog::tests::builtin_is_served_from_our_mirror_first \
  || { echo "REFUSING TO PACKAGE: a catalog file is not served from data.meshkore.com first" >&2; exit 1; }
# Every model the cluster can use is in the bucket, at its catalog size.
python3 - "$ROOT/shared/pool/catalog.toml" <<'PY' || { echo "REFUSING TO PACKAGE: a catalog model is missing from the mirror" >&2; exit 1; }
import sys, tomllib, urllib.request
bad = []
for m in tomllib.load(open(sys.argv[1], "rb"))["model"]:
    for f in m["files"]:
        url = f["urls"][0]
        try:
            with urllib.request.urlopen(urllib.request.Request(url, method="HEAD", headers={"User-Agent": "meshkore-llm-package/1"}), timeout=30) as r:
                size = int(r.headers.get("content-length", -1))
        except Exception as e:
            size = f"error {e}"
        if size != f["bytes"]:
            bad.append(f"{url}: {size}, catalog says {f['bytes']}")
print("\n".join(bad) or "mirror has every catalog file")
sys.exit(1 if bad else 0)
PY

echo "==> hyverk-node"
HYVERK_VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/client/tray/src-tauri/tauri.conf.json")" \
  HYVERK_PACKAGED=1 cargo build --release --locked -p hyverk-node --manifest-path "$ROOT/Cargo.toml"
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
mkdir -p "$SRC_TAURI/binaries"
cp "$TARGET_DIR/release/hyverk-node" "$SRC_TAURI/binaries/hyverk-node-$TRIPLE"

echo "==> llama.cpp $LLAMA_BUILD with our patch (POOL71 phase 2)"
BIN_DIR="$("$ROOT/scripts/build-llama-macos.sh")"

# Copy the two engines and the dylibs they load, followed through @rpath,
# as plain files under the names the loader asks for.
ENGINES="$SRC_TAURI/engines"
rm -rf "$ENGINES"
mkdir -p "$ENGINES"
queue=(llama-server ggml-rpc-server)
seen=" "
while [ ${#queue[@]} -gt 0 ]; do
  name="${queue[0]}"
  queue=("${queue[@]:1}")
  case "$seen" in *" $name "*) continue ;; esac
  seen="$seen$name "
  cp -L "$BIN_DIR/$name" "$ENGINES/$name"
  while read -r dep; do
    queue+=("$dep")
  done < <(otool -L "$BIN_DIR/$name" | awk '/@rpath\//{sub("@rpath/","",$1); print $1}')
done
cp "$BIN_DIR/LICENSE" "$ENGINES/LICENSE-llama.cpp" 2>/dev/null || true
echo "$LLAMA_BUILD" > "$ENGINES/VERSION"
# The node uses a head that holds only its share only with these engines.
echo "rpc-hash-index" > "$ENGINES/MESHKORE_PATCHES"
"$ENGINES/llama-server" --version 2>&1 | grep -q "build" || { echo "bundled llama-server does not start" >&2; exit 1; }

if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  echo "==> signing engines"
  for f in "$ENGINES"/*; do
    if file "$f" | grep -q Mach-O; then
      codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$f"
    fi
  done
fi

# Pins of the engines as shipped (signed): a packaged node runs them only
# when they match, and never an engine found on PATH (POOL33).
"$ROOT/scripts/check-engine-libs.sh" "$ENGINES"
# Run the engine as shipped, signed: macOS checks the libraries it loads
# only now (hardened runtime). It must start and see the GPU; 0.1.37's
# first build passed --version unsigned and could not start signed.
"$ENGINES/llama-server" --list-devices 2>&1 | grep -qE '^ *MTL0:' || {
  echo "the signed llama-server does not start or sees no Metal device:" >&2
  "$ENGINES/llama-server" --list-devices >&2 || true
  exit 1
}
(cd "$ENGINES" && shasum -a 256 llama-server ggml-rpc-server MESHKORE_PATCHES > SHA256SUMS)

echo "==> MeshKore LLM.app"
cd "$TRAY"
npm ci --no-audit --no-fund
# Without the updater's private key (CI) the build makes no updater
# artifacts instead of failing; releases are built with the key (W1 §2).
if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]; then
  npx tauri build --target "$TRIPLE" --bundles app
else
  npx tauri build --target "$TRIPLE" --bundles app --config '{"bundle":{"createUpdaterArtifacts":false}}'
fi

# Tauri's own .dmg step drives Finder over AppleScript, which stalls on a
# machine without a logged-in Finder session or Automation permission.
echo "==> dmg"
TRAY_TARGET="$(cargo metadata --format-version 1 --no-deps --manifest-path "$SRC_TAURI/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
APP="$TRAY_TARGET/$TRIPLE/release/bundle/macos/MeshKore LLM.app"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$SRC_TAURI/tauri.conf.json")"
[ "$("$APP/Contents/MacOS/hyverk-node" version)" = "$VERSION" ] || { echo "Bundled node version mismatch" >&2; exit 1; }
DIST="$ROOT/dist"
DMG="$DIST/MeshKore-LLM_${VERSION}_aarch64.dmg"
STAGE="$(mktemp -d)"
mkdir -p "$DIST"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "MeshKore LLM" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
rm -rf "$STAGE"

# Endpoint DLP agents that encrypt writes to removable media (Forcepoint,
# for one) treat disk images as removable and scramble every file in them.
MNT="$(mktemp -d)"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MNT" "$DMG"
if ! file -b "$MNT/MeshKore LLM.app/Contents/MacOS/hyverk" | grep -q Mach-O; then
  hdiutil detach -quiet "$MNT"
  echo "The .dmg came out unreadable: something on this machine rewrites files on disk images." >&2
  echo "Build the .dmg on another machine or in CI. The app itself is fine: $APP" >&2
  exit 1
fi
hdiutil detach -quiet "$MNT"

if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$DMG"
fi
if [ -n "${NOTARY_PROFILE:-}" ]; then
  # App Store Connect API key stored with `xcrun notarytool store-credentials`.
  echo "==> notarizing dmg (keychain profile $NOTARY_PROFILE)"
  xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
elif [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]; then
  echo "==> notarizing dmg"
  xcrun notarytool submit "$DMG" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
  xcrun stapler staple "$DMG"
fi
if [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  echo "==> checks"
  codesign --verify --deep --strict "$APP" && echo "app signature ok"
  spctl --assess --type execute -vv "$APP" 2>&1 | head -2 || true
  spctl --assess --type open --context context:primary-signature -vv "$DMG" 2>&1 | head -2 || true
fi

# Self-update (POOL32): Tauri signs the app archive with our updater key
# when TAURI_SIGNING_PRIVATE_KEY is set; publish the archive and a manifest
# under data.meshkore.com/downloads/updates/.
TARBALL="$TRAY_TARGET/$TRIPLE/release/bundle/macos/MeshKore LLM.app.tar.gz"
if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] && [ -f "$TARBALL" ] && [ -f "$TARBALL.sig" ]; then
  echo "==> update artifacts"
  UPD="$DIST/updates"
  mkdir -p "$UPD"
  NAME="meshkore-llm-${VERSION}-darwin-aarch64.app.tar.gz"
  cp "$TARBALL" "$UPD/$NAME"
  python3 - "$UPD" "$NAME" "$VERSION" "$TARBALL.sig" <<'PY'
import json, sys, datetime
upd, name, version, sig = sys.argv[1:]
manifest = {
    "version": version,
    "notes": f"MeshKore LLM {version}",
    "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "platforms": {"darwin-aarch64": {
        "signature": open(sig).read().strip(),
        "url": f"https://data.meshkore.com/downloads/updates/{name}",
    }},
}
json.dump(manifest, open(f"{upd}/darwin-aarch64.json", "w"), indent=2)
print(f"{upd}/darwin-aarch64.json")
PY
fi

echo
echo "App: $APP"
echo "DMG: $DMG"

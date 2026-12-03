#!/usr/bin/env bash
# Mac App Store package of the store build (POOL50/52): the app sandboxed,
# the node and engines inheriting its sandbox, the provisioning profile
# embedded, and a .pkg signed for App Store Connect.
#
#   scripts/package-mas.sh            # after scripts/package-macos.sh has
#                                     # fetched the engines once
#
# Needs in the keychain: "3rd Party Mac Developer Application" and
# "3rd Party Mac Developer Installer" (team L8N2VZD89J), HYVERK_APPLE_SIGNER
# set to the certificate holder name, and the profile
# at MAS_PROFILE (default: ../.meshkore/credentials/apple/meshkore-llm-mas.provisionprofile).
# Upload: xcrun altool --upload-app -f dist/MeshKore-LLM_<v>.pkg -t macos
#         --apiKey <id> --apiIssuer <issuer>   (key in ~/.appstoreconnect/private_keys)
set -euo pipefail
TRIPLE=aarch64-apple-darwin
TEAM=L8N2VZD89J
BUNDLE_ID=com.meshkore.hyverk
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TRAY="$ROOT/client/tray"
SRC_TAURI="$TRAY/src-tauri"
SIGNER="${HYVERK_APPLE_SIGNER:?set HYVERK_APPLE_SIGNER to the signing certificate holder name}"
APP_ID="3rd Party Mac Developer Application: $SIGNER ($TEAM)"
PKG_ID="3rd Party Mac Developer Installer: $SIGNER ($TEAM)"
PROFILE="${MAS_PROFILE:-$ROOT/../.meshkore/credentials/apple/meshkore-llm-mas.provisionprofile}"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$SRC_TAURI/tauri.conf.json")"
[ -f "$PROFILE" ] || { echo "no provisioning profile at $PROFILE" >&2; exit 1; }
[ -x "$SRC_TAURI/engines/llama-server" ] || { echo "no engines: run scripts/package-macos.sh once" >&2; exit 1; }

echo "==> hyverk-node $VERSION"
HYVERK_VERSION="$VERSION" HYVERK_PACKAGED=1 cargo build --release --locked -p hyverk-node --manifest-path "$ROOT/Cargo.toml"
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
mkdir -p "$SRC_TAURI/binaries"
cp "$TARGET_DIR/release/hyverk-node" "$SRC_TAURI/binaries/hyverk-node-$TRIPLE"

echo "==> store build of the app"
cd "$TRAY"
npm ci --no-audit --no-fund
npx tauri build --target "$TRIPLE" --bundles app --features store \
  --config '{"bundle":{"createUpdaterArtifacts":false,"macOS":{"signingIdentity":null,"hardenedRuntime":false}}}'
TRAY_TARGET="$(cargo metadata --format-version 1 --no-deps --manifest-path "$SRC_TAURI/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BUILT="$TRAY_TARGET/$TRIPLE/release/bundle/macos/MeshKore LLM.app"

STAGE="$(mktemp -d)"
APP="$STAGE/MeshKore LLM.app"
cp -R "$BUILT" "$APP"
PL="$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Delete :LSApplicationCategoryType" "$PL" 2>/dev/null || true
/usr/libexec/PlistBuddy -c "Add :LSApplicationCategoryType string public.app-category.developer-tools" "$PL"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $VERSION" "$PL" 2>/dev/null || /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $VERSION" "$PL"
cp "$PROFILE" "$APP/Contents/embedded.provisionprofile"
xattr -cr "$APP"

ENT_APP="$STAGE/app.entitlements"
python3 - "$SRC_TAURI/entitlements.store.plist" "$ENT_APP" "$TEAM" "$BUNDLE_ID" <<'PY'
import plistlib, sys
e = plistlib.load(open(sys.argv[1], "rb"))
e["com.apple.application-identifier"] = f"{sys.argv[3]}.{sys.argv[4]}"
e["com.apple.developer.team-identifier"] = sys.argv[3]
plistlib.dump(e, open(sys.argv[2], "wb"))
PY

echo "==> signing (sandbox; helpers inherit it)"
ENG="$APP/Contents/Resources/engines"
for f in "$ENG"/*; do
  if file "$f" | grep -q Mach-O; then
    codesign --force --timestamp --sign "$APP_ID" --entitlements "$SRC_TAURI/entitlements.inherit.plist" "$f"
  fi
done
# The node runs an engine only when it matches its pin: pin after signing.
(cd "$ENG" && shasum -a 256 llama-server ggml-rpc-server > SHA256SUMS)
codesign --force --timestamp --sign "$APP_ID" --entitlements "$SRC_TAURI/entitlements.inherit.plist" "$APP/Contents/MacOS/hyverk-node"
codesign --force --timestamp --sign "$APP_ID" --entitlements "$ENT_APP" "$APP"
codesign --verify --deep --strict "$APP" && echo "app signature ok"
codesign -d --entitlements - "$APP" 2>/dev/null | grep -q app-sandbox && echo "sandboxed"

echo "==> pkg"
DIST="$ROOT/dist"; mkdir -p "$DIST"
PKG="$DIST/MeshKore-LLM_${VERSION}.pkg"
productbuild --component "$APP" /Applications --sign "$PKG_ID" "$PKG"
rm -rf "$STAGE"
ls -la "$PKG"

#!/usr/bin/env bash
# Sign the node release (POOL40):
#
#   scripts/release-node.sh
#
# Takes every dist/node/hyverk-node-<version>-<platform>.tar.gz of the
# version in tauri.conf.json (built by scripts/package-node.sh on macOS and
# Linux and scripts/package-node-windows.ps1 on Windows, then copied here)
# and dist/MeshKore-LLM_<version>_aarch64.dmg if present, writes
# dist/node/manifest.json, signs it with the release key and checks the
# signature against the key built into the node. Prints the uploads; it
# does not upload.
#
# The release key's secret is $MESHKORE_CREDENTIALS/node-release.key (hex,
# from `hyverk-node release keygen`); its public half is
# shared/pool/release-key.pub, which the node, install.sh and install.ps1
# carry. Never commit the secret.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRED="${MESHKORE_CREDENTIALS:-$ROOT/../.meshkore/credentials}"
KEY="$CRED/node-release.key"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/client/tray/src-tauri/tauri.conf.json")"
OUT="$ROOT/dist/node"
[ -f "$KEY" ] || { echo "no release key at $KEY (hyverk-node release keygen $KEY)" >&2; exit 1; }
grep -qi '^unset' "$ROOT/shared/pool/release-key.pub" && { echo "shared/pool/release-key.pub is UNSET: put the key's public half there and rebuild" >&2; exit 1; }

cargo build -q --release --locked -p hyverk-node --manifest-path "$ROOT/Cargo.toml"
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
NODE="$TARGET_DIR/release/hyverk-node"

DMG="$ROOT/dist/MeshKore-LLM_${VERSION}_aarch64.dmg"
[ -f "$DMG" ] && cp "$DMG" "$OUT/"
ls "$OUT"/hyverk-node-"$VERSION"-*.tar.gz >/dev/null 2>&1 || { echo "no packages for $VERSION in $OUT" >&2; exit 1; }
# install.sh (Linux) and install.ps1 (Windows) read this same manifest: a
# release without their packages breaks every new install there (W1 2b).
missing=""
ls "$OUT"/hyverk-node-"$VERSION"-linux-*.tar.gz >/dev/null 2>&1 || missing="$missing linux"
ls "$OUT"/hyverk-node-"$VERSION"-windows-x86_64-*.tar.gz >/dev/null 2>&1 || missing="$missing windows"
if [ -n "$missing" ] && [ "${HYVERK_RELEASE_PLATFORMS_OK:-}" != macos ]; then
  echo "REFUSING: no packages for:$missing. install.sh/install.ps1 would fail on those systems." >&2
  echo "Build them (W1 2b) or, for a hotfix only, set HYVERK_RELEASE_PLATFORMS_OK=macos." >&2
  exit 1
fi
# Source builds rebuild from this exact commit (POOL44): it must be clean
# and on our origin, or a node could not fetch it.
COMMIT="$(git -C "$ROOT" rev-parse HEAD)"
[ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no)" ] || { echo "uncommitted changes: commit and push before releasing" >&2; exit 1; }
git -C "$ROOT" fetch -q origin
git -C "$ROOT" branch -r --contains "$COMMIT" | grep -q 'origin/' || { echo "$COMMIT is not on origin: push it first" >&2; exit 1; }
HYVERK_SOURCE_COMMIT="$COMMIT" RELEASE_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$NODE" release manifest "$VERSION" "$OUT"
"$NODE" release sign "$KEY" "$OUT/manifest.json"
# The node's own key, not the one just used: catches a release key that is
# not the one the shipped node and scripts trust.
"$NODE" release verify "$OUT/manifest.json"
cat "$OUT/manifest.json"
echo
echo "Upload, then read each back and compare sha256 (W1):"
for f in "$OUT"/hyverk-node-"$VERSION"-*.tar.gz "$OUT/MeshKore-LLM_${VERSION}_aarch64.dmg"; do
  [ -f "$f" ] && echo "  wrangler r2 object put meshkore-data/downloads/node/$(basename "$f") --file '$f' --remote"
done
echo "  # last, so nobody sees a manifest whose files are not there yet:"
echo "  wrangler r2 object put meshkore-data/downloads/node/manifest.json.sig --file '$OUT/manifest.json.sig' --remote"
echo "  wrangler r2 object put meshkore-data/downloads/node/manifest.json --file '$OUT/manifest.json' --remote"

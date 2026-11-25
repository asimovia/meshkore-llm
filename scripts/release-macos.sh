#!/usr/bin/env bash
# Signed, notarized, self-updating macOS build (POOL32, runbook W1).
#
#   scripts/release-macos.sh
#
# Reads the operator's credentials folder (default ../.meshkore/credentials,
# index in its CATALOG.md): Developer ID in the login keychain, the App Store
# Connect key for notarization (notarytool profile meshkore-llm-notary) and
# the Tauri updater key. Writes dist/MeshKore-LLM_<v>_aarch64.dmg and
# dist/updates/{meshkore-llm-<v>-darwin-aarch64.app.tar.gz,darwin-aarch64.json}.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRED="${MESHKORE_CREDENTIALS:-$ROOT/../.meshkore/credentials}"
set -a
# shellcheck disable=SC1091
. "$CRED/apple/notary.env"
# shellcheck disable=SC1091
. "$CRED/tauri-updater.env"
set +a
export APPLE_API_KEY="$APPLE_API_KEY_ID"
export APPLE_API_KEY_PATH="$CRED/apple/AuthKey_${APPLE_API_KEY_ID}.p8"
export NOTARY_PROFILE=meshkore-llm-notary
export TAURI_SIGNING_PRIVATE_KEY="$(cat "$CRED/tauri-updater.key")"
exec "$ROOT/scripts/package-macos.sh"

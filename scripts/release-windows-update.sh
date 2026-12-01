#!/usr/bin/env bash
# The Windows app's self-update feed (POOL58, runbook W1):
#
#   scripts/release-windows-update.sh <MeshKore LLM_<v>_x64-setup.exe>
#
# The setup comes from the CI build of the release commit (workflow
# "desktop", artifact hyverk-windows). This signs it with the Tauri updater
# key, here on the Mac where the key lives, and writes:
#   dist/updates/meshkore-llm-<v>-windows-x86_64-setup.exe (+ .sig)
#   dist/updates/windows-x86_64.json
#   dist/node/MeshKore-LLM_<v>_x64-setup.exe   (for the release manifest)
# Upload the setup first and windows-x86_64.json last: once the JSON is up,
# every Windows app installs the setup on its next check. Until 0.1.35 this
# JSON was never published and Windows apps could not update (404).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRED="${MESHKORE_CREDENTIALS:-$ROOT/../.meshkore/credentials}"
SETUP="${1:?usage: release-windows-update.sh <setup.exe>}"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/client/tray/src-tauri/tauri.conf.json")"
case "$(basename "$SETUP")" in
  *"_${VERSION}_x64-setup.exe") ;;
  *) echo "$SETUP is not the $VERSION setup" >&2; exit 1 ;;
esac
UPD="$ROOT/dist/updates"
mkdir -p "$UPD" "$ROOT/dist/node"
NAME="meshkore-llm-${VERSION}-windows-x86_64-setup.exe"
cp "$SETUP" "$UPD/$NAME"
cp "$SETUP" "$ROOT/dist/node/MeshKore-LLM_${VERSION}_x64-setup.exe"
set -a
# shellcheck disable=SC1091
. "$CRED/tauri-updater.env"
set +a
TAURI_SIGNING_PRIVATE_KEY="$(cat "$CRED/tauri-updater.key")" \
  npx --prefix "$ROOT/client/tray" tauri signer sign "$UPD/$NAME" >/dev/null
[ -s "$UPD/$NAME.sig" ] || { echo "no signature written" >&2; exit 1; }
python3 - "$UPD" "$NAME" "$VERSION" <<'PY'
import json, sys, datetime
upd, name, version = sys.argv[1:]
sig = open(f"{upd}/{name}.sig").read().strip()
feed = {
    "version": version,
    "notes": f"MeshKore LLM {version}",
    "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "platforms": {"windows-x86_64": {"signature": sig, "url": f"https://data.meshkore.com/downloads/updates/{name}"}},
}
open(f"{upd}/windows-x86_64.json", "w").write(json.dumps(feed, indent=2) + "\n")
PY
cat "$UPD/windows-x86_64.json"
echo
echo "Upload (setup first, feed last), then read each back and compare sha256:"
echo "  wrangler r2 object put meshkore-data/downloads/updates/$NAME --file '$UPD/$NAME' --remote"
echo "  wrangler r2 object put meshkore-data/downloads/updates/windows-x86_64.json --file '$UPD/windows-x86_64.json' --remote"

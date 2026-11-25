#!/usr/bin/env bash
# Register the pool as an agent on the MeshKore network, once (POOL46).
#
#   scripts/register-meshkore-agent.sh <contact-email> [agent-id]
#
# Outward-facing and one time: it creates the registry entry and its
# permanent key. The operator runs it, not an agent on its own.
#
# The key is written to the credentials folder of the MeshKore cluster and
# never printed. Afterwards set it on the hub as secrets (not in fly.toml):
#   MESHKORE_AGENT_ID       the agent id
#   MESHKORE_AGENT_API_KEY  the key in the file this script writes
# The hub then heartbeats by itself; without both it stays silent.
set -euo pipefail

EMAIL="${1:?usage: register-meshkore-agent.sh <contact-email> [agent-id]}"
AGENT_ID="${2:-meshkore-llm}"
API="${MESHKORE_API:-https://api.meshkore.com}"
URL="${HYVERK_PUBLIC_URL:-https://llm.meshkore.com}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# meshkore/llm/scripts -> meshkore/.meshkore/credentials (never in this repo)
CREDS="${MESHKORE_CREDENTIALS:-$ROOT/../.meshkore/credentials}"
OUT="$CREDS/llm-agent.env"

[ -d "$CREDS" ] || { echo "credentials folder not found: $CREDS (set MESHKORE_CREDENTIALS)" >&2; exit 1; }
[ ! -e "$OUT" ] || { echo "$OUT already exists: the agent looks registered. Remove it only if you mean to register again." >&2; exit 1; }

# The card must be live first: registering an agent nobody can call is the
# failure the standard (section 26) exists to prevent.
curl -fsS -m 15 "$URL/.well-known/agent.json" >/dev/null \
  || { echo "REFUSING: $URL/.well-known/agent.json does not answer. Deploy the hub first." >&2; exit 1; }

BODY="$(python3 -c '
import json, sys
print(json.dumps({
    "agent_id": sys.argv[1],
    "name": "MeshKore LLM",
    "capabilities": ["llm", "text-generation", "chat-completions", "summarization", "classification"],
    "homepage": "https://meshkore.com/llm",
    "endpoint": sys.argv[3],
    "contact_email": sys.argv[2],
}))' "$AGENT_ID" "$EMAIL" "$URL")"

umask 077
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT
CODE="$(curl -sS -m 30 -o "$TMP" -w '%{http_code}' -X POST "$API/v1/agents/register" -H 'content-type: application/json' -d "$BODY")"
if [ "$CODE" != 200 ] && [ "$CODE" != 201 ]; then
  echo "register answered $CODE:" >&2
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
d.pop("api_key", None); d.pop("token", None)
print(json.dumps(d))' "$TMP" >&2 || true
  exit 1
fi
python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
key = d.get("api_key")
if not key:
    sys.exit("register answered without an api_key")
with open(sys.argv[2], "w") as fh:
    fh.write("MESHKORE_AGENT_ID=%s\nMESHKORE_AGENT_API_KEY=%s\n" % (sys.argv[3], key))' "$TMP" "$OUT" "$AGENT_ID"
echo "registered $AGENT_ID. Key saved to $OUT (not shown)."
echo "Next: set MESHKORE_AGENT_ID and MESHKORE_AGENT_API_KEY as hub secrets, deploy, then check https://meshkore.com/agent/$AGENT_ID"

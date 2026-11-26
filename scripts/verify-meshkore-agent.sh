#!/usr/bin/env bash
# Check, from outside, that the pool is a working MeshKore agent (POOL46).
#
#   scripts/verify-meshkore-agent.sh [--call] [base-url] [agent-id]
#
# Run it after the hub is deployed and the agent registered. It reads only
# public things and needs no key of ours:
#   1. the card answers, with open CORS, and says whether the pool serves;
#   2. every skill in the card is at POST <url>/v1/<skill-id>
#      (401 while serving, 503 while not; 404/405/5xx fail), standard §26;
#   3. the registry knows the agent and what it says about it (§27);
#   4. the Oracle returns it for a plain question;
#   5. with --call: a stranger with a fresh key asks, is answered and pays
#      (server/pool-hub/examples/call_agent.rs). This uses up the welcome
#      package of the network you run it from; do it once per check.
set -uo pipefail

CALL=0
[ "${1:-}" = "--call" ] && { CALL=1; shift; }
BASE="${1:-https://llm.meshkore.com}"; BASE="${BASE%/}"
AGENT="${2:-meshkore-llm}"
API="${MESHKORE_API:-https://api.meshkore.com}"
ORACLE="${MESHKORE_ORACLE:-https://meshkore-oracle.example.workers.dev}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FAIL=0
ok()   { printf '  ok    %s\n' "$*"; }
bad()  { printf '  FAIL  %s\n' "$*"; FAIL=1; }
note() { printf '  note  %s\n' "$*"; }

echo "1. card  $BASE/.well-known/agent.json"
CARD="$(mktemp)"; trap 'rm -f "$CARD" "$CARD.h"' EXIT
CODE="$(curl -sS -m 20 -D "$CARD.h" -o "$CARD" -w '%{http_code}' "$BASE/.well-known/agent.json" || echo 000)"
if [ "$CODE" = 200 ]; then ok "200"; else bad "card answered $CODE"; fi
grep -qi '^access-control-allow-origin: \*' "$CARD.h" 2>/dev/null && ok "open CORS" || bad "no open CORS on the card"
python3 - "$CARD" "$BASE" <<'PY' || FAIL=1
import json, sys
try:
    c = json.load(open(sys.argv[1]))
except Exception as e:
    print("  FAIL  card is not JSON:", e); sys.exit(1)
bad = False
if c.get("url", "").rstrip("/") != sys.argv[2]:
    print(f"  FAIL  card.url is {c.get('url')!r}, expected {sys.argv[2]!r}"); bad = True
print("  note  available now:", c.get("availability", {}).get("now"), "| model:", (c.get("model") or {}).get("name"))
print("  note  pricing:", c.get("pricing", {}).get("credit"), "| welcome credits:", c.get("pricing", {}).get("welcome_credits"))
ids = [s.get("id") for s in c.get("skills", [])]
print("  " + ("ok   " if ids else "FAIL ") + " skills:", ", ".join(map(str, ids)) or "none")
open(sys.argv[1] + ".skills", "w").write("".join(i + "\n" for i in ids))
sys.exit(1 if bad or not ids else 0)
PY

echo "2. skills at POST $BASE/v1/<skill-id>"
SERVING=1
while IFS= read -r SKILL; do
  [ -n "$SKILL" ] || continue
  CODE="$(curl -sS -m 20 -o /dev/null -w '%{http_code}' -X POST "$BASE/v1/$SKILL" -H 'content-type: application/json' -d '{}' || echo 000)"
  case "$CODE" in
    401) ok "$SKILL: 401 without a signature (route exists, pool serving)";;
    503) note "$SKILL: 503 (route exists, pool not serving now)"; SERVING=0;;
    *)   bad "$SKILL: answered $CODE";;
  esac
done < "$CARD.skills"
rm -f "$CARD.skills"

echo "3. registry  $API/v1/agents/$AGENT"
curl -sS -m 20 -o "$CARD.reg" "$API/v1/agents/$AGENT" || true
python3 - "$CARD.reg" <<'PY' || FAIL=1
import json, sys
try:
    a = json.load(open(sys.argv[1]))
except Exception:
    print("  FAIL  the registry does not know this agent (not registered yet?)"); sys.exit(1)
if not isinstance(a, dict) or a.get("error"):
    print("  FAIL  registry:", a.get("error") if isinstance(a, dict) else a); sys.exit(1)
print("  ok    registered")
for k in ("online", "operational", "last_operational_at", "endpoint", "url"):
    if k in a:
        print(f"  note  {k}: {a[k]}")
PY
rm -f "$CARD.reg"

echo "4. oracle  $ORACLE/v1/search"
FOUND="$(curl -sS -m 30 -X POST "$ORACLE/v1/search" -H 'content-type: application/json' \
  -d '{"prompt":"an open-weight language model I can send a prompt to and get an answer"}' | grep -c "\"$AGENT\"" || true)"
if [ "${FOUND:-0}" -gt 0 ]; then ok "the Oracle returns $AGENT"; else bad "the Oracle does not return $AGENT for an LLM question"; fi

if [ "$CALL" = 1 ]; then
  echo "5. a stranger's call"
  if [ "$SERVING" = 0 ]; then
    note "skipped: the pool is not serving, the call would only get 503"
  elif (cd "$ROOT" && cargo run -q -p hyverk-pool-hub --example call_agent -- "$BASE"); then
    ok "asked, answered, paid"
  else
    bad "the call from outside did not work"
  fi
fi

[ "$FAIL" = 0 ] && echo "all checks passed" || echo "some checks FAILED"
exit "$FAIL"

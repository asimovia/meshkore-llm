#!/usr/bin/env bash
# End-to-end test of server/pool-hub/site/install.sh (POOL40), on this
# machine, with no network and no service manager:
#
#   scripts/test-install.sh
#
# A throwaway release key signs a fake release on a file:// mirror. The
# script must install it, leave a second run alone, update to a newer
# release, and refuse a manifest edited after signing, a package whose
# SHA-256 differs, and an engine that does not match its pin (negative
# controls), with both Ed25519 verifiers (OpenSSL 3 and the embedded
# Python). The launcher falls back to the last good version after three
# failed starts. --uninstall removes the install and keeps the state.
# Runs under dash too when present (the script is POSIX sh).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/server/pool-hub/site/install.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT

cargo build -q -p hyverk-node --manifest-path "$ROOT/Cargo.toml"
NODE="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/hyverk-node"
KEY_HEX="$("$NODE" release keygen "$T/release.key")"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) PLATFORM=macos-arm64 ;;
  Linux-x86_64) PLATFORM=linux-x86_64-cpu ;;
  Linux-aarch64) PLATFORM=linux-arm64-cpu ;;
  *) echo "skip: no test platform for $(uname -sm)"; exit 0 ;;
esac
MIRROR="$T/mirror"
mkdir -p "$MIRROR"

# A fake release: a node that fails (to drive the launcher), pinned engines.
release() { # version [bad-pin]
  local v="$1" src="$T/src-$1"
  mkdir -p "$src/engines"
  printf '#!/bin/sh\necho "stub node %s $*"\nexit 1\n' "$v" > "$src/hyverk-node"
  printf '#!/bin/sh\necho llama-server %s\n' "$v" > "$src/engines/llama-server"
  printf '#!/bin/sh\necho rpc %s\n' "$v" > "$src/engines/ggml-rpc-server"
  chmod 755 "$src/hyverk-node" "$src/engines/"*
  (cd "$src/engines" && shasum -a 256 llama-server ggml-rpc-server > SHA256SUMS)
  [ "${2:-}" = bad-pin ] && echo "tampered" >> "$src/engines/llama-server"
  rm -f "$MIRROR"/*.tar.gz
  tar -C "$src" -czf "$MIRROR/hyverk-node-$v-$PLATFORM.tar.gz" hyverk-node engines
  "$NODE" release manifest "$v" "$MIRROR" >/dev/null
  # The manifest keeps the real URLs; test mode maps them to the mirror.
  "$NODE" release sign "$T/release.key" "$MIRROR/manifest.json" >/dev/null 2>"$T/sign.err" || { cat "$T/sign.err"; exit 1; }
}

INSTALL="$T/root"
run() { # verifier [args...]
  local verifier="$1"; shift
  env HYVERK_INSTALL_TEST_KEY="$KEY_HEX" HYVERK_INSTALL_TEST_MIRROR="file://$MIRROR" \
    HYVERK_INSTALL_TEST_NO_SERVICE=1 HYVERK_INSTALL_TEST_SKIP_CODESIGN=1 \
    HYVERK_INSTALL_TEST_APP="$T/no-app" HYVERK_INSTALL_TEST_VERIFIER="$verifier" \
    HYVERK_INSTALL_ROOT="$INSTALL" HYVERK_STATE_DIR="$T/state" \
    ${SH:-sh} "$SCRIPT" --headless "$@" > "$T/out" 2>&1
}
expect_ok() { run "$@" || { cat "$T/out"; echo "FAIL: expected success ($*)"; exit 1; }; }
expect_fail() { # pattern verifier args
  local pat="$1"; shift
  if run "$@"; then cat "$T/out"; echo "FAIL: expected refusal"; exit 1; fi
  grep -q "$pat" "$T/out" || { cat "$T/out"; echo "FAIL: expected \"$pat\""; exit 1; }
}
current() { cat "$INSTALL/current"; }

verifiers=(python)
if openssl genpkey -algorithm ed25519 -out "$T/p.pem" >/dev/null 2>&1; then verifiers+=(openssl); else echo "note: no OpenSSL with Ed25519 here; testing the Python verifier only"; fi
shells=(sh)
command -v dash >/dev/null && shells+=(dash)

for SH in "${shells[@]}"; do
for V in "${verifiers[@]}"; do
  rm -rf "$INSTALL" "$MIRROR"/*
  echo "--- $SH, $V verifier"
  release 0.1.30
  expect_ok "$V"
  [ "$(current)" = 0.1.30 ] && [ -x "$INSTALL/versions/0.1.30/hyverk-node" ] || { echo "FAIL: not installed"; exit 1; }
  grep -q "\"platform\":\"$PLATFORM\"" "$INSTALL/install.json" || { echo "FAIL: install.json"; exit 1; }

  # Idempotent: nothing downloaded the second time.
  expect_ok "$V"
  grep -q "already in place" "$T/out" || { cat "$T/out"; echo "FAIL: re-run downloaded again"; exit 1; }

  # Negative control: a manifest edited after signing.
  cp "$MIRROR/manifest.json" "$T/m.json"
  sed -i.bak 's/"version": "0.1.30"/"version": "0.1.39"/' "$MIRROR/manifest.json"
  expect_fail "signature does not verify" "$V"
  cp "$T/m.json" "$MIRROR/manifest.json"

  # Negative control: a package that is not the one the manifest signed.
  cp "$MIRROR/hyverk-node-0.1.30-$PLATFORM.tar.gz" "$T/good.tgz"
  release 0.1.31
  cp "$T/good.tgz" "$MIRROR/hyverk-node-0.1.31-$PLATFORM.tar.gz"
  expect_fail "does not match the signed manifest" "$V"
  [ "$(current)" = 0.1.30 ] || { echo "FAIL: a refused update moved current"; exit 1; }

  # Negative control: an engine that does not match its pin.
  release 0.1.32 bad-pin
  expect_fail "does not match its pin" "$V"
  [ ! -e "$INSTALL/versions/0.1.32" ] || { echo "FAIL: a refused package was left installed"; exit 1; }

  # A good newer release updates.
  release 0.1.33
  expect_ok "$V"
  [ "$(current)" = 0.1.33 ] || { echo "FAIL: did not update"; exit 1; }
  out="$("$INSTALL/hyverk-node" ctl status 2>/dev/null || true)"
  [ "$out" = "stub node 0.1.33 ctl status" ] || { echo "FAIL: wrapper runs $out"; exit 1; }
done
done

# The launcher: 0.1.33 never starts (the stub exits 1); after three tries it
# goes back to the good 0.1.30.
echo "--- launcher fallback"
echo 0.1.30 > "$INSTALL/good"
for _ in 1 2 3 4; do sh "$INSTALL/run.sh" >/dev/null 2>&1 || true; done
[ "$(current)" = 0.1.30 ] || { echo "FAIL: launcher did not fall back (current $(current))"; exit 1; }
out="$(sh "$INSTALL/run.sh" 2>/dev/null || true)"
[ "$out" = "stub node 0.1.30 pool" ] || { echo "FAIL: launcher does not run current: $out"; exit 1; }

echo "--- uninstall"
mkdir -p "$T/state" && echo keep > "$T/state/node.key"
expect_ok python --uninstall
[ ! -e "$INSTALL" ] && [ -f "$T/state/node.key" ] || { cat "$T/out"; echo "FAIL: uninstall"; exit 1; }

echo "install.sh: all checks passed"

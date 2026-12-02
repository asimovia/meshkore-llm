#!/usr/bin/env bash
# Every file an engine loads must ship beside it (2026-12-02: 0.1.37's
# llama-server linked Homebrew OpenSSL, which the signed app refuses and
# other Macs lack). Fails, naming the file, when any Mach-O in the given
# folder links a library under /opt/homebrew or /usr/local.
#
#   scripts/check-engine-libs.sh <folder>
set -euo pipefail
DIR="${1:?usage: check-engine-libs.sh <folder>}"
bad=0
for f in "$DIR"/*; do
  [ -f "$f" ] || continue
  file "$f" | grep -q Mach-O || continue
  if otool -L "$f" | tail -n +2 | grep -qE '/opt/homebrew|/usr/local'; then
    echo "$(basename "$f") links a library outside the bundle:" >&2
    otool -L "$f" | tail -n +2 | grep -E '/opt/homebrew|/usr/local' >&2
    bad=1
  fi
done
exit $bad

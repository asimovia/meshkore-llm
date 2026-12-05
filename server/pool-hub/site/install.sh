#!/bin/sh
# MeshKore LLM pool: install, update or remove a node on macOS or Linux.
#
#   curl -fsSL https://llm.meshkore.com/install.sh | sh
#   curl -fsSL https://llm.meshkore.com/install.sh | sh -s -- --no-lend
#   curl -fsSL https://llm.meshkore.com/install.sh | sh -s -- --uninstall
#
# What it does, in order:
#   1. Detects the OS, CPU and accelerator.
#   2. Downloads the release manifest from data.meshkore.com and checks its
#      Ed25519 signature against the release key below (also published at
#      https://llm.meshkore.com/join). Nothing is installed if it does not
#      verify.
#   3. Downloads this machine's build from data.meshkore.com only and checks
#      its size and SHA-256 against the signed manifest, then every engine
#      file against the pins packaged with it. On macOS also checks the code
#      signature and our Apple Team ID.
#   4. Installs without any window or prompt, starts the node, keeps it
#      running at login, and switches lending on.
# Re-running it updates; it is safe to run any number of times.
#
# Options:
#   --no-lend       install and run, but do not lend (use the pool only)
#   --share F       share of GPU memory to lend, 0.1 to 0.9 (default: keep)
#   --headless      macOS: the background node instead of the desktop app
#   --app           macOS: the desktop app (default on macOS)
#   --name NAME     label on the dashboard (default: the host name)
#   --wallet ID     earn into this wallet (mkw_ and 64 hex), the one made at
#                   https://llm.meshkore.com/contribute (or MESHKORE_WALLET)
#   --uninstall     stop and remove the node (keeps ~/.hyverk: identity, models)
#   --purge         with --uninstall, also delete ~/.hyverk
#   -h, --help
set -eu

RELEASE_KEY="@RELEASE_KEY@"
TEAM_ID="L8N2VZD89J"
MIRROR="https://data.meshkore.com/downloads/node"
API="http://127.0.0.1:17080"
APP="/Applications/MeshKore LLM.app"
LABEL="com.meshkore.hyverk-node"

say() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

LEND=1 SHARE="" MODE="" NAME="" UNINSTALL=0 PURGE=0 WALLET="${MESHKORE_WALLET:-}"
while [ $# -gt 0 ]; do
  case "$1" in
    --lend) LEND=1 ;;
    --no-lend) LEND=0 ;;
    --share) [ $# -ge 2 ] || die "--share needs a value"; SHARE="$2"; shift ;;
    --share=*) SHARE="${1#*=}" ;;
    --headless) MODE=headless ;;
    --app) MODE=app ;;
    --name) [ $# -ge 2 ] || die "--name needs a value"; NAME="$2"; shift ;;
    --name=*) NAME="${1#*=}" ;;
    --wallet) [ $# -ge 2 ] || die "--wallet needs a value"; WALLET="$2"; shift ;;
    --wallet=*) WALLET="${1#*=}" ;;
    --uninstall) UNINSTALL=1 ;;
    --purge) PURGE=1 ;;
    -h | --help) sed -n '2,32p' "$0" 2>/dev/null || echo "see https://llm.meshkore.com/join"; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done
case "$SHARE" in "" | 0.[1-9] | 0.[1-9][0-9]) ;; *) die "--share takes 0.1 to 0.9" ;; esac
if [ -n "$WALLET" ]; then
  printf '%s' "$WALLET" | grep -Eq '^mkw_[0-9a-f]{64}$' || die "--wallet takes mkw_ and 64 lowercase hex characters"
fi

# Test hooks (scripts/test-install.sh), never needed for a real install.
if [ -n "${HYVERK_INSTALL_TEST_KEY:-}${HYVERK_INSTALL_TEST_MIRROR:-}" ]; then
  warn "TEST MODE: release key or mirror overridden by the environment"
  RELEASE_KEY="${HYVERK_INSTALL_TEST_KEY:-$RELEASE_KEY}"
  MIRROR="${HYVERK_INSTALL_TEST_MIRROR:-$MIRROR}"
fi
NO_SERVICE="${HYVERK_INSTALL_TEST_NO_SERVICE:-}"
APP="${HYVERK_INSTALL_TEST_APP:-$APP}"

# --- where ------------------------------------------------------------------
case "$(uname -s)" in
  Darwin) OS=macos ;;
  Linux) OS=linux ;;
  *) die "this script is for macOS and Linux; on Windows run install.ps1 (see https://llm.meshkore.com/join)" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) ARCH=arm64 ;;
  x86_64 | amd64) ARCH=x86_64 ;;
  *) die "unsupported CPU $(uname -m)" ;;
esac
STATE="${HYVERK_STATE_DIR:-$HOME/.hyverk}"
ROOT="${HYVERK_INSTALL_ROOT:-$STATE/node}"
if [ "$OS" = macos ]; then
  [ "$ARCH" = arm64 ] || die "macOS needs Apple silicon (M1 or later)"
  ACCEL=metal
  [ -n "$MODE" ] || MODE=app
else
  MODE=headless
  if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; then
    ACCEL=cuda
  elif { command -v ldconfig >/dev/null 2>&1 && ldconfig -p 2>/dev/null | grep -q 'libvulkan\.so\.1'; } \
    || ls /usr/lib/*/libvulkan.so.1 /usr/lib64/libvulkan.so.1 /usr/lib/libvulkan.so.1 >/dev/null 2>&1; then
    ACCEL=vulkan
  else
    ACCEL=cpu
  fi
fi

TMP="$(mktemp -d 2>/dev/null || mktemp -d -t hyverk)"
trap 'rm -rf "$TMP"' EXIT INT TERM

# --- helpers ----------------------------------------------------------------
fetch() { # url dest
  case "$1" in
    https://*) curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --connect-timeout 15 -o "$2" "$1" ;;
    *) [ -n "${HYVERK_INSTALL_TEST_MIRROR:-}" ] || die "refusing non-https URL $1"; curl -fsSL -o "$2" "$1" ;;
  esac
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

size_of() { wc -c < "$1" | tr -d ' '; }

hex2bin() { # hex -> stdout bytes
  if command -v perl >/dev/null 2>&1; then perl -e 'print pack("H*", $ARGV[0])' "$1"
  elif command -v xxd >/dev/null 2>&1; then printf '%s' "$1" | xxd -r -p
  else return 1; fi
}

# A python3 that runs without prompting: on macOS /usr/bin/python3 is a stub
# that opens an installer window unless the developer tools are there.
have_python() {
  command -v python3 >/dev/null 2>&1 || return 1
  if [ "$OS" = macos ] && [ "$(command -v python3)" = /usr/bin/python3 ]; then
    xcode-select -p >/dev/null 2>&1 || return 1
  fi
  python3 -c 'import hashlib' >/dev/null 2>&1
}

# Ed25519 (RFC 8032) verification in plain Python, for machines whose
# OpenSSL cannot do Ed25519 (macOS ships LibreSSL 3.3).
verify_python() { # keyhex sighex file
  python3 - "$1" "$2" "$3" <<'PY'
import hashlib, sys
p = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
def inv(x): return pow(x, p - 2, p)
d = -121665 * inv(121666) % p
SQRT_M1 = pow(2, (p - 1) // 4, p)
def add(P, Q):
    A = (P[1] - P[0]) * (Q[1] - Q[0]) % p
    B = (P[1] + P[0]) * (Q[1] + Q[0]) % p
    C = 2 * P[3] * Q[3] * d % p
    D = 2 * P[2] * Q[2] % p
    E, F, G, H = B - A, D - C, D + C, B + A
    return (E * F % p, G * H % p, F * G % p, E * H % p)
def mul(s, P):
    Q = (0, 1, 1, 0)
    while s > 0:
        if s & 1: Q = add(Q, P)
        P = add(P, P); s >>= 1
    return Q
def equal(P, Q):
    return (P[0] * Q[2] - Q[0] * P[2]) % p == 0 and (P[1] * Q[2] - Q[1] * P[2]) % p == 0
def recover_x(y, sign):
    if y >= p: return None
    x2 = (y * y - 1) * inv(d * y * y + 1) % p
    if x2 == 0: return None if sign else 0
    x = pow(x2, (p + 3) // 8, p)
    if (x * x - x2) % p: x = x * SQRT_M1 % p
    if (x * x - x2) % p: return None
    if (x & 1) != sign: x = p - x
    return x
def decompress(s):
    if len(s) != 32: return None
    y = int.from_bytes(s, "little"); sign = y >> 255; y &= (1 << 255) - 1
    x = recover_x(y, sign)
    return None if x is None else (x, y, 1, x * y % p)
gy = 4 * inv(5) % p
G = (recover_x(gy, 0), gy, 1, recover_x(gy, 0) * gy % p)
try:
    pub = bytes.fromhex(sys.argv[1]); sig = bytes.fromhex(sys.argv[2])
except ValueError:
    sys.exit(1)
msg = open(sys.argv[3], "rb").read()
A = decompress(pub); R = decompress(sig[:32]) if len(sig) == 64 else None
if A is None or R is None: sys.exit(1)
s = int.from_bytes(sig[32:], "little")
if s >= L: sys.exit(1)
h = int.from_bytes(hashlib.sha512(sig[:32] + pub + msg).digest(), "little") % L
sys.exit(0 if equal(mul(s, G), add(R, mul(h, A))) else 1)
PY
}

verify_openssl() { # keyhex sighex file
  command -v openssl >/dev/null 2>&1 || return 2
  # Ed25519 support at all? (LibreSSL and OpenSSL 1.0 lack it)
  openssl genpkey -algorithm ed25519 -out "$TMP/probe.pem" >/dev/null 2>&1 || return 2
  hex2bin "302a300506032b6570032100$1" > "$TMP/pub.der" || return 2
  hex2bin "$2" > "$TMP/sig.bin" || return 2
  openssl pkeyutl -verify -pubin -inkey "$TMP/pub.der" -keyform DER -rawin -in "$3" -sigfile "$TMP/sig.bin" >/dev/null 2>&1
}

# 0: verified. Dies when the signature is bad. 3: nothing here can check
# Ed25519 (the caller decides whether another check stands in).
verify_manifest() { # file sigfile
  sig="$(tr -d ' \r\n' < "$2")"
  case "$RELEASE_KEY" in
    *@* | UNSET | "") die "this installer has no release key; download it from https://llm.meshkore.com/install.sh" ;;
  esac
  rc=2
  [ "${HYVERK_INSTALL_TEST_VERIFIER:-}" = python ] || { rc=0; verify_openssl "$RELEASE_KEY" "$sig" "$1" || rc=$?; }
  [ "${HYVERK_INSTALL_TEST_VERIFIER:-}" = openssl ] && [ "$rc" = 2 ] && die "TEST MODE: no OpenSSL with Ed25519 here"
  [ "$rc" = 0 ] && return 0
  [ "$rc" = 2 ] || die "the release manifest's signature does not verify: refusing to install"
  if have_python; then
    verify_python "$RELEASE_KEY" "$sig" "$1" && return 0
    die "the release manifest's signature does not verify: refusing to install"
  fi
  return 3
}

# Read a value from the signed manifest (pretty JSON, our own format).
manifest_version() { sed -n 's/^  "version": "\([^"]*\)".*/\1/p' "$1" | head -1; }
artifact_field() { # file platform field
  awk -v key="\"$2\": {" -v field="\"$3\":" '
    index($0, key) { inside = 1; next }
    inside && index($0, "}") { exit }
    inside && index($0, field) {
      v = substr($0, index($0, field) + length(field)); gsub(/^[ \t"]+|[",\t ]+$/, "", v); print v; exit
    }' "$1"
}

check_pins() { # dir with engines/SHA256SUMS
  [ -f "$1/engines/SHA256SUMS" ] || die "package has no engines/SHA256SUMS"
  n=0
  while read -r want name; do
    [ -n "$want" ] || continue
    name="${name#\*}"
    case "$name" in */* | *..*) die "bad name in SHA256SUMS: $name" ;; esac
    [ "$(sha256 "$1/engines/$name")" = "$want" ] || die "engine file $name does not match its pin"
    n=$((n + 1))
  done < "$1/engines/SHA256SUMS"
  [ "$n" -gt 0 ] || die "SHA256SUMS pins nothing"
}

check_apple() { # path...: signed by our team (macOS)
  [ "$OS" = macos ] || return 0
  [ -z "${HYVERK_INSTALL_TEST_SKIP_CODESIGN:-}" ] || { warn "TEST MODE: code signature not checked"; return 0; }
  for f in "$@"; do
    codesign --verify --strict "$f" 2>/dev/null || die "$(basename "$f") is not validly signed"
    codesign -dv "$f" 2>&1 | grep -q "^TeamIdentifier=$TEAM_ID\$" || die "$(basename "$f") is not signed by MeshKore ($TEAM_ID)"
  done
}

api_up() { curl -fsS --max-time 3 "$API/status" >/dev/null 2>&1; }

wait_api() { # seconds
  i=0
  while [ "$i" -lt "$1" ]; do api_up && return 0; sleep 2; i=$((i + 2)); done
  return 1
}

service_stop() {
  if [ "$OS" = macos ]; then
    launchctl bootout "gui/$(id -u)/$LABEL" >/dev/null 2>&1 || true
  elif command -v systemctl >/dev/null 2>&1; then
    systemctl --user disable --now hyverk-node.service >/dev/null 2>&1 || true
  fi
  if [ -f "$ROOT/node.pid" ]; then kill "$(cat "$ROOT/node.pid")" 2>/dev/null || true; rm -f "$ROOT/node.pid"; fi
}

app_stop() {
  # The app's node stops its engines on this call; the app follows it.
  curl -fsS --max-time 5 -X POST "$API/control/shutdown" >/dev/null 2>&1 || true
  pkill -f "$APP/Contents/MacOS/hyverk" >/dev/null 2>&1 || true
}

# --- uninstall --------------------------------------------------------------
if [ "$UNINSTALL" = 1 ]; then
  say "Stopping the node"
  service_stop
  rm -f "$HOME/Library/LaunchAgents/$LABEL.plist" "$HOME/.config/systemd/user/hyverk-node.service"
  command -v systemctl >/dev/null 2>&1 && systemctl --user daemon-reload >/dev/null 2>&1 || true
  rm -rf "$ROOT"
  if [ "$OS" = macos ] && [ -d "$APP" ]; then
    say "Removing the desktop app"
    app_stop
    rm -rf "$APP"
    for f in "$HOME"/Library/LaunchAgents/*.plist; do
      [ -f "$f" ] && grep -q "MeshKore LLM.app" "$f" 2>/dev/null && { launchctl bootout "gui/$(id -u)" "$f" >/dev/null 2>&1 || true; rm -f "$f"; }
    done
  fi
  if [ "$PURGE" = 1 ]; then
    say "Deleting $STATE (identity key, settings, models)"
    rm -rf "$STATE"
  else
    say "Kept $STATE (identity key, settings, models); --purge deletes it"
  fi
  say "Uninstalled"
  exit 0
fi

# --- manifest ---------------------------------------------------------------
say "Checking the release manifest"
fetch "$MIRROR/manifest.json" "$TMP/manifest.json" || die "cannot download $MIRROR/manifest.json"
fetch "$MIRROR/manifest.json.sig" "$TMP/manifest.json.sig" || die "cannot download the manifest signature"
signed=1
verify_manifest "$TMP/manifest.json" "$TMP/manifest.json.sig" || signed=0
if [ "$signed" = 0 ]; then
  [ "$OS" = macos ] || die "cannot check Ed25519 here: install python3 or OpenSSL 3, then run this again"
  warn "no OpenSSL 3 or python3 to check the manifest signature; relying on Apple's code signature (Team $TEAM_ID) instead"
fi
VERSION="$(manifest_version "$TMP/manifest.json")"
[ -n "$VERSION" ] || die "manifest has no version"

# Never go back to an older release (POOL70): an old manifest is still
# validly signed, so a mirror that served one could roll a machine back to
# a version with a known bug. HYVERK_ALLOW_DOWNGRADE=1 lets the owner do it
# on purpose.
older_than() { # a b -> true when version a < version b (numeric x.y.z)
  awk -v a="$1" -v b="$2" 'BEGIN { n = split(a, x, "."); m = split(b, y, ".");
    for (i = 1; i <= (n > m ? n : m); i++) { p = x[i] + 0; q = y[i] + 0;
      if (p < q) exit 0; if (p > q) exit 1 } exit 1 }'
}
INSTALLED="$(cat "$ROOT/current" 2>/dev/null || true)"
if [ -n "$INSTALLED" ] && older_than "$VERSION" "$INSTALLED" && [ "${HYVERK_ALLOW_DOWNGRADE:-}" != 1 ]; then
  die "the manifest offers $VERSION, older than the installed $INSTALLED: refusing a downgrade (set HYVERK_ALLOW_DOWNGRADE=1 to do it on purpose)"
fi

pick() { # platform... -> first one the manifest has
  for k in "$@"; do
    [ -n "$(artifact_field "$TMP/manifest.json" "$k" url)" ] && { echo "$k"; return 0; }
  done
  return 1
}

download_artifact() { # platform dest
  url="$(artifact_field "$TMP/manifest.json" "$1" url)"
  want="$(artifact_field "$TMP/manifest.json" "$1" sha256)"
  bytes="$(artifact_field "$TMP/manifest.json" "$1" bytes)"
  case "$url" in
    https://data.meshkore.com/downloads/node/*) ;;
    *) die "manifest points outside data.meshkore.com: $url" ;;
  esac
  [ -z "${HYVERK_INSTALL_TEST_MIRROR:-}" ] || url="$MIRROR/${url#https://data.meshkore.com/downloads/node/}"
  say "Downloading $(basename "$url")"
  fetch "$url" "$2" || die "download failed: $url"
  [ "$(size_of "$2")" = "$bytes" ] || die "$(basename "$url"): size does not match the signed manifest"
  [ "$(sha256 "$2")" = "$want" ] || die "$(basename "$url"): SHA-256 does not match the signed manifest"
}

set_lending() {
  body=""
  [ "$LEND" = 1 ] && body="\"lending\": true" || body="\"lending\": false"
  [ -n "$SHARE" ] && body="$body, \"memory_fraction\": $SHARE"
  curl -fsS --max-time 10 -H 'content-type: application/json' -d "{ $body }" "$API/control/settings" >/dev/null \
    || warn "could not set lending through $API; run: hyverk-node ctl lend on"
}

# Earn into the wallet the person made on the site (POOL77). The node keeps
# it; the hub groups this machine under that wallet's profile.
set_wallet() {
  [ -n "$WALLET" ] || return 0
  if curl -fsS --max-time 5 -X POST "$API/control/wallet" -H 'content-type: application/json' -d "{\"wallet\":\"$WALLET\"}" >/dev/null 2>&1; then
    nick="$(curl -fsS --max-time 5 "https://llm.meshkore.com/pool/v1/profile/$WALLET" 2>/dev/null | tr ',' '\n' | sed -n 's/^.*"nickname": *"\([^"]*\)".*$/\1/p' | head -1)"
    say "Earning into $WALLET${nick:+ (profile: $nick)}"
  else
    warn "could not set the wallet; run: curl -s -X POST $API/control/wallet -H 'content-type: application/json' -d '{\"wallet\":\"$WALLET\"}'"
  fi
}

report() {
  if wait_api 60; then
    set_lending
    set_wallet
    say "Waiting for the node to reach the hub"
    i=0
    while [ "$i" -lt 120 ]; do
      curl -fsS --max-time 3 "$API/status" 2>/dev/null | grep -q '"connected": *true' && break
      sleep 3; i=$((i + 3))
    done
    curl -fsS --max-time 5 "$API/status" 2>/dev/null | tr ',' '\n' | grep -E '"(version|lending|connected|role|state)"' | head -8 || true
    say "Done. Status: curl -s $API/status   (lending, engine.role, engine.state)"
  else
    warn "the node did not answer on $API within a minute; see the log in $1"
  fi
}

# --- macOS desktop app --------------------------------------------------------
if [ "$MODE" = app ]; then
  if [ -f "$HOME/Library/LaunchAgents/$LABEL.plist" ]; then
    say "Replacing the background node with the desktop app (same identity)"
    service_stop
    rm -f "$HOME/Library/LaunchAgents/$LABEL.plist"
  fi
  have="$(defaults read "$APP/Contents/Info" CFBundleShortVersionString 2>/dev/null || true)"
  if [ "$have" = "$VERSION" ]; then
    say "MeshKore LLM $VERSION is already installed"
  else
    pick macos-arm64-app >/dev/null || die "the manifest has no desktop app build"
    download_artifact macos-arm64-app "$TMP/app.dmg"
    mkdir -p "$TMP/mnt"
    hdiutil attach -quiet -nobrowse -readonly -mountpoint "$TMP/mnt" "$TMP/app.dmg" || die "cannot open the disk image"
    src="$TMP/mnt/MeshKore LLM.app"
    if [ -z "${HYVERK_INSTALL_TEST_SKIP_CODESIGN:-}" ]; then
      codesign --verify --deep --strict "$src" 2>/dev/null || { hdiutil detach -quiet "$TMP/mnt"; die "the app's signature does not verify"; }
      codesign -dv "$src" 2>&1 | grep -q "^TeamIdentifier=$TEAM_ID\$" || { hdiutil detach -quiet "$TMP/mnt"; die "the app is not signed by MeshKore ($TEAM_ID)"; }
      spctl --assess --type execute "$src" 2>/dev/null || { hdiutil detach -quiet "$TMP/mnt"; die "Gatekeeper rejects the app (not notarized?)"; }
    fi
    [ -n "$have" ] && { say "Stopping MeshKore LLM $have"; app_stop; sleep 2; }
    dest="$APP"
    [ -w /Applications ] || { dest="$HOME/Applications/MeshKore LLM.app"; mkdir -p "$HOME/Applications"; }
    rm -rf "$dest.new"
    ditto "$src" "$dest.new"
    hdiutil detach -quiet "$TMP/mnt" || true
    rm -rf "$dest" && mv "$dest.new" "$dest"
    APP="$dest"
    say "Installed MeshKore LLM $VERSION in $(dirname "$dest")"
  fi
  if ! api_up; then
    # -g: do not bring it forward; -j: start hidden. It adds itself to login items.
    open -g -j -a "$APP"
  fi
  report "$HOME/Library/Logs/com.meshkore.hyverk/node.log"
  exit 0
fi

# --- headless node ----------------------------------------------------------
if [ "$OS" = macos ] && [ -d "$APP" ]; then
  die "the desktop app is installed and runs the node already; run without --headless, or remove the app first (--uninstall)"
fi
if [ "$OS" = macos ]; then
  PLATFORM="$(pick macos-arm64)" || die "the manifest has no build for macos-arm64"
else
  case "$ACCEL" in
    cuda) PLATFORM="$(pick "linux-$ARCH-cuda" "linux-$ARCH-vulkan" "linux-$ARCH-cpu")" ;;
    vulkan) PLATFORM="$(pick "linux-$ARCH-vulkan" "linux-$ARCH-cpu")" ;;
    *) PLATFORM="$(pick "linux-$ARCH-cpu")" ;;
  esac || die "the manifest has no build for linux-$ARCH ($ACCEL)"
fi
say "hyverk-node $VERSION for $PLATFORM"
[ "$ACCEL" = cpu ] && warn "no GPU found: the node can use the pool but has nothing to lend"

mkdir -p "$ROOT/versions" "$ROOT/logs"
DEST="$ROOT/versions/$VERSION"
if [ -x "$DEST/hyverk-node" ] && (check_pins "$DEST") 2>/dev/null; then
  say "Version $VERSION is already in place"
else
  download_artifact "$PLATFORM" "$TMP/node.tar.gz"
  STAGE="$ROOT/versions/.stage-$VERSION"
  rm -rf "$STAGE" && mkdir -p "$STAGE"
  tar -xzf "$TMP/node.tar.gz" -C "$STAGE" || die "cannot unpack the package"
  [ -x "$STAGE/hyverk-node" ] || die "the package has no hyverk-node"
  check_pins "$STAGE"
  check_apple "$STAGE/hyverk-node" "$STAGE/engines/llama-server" "$STAGE/engines/ggml-rpc-server"
  rm -rf "$DEST" && mv "$STAGE" "$DEST"
fi
[ "$signed" = 1 ] || check_apple "$DEST/hyverk-node"

printf '{"platform":"%s"}\n' "$PLATFORM" > "$ROOT/install.json"
printf '%s\n' "$VERSION" > "$ROOT/current.tmp" && mv "$ROOT/current.tmp" "$ROOT/current"
rm -f "$ROOT/tries"

ARGS=""
[ -n "$NAME" ] && ARGS="--name '$(printf '%s' "$NAME" | sed "s/'/'\\\\''/g")'"
cat > "$ROOT/run.sh" <<EOF
#!/bin/sh
# Written by install.sh (https://llm.meshkore.com/install.sh); rewritten on
# each install. Runs the version in ./current; after three failed starts of
# a new version, goes back to the last one that reached the hub (./good).
cd "$ROOT" || exit 1
V=\$(cat current 2>/dev/null) || exit 1
G=\$(cat good 2>/dev/null || echo "\$V")
if [ "\$V" != "\$G" ] && [ -x "versions/\$G/hyverk-node" ]; then
  n=\$((\$(cat tries 2>/dev/null || echo 0) + 1)); echo "\$n" > tries
  if [ "\$n" -gt 3 ]; then
    echo "hyverk: \$V did not start three times; back to \$G" >&2
    echo "\$G" > current; rm -f tries; V=\$G
  fi
fi
if [ -f logs/node.log ] && [ "\$(wc -c < logs/node.log)" -gt 20971520 ]; then mv -f logs/node.log logs/node.log.1; fi
exec "$ROOT/versions/\$V/hyverk-node" pool $ARGS
EOF
chmod 755 "$ROOT/run.sh"
# A stable path for agents: $ROOT/hyverk-node ctl status
cat > "$ROOT/hyverk-node" <<EOF
#!/bin/sh
exec "$ROOT/versions/\$(cat "$ROOT/current")/hyverk-node" "\$@"
EOF
chmod 755 "$ROOT/hyverk-node"

if [ -n "$NO_SERVICE" ]; then
  say "Installed in $ROOT (test mode: no service)"
  exit 0
fi

# Older versions go once the new one runs; keep the previous for fallback.
keep_prev="$(cat "$ROOT/good" 2>/dev/null || true)"
for d in "$ROOT"/versions/*; do
  b="$(basename "$d")"
  [ "$b" = "$VERSION" ] || [ "$b" = "$keep_prev" ] || rm -rf "$d"
done

say "Starting at login and now"
service_stop
if [ "$OS" = macos ]; then
  PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
  mkdir -p "$(dirname "$PLIST")"
  cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>/bin/sh</string><string>$ROOT/run.sh</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>$ROOT/logs/node.log</string>
  <key>StandardErrorPath</key><string>$ROOT/logs/node.log</string>
</dict></plist>
EOF
  launchctl bootstrap "gui/$(id -u)" "$PLIST" || die "launchctl could not start the node"
elif command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
  UNIT="$HOME/.config/systemd/user/hyverk-node.service"
  mkdir -p "$(dirname "$UNIT")"
  cat > "$UNIT" <<EOF
[Unit]
Description=MeshKore LLM pool node
After=network-online.target

[Service]
ExecStart=/bin/sh $ROOT/run.sh
Restart=always
RestartSec=5
KillMode=mixed
TimeoutStopSec=30

[Install]
WantedBy=default.target
EOF
  systemctl --user daemon-reload
  systemctl --user enable --now hyverk-node.service
  # Keep it running with nobody logged in (a server); may need polkit.
  loginctl enable-linger "$(id -un)" >/dev/null 2>&1 || warn "could not enable lingering: the node runs only while you are logged in (sudo loginctl enable-linger $(id -un))"
else
  warn "no systemd user session: starting the node in the background now, but it will not start at boot"
  nohup /bin/sh "$ROOT/run.sh" >> "$ROOT/logs/node.log" 2>&1 &
  echo $! > "$ROOT/node.pid"
fi
report "$ROOT/logs/node.log (Linux: journalctl --user -u hyverk-node)"

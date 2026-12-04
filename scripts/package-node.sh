#!/usr/bin/env bash
# Headless node package for this machine (POOL40, agentic join):
#
#   scripts/package-node.sh [cpu|vulkan|cuda]
#
# Writes dist/node/hyverk-node-<version>-<platform>.tar.gz, flat:
#
#   hyverk-node                 the node
#   engines/llama-server        llama.cpp, the build the node pins
#   engines/ggml-rpc-server
#   engines/*.dylib|*.so*       what they load
#   engines/VERSION             marks a packaged build: never an engine on PATH
#   engines/SHA256SUMS          pins of every engine file (POOL33)
#
# Platforms:
#   macOS, Apple silicon        macos-arm64            (Metal; variant ignored)
#   Linux x86_64 / aarch64      linux-<arch>-<variant> (default vulkan on x86_64,
#                                                       cpu on aarch64)
#
# The engines come from the pinned llama.cpp release when it publishes that
# build (macOS arm64; Ubuntu x64 CPU and Vulkan). Anything else (Linux CUDA,
# Linux aarch64) is built from the same tag with cmake on this machine:
# Linux CUDA needs the CUDA toolkit, so it is built on the PC (WSL2 or a
# Linux box with an NVIDIA GPU) or in CI, never on a Mac.
#
# macOS: with APPLE_SIGNING_IDENTITY set the node and every engine file are
# signed with the hardened runtime, and with NOTARY_PROFILE the package is
# notarized (a zip of the same files; bare binaries cannot be stapled, and
# curl does not quarantine, so Gatekeeper's online check covers them).
set -euo pipefail

for v in APPLE_SIGNING_IDENTITY NOTARY_PROFILE; do
  [ -n "${!v:-}" ] || unset "$v"
done

LLAMA_BUILD="${LLAMA_BUILD:-b12977}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/hyverk"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/client/tray/src-tauri/tauri.conf.json")"

case "$(uname -s)" in
  Darwin) OS=macos ;;
  Linux) OS=linux ;;
  *) echo "macOS or Linux; Windows uses scripts/package-node-windows.ps1" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) ARCH=arm64 ;;
  x86_64 | amd64) ARCH=x86_64 ;;
  *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
if [ "$OS" = macos ]; then
  [ "$ARCH" = arm64 ] || { echo "macOS packages are Apple silicon only" >&2; exit 1; }
  PLATFORM=macos-arm64
  VARIANT=metal
else
  VARIANT="${1:-$([ "$ARCH" = x86_64 ] && echo vulkan || echo cpu)}"
  case "$VARIANT" in cpu | vulkan | cuda) ;; *) echo "variant: cpu, vulkan or cuda" >&2; exit 1 ;; esac
  PLATFORM="linux-$ARCH-$VARIANT"
fi
echo "==> hyverk-node $VERSION for $PLATFORM (llama.cpp $LLAMA_BUILD)"

HYVERK_PACKAGED=1 HYVERK_VERSION="$VERSION" cargo build --release --locked -p hyverk-node --manifest-path "$ROOT/Cargo.toml"
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
NODE_BIN="$TARGET_DIR/release/hyverk-node"
[ "$("$NODE_BIN" version)" = "$VERSION" ] || { echo "built node does not report $VERSION" >&2; exit 1; }

mkdir -p "$CACHE"
fetch() { # url dest
  [ -f "$2" ] && return 0
  curl -fL --retry 3 -o "$2.part" "$1" && mv "$2.part" "$2"
}

# Where llama-server and its libraries are, for this platform.
BIN_DIR=""
prebuilt=""
case "$PLATFORM" in
  # Ours, patched (POOL71 phase 2): built from source, not the release.
  macos-arm64) BIN_DIR="$("$ROOT/scripts/build-llama-macos.sh")" ;;
  linux-x86_64-cpu) prebuilt="ubuntu-x64" ;;
  linux-x86_64-vulkan) prebuilt="ubuntu-vulkan-x64" ;;
esac
if [ -n "$BIN_DIR" ]; then
  :
elif [ -n "$prebuilt" ]; then
  UNPACKED="$CACHE/llama-$LLAMA_BUILD-$prebuilt"
  if [ ! -d "$UNPACKED" ]; then
    base="https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_BUILD/llama-$LLAMA_BUILD-bin-$prebuilt"
    mkdir -p "$UNPACKED.part"
    if fetch "$base.tar.gz" "$CACHE/llama-$LLAMA_BUILD-bin-$prebuilt.tar.gz" 2>/dev/null; then
      tar -xzf "$CACHE/llama-$LLAMA_BUILD-bin-$prebuilt.tar.gz" -C "$UNPACKED.part"
    else
      fetch "$base.zip" "$CACHE/llama-$LLAMA_BUILD-bin-$prebuilt.zip"
      unzip -q "$CACHE/llama-$LLAMA_BUILD-bin-$prebuilt.zip" -d "$UNPACKED.part"
    fi
    mv "$UNPACKED.part" "$UNPACKED"
  fi
  BIN_DIR="$(dirname "$(find "$UNPACKED" -name llama-server -type f | head -1)")"
else
  # Built from the pinned tag: Linux CUDA, Linux aarch64.
  SRC="$CACHE/llama.cpp-$LLAMA_BUILD"
  [ -d "$SRC" ] || git clone --depth 1 --branch "$LLAMA_BUILD" https://github.com/ggml-org/llama.cpp "$SRC"
  flags=(-DGGML_RPC=ON -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DCMAKE_BUILD_TYPE=Release)
  case "$VARIANT" in
    cuda) command -v nvcc >/dev/null || { echo "Linux CUDA needs the CUDA toolkit (nvcc); build on the PC or in CI" >&2; exit 1; }
          flags+=(-DGGML_CUDA=ON) ;;
    vulkan) flags+=(-DGGML_VULKAN=ON) ;;
  esac
  BUILD="$SRC/build-$VARIANT"
  cmake -S "$SRC" -B "$BUILD" "${flags[@]}"
  cmake --build "$BUILD" -j --target llama-server rpc-server
  BIN_DIR="$BUILD/bin"
fi
[ -x "$BIN_DIR/llama-server" ] || { echo "no llama-server in $BIN_DIR" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ENGINES="$STAGE/engines"
mkdir -p "$ENGINES"
cp "$NODE_BIN" "$STAGE/hyverk-node"
cp -L "$BIN_DIR/llama-server" "$ENGINES/"
if [ -x "$BIN_DIR/ggml-rpc-server" ]; then
  cp -L "$BIN_DIR/ggml-rpc-server" "$ENGINES/"
else
  cp -L "$BIN_DIR/rpc-server" "$ENGINES/ggml-rpc-server"
fi
# Every shared library beside them: ggml loads its backends at run time,
# so a dependency walk would miss some.
find "$BIN_DIR" -maxdepth 1 \( -name '*.dylib' -o -name '*.so' -o -name '*.so.*' \) -exec cp -L {} "$ENGINES/" \;
# The other llama.cpp tools' *-impl libraries are not needed.
find "$ENGINES" -name '*-impl.*' ! -name 'libllama-server-impl.*' -delete
cp "$BIN_DIR/LICENSE" "$ENGINES/LICENSE-llama.cpp" 2>/dev/null || cp "$(dirname "$BIN_DIR")/LICENSE" "$ENGINES/LICENSE-llama.cpp" 2>/dev/null || true
echo "$LLAMA_BUILD" > "$ENGINES/VERSION"
[ "$PLATFORM" = macos-arm64 ] && echo "rpc-hash-index" > "$ENGINES/MESHKORE_PATCHES"
LD_LIBRARY_PATH="$ENGINES" "$ENGINES/llama-server" --version 2>&1 | grep -q build || { echo "packaged llama-server does not start" >&2; exit 1; }

if [ "$OS" = macos ] && [ -n "${APPLE_SIGNING_IDENTITY:-}" ]; then
  echo "==> signing"
  for f in "$STAGE/hyverk-node" "$ENGINES"/*; do
    if file "$f" | grep -q Mach-O; then
      codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$f"
    fi
  done
  if [ -n "${NOTARY_PROFILE:-}" ]; then
    echo "==> notarizing"
    (cd "$STAGE" && ditto -c -k --keepParent . "$STAGE.zip")
    xcrun notarytool submit "$STAGE.zip" --keychain-profile "$NOTARY_PROFILE" --wait
    rm -f "$STAGE.zip"
  fi
fi

# Pins after signing: signing changes the bytes.
(cd "$ENGINES" && for f in *; do
  case "$f" in SHA256SUMS | VERSION | LICENSE*) continue ;; esac
  if command -v sha256sum >/dev/null; then sha256sum "$f"; else shasum -a 256 "$f"; fi
done > "$STAGE/SHA256SUMS.tmp" && mv "$STAGE/SHA256SUMS.tmp" SHA256SUMS)

OUT="$ROOT/dist/node"
mkdir -p "$OUT"
TARBALL="$OUT/hyverk-node-$VERSION-$PLATFORM.tar.gz"
# Flat archive, no owner names: the node unpacks it under versions/<v>/.
tar -C "$STAGE" --numeric-owner -czf "$TARBALL" hyverk-node engines 2>/dev/null \
  || tar -C "$STAGE" -czf "$TARBALL" hyverk-node engines
echo
echo "Package: $TARBALL"
if command -v sha256sum >/dev/null; then sha256sum "$TARBALL"; else shasum -a 256 "$TARBALL"; fi

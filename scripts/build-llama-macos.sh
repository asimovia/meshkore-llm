#!/usr/bin/env bash
# Our llama.cpp for macOS arm64 (POOL71 phase 2): the pinned tag with
# packaging/llama.cpp/meshkore-<tag>.patch applied, built for Metal and RPC.
# Prints the folder holding llama-server, ggml-rpc-server and their dylibs.
# Cached per tag and patch: a second run builds nothing.
#
#   scripts/build-llama-macos.sh            # LLAMA_BUILD defaults to b12977
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LLAMA_BUILD="${LLAMA_BUILD:-b12977}"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/hyverk"
PATCH="$ROOT/packaging/llama.cpp/meshkore-$LLAMA_BUILD.patch"
[ -f "$PATCH" ] || { echo "no patch for $LLAMA_BUILD at $PATCH" >&2; exit 1; }
TAG_SHA="$(shasum -a 256 "$PATCH" | cut -c1-12)"
SRC="$CACHE/llama.cpp-$LLAMA_BUILD-meshkore-$TAG_SHA"
BIN="$SRC/build/bin"
if [ ! -x "$BIN/llama-server" ] || [ ! -x "$BIN/ggml-rpc-server" ]; then
  rm -rf "$SRC.part"
  git clone -q --depth 1 --branch "$LLAMA_BUILD" https://github.com/ggml-org/llama.cpp "$SRC.part" >&2
  git -C "$SRC.part" apply "$PATCH" >&2
  # @loader_path: the binaries find their dylibs beside them, in this
  # folder and in the app bundle alike (as llama.cpp's own release does).
  cmake -S "$SRC.part" -B "$SRC.part/build" -DGGML_METAL=ON -DGGML_RPC=ON -DGGML_NATIVE=OFF \
    -DLLAMA_CURL=OFF -DLLAMA_OPENSSL=OFF -DLLAMA_BUILD_TESTS=OFF -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON -DCMAKE_INSTALL_RPATH=@loader_path >&2
  cmake --build "$SRC.part/build" -j --target llama-server ggml-rpc-server >&2
  rm -rf "$SRC" && mv "$SRC.part" "$SRC"
fi
[ -x "$BIN/llama-server" ] || { echo "no llama-server in $BIN" >&2; exit 1; }
# Everything the engines load must ship beside them.
"$ROOT/scripts/check-engine-libs.sh" "$BIN"
echo "$BIN"

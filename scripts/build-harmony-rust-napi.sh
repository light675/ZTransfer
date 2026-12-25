#!/usr/bin/env bash
# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Cross-compile ztransfer-ohos-napi (Rust core + SPAKE2 + mTLS + Zstd + SQLite)
# for HarmonyOS arm64-v8a (physical phones) and x86_64 (Windows Local Emulator).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMMANDLINE_TOOL_DIR="${COMMANDLINE_TOOL_DIR:-$HOME/tools/command-line-tools}"
NDK_LLVM="$COMMANDLINE_TOOL_DIR/sdk/default/openharmony/native/llvm/bin"
LIBS_OUT="$REPO_ROOT/apps/harmony/entry/libs"

export PATH="$HOME/.cargo/bin:$NDK_LLVM:$PATH"

if [ ! -x "$NDK_LLVM/aarch64-unknown-linux-ohos-clang" ]; then
  echo "ERROR: HarmonyOS NDK clang not found under $NDK_LLVM" >&2
  exit 2
fi

build_abi() {
  local target="$1"
  local abi="$2"
  local cc_bin="$3"
  local target_upper
  target_upper="$(echo "$target" | tr '[:lower:]-' '[:upper:]_')"
  local target_under
  target_under="$(echo "$target" | tr '-' '_')"

  echo "=== Building libztransfer_napi.so for $abi ($target) ==="
  env \
    "CC_${target_under}=${cc_bin}" \
    "AR_${target_under}=${NDK_LLVM}/llvm-ar" \
    "CARGO_TARGET_${target_upper}_LINKER=${cc_bin}" \
    cargo build --offline --release \
      --manifest-path "$REPO_ROOT/core/Cargo.toml" \
      -p ztransfer-ohos-napi \
      --target "$target"

  mkdir -p "$LIBS_OUT/$abi"
  cp "$REPO_ROOT/core/target/$target/release/libztransfer_napi.so" "$LIBS_OUT/$abi/libztransfer_napi.so"
  ls -lh "$LIBS_OUT/$abi/libztransfer_napi.so"
}

build_abi "aarch64-unknown-linux-ohos" "arm64-v8a" "$NDK_LLVM/aarch64-unknown-linux-ohos-clang"
build_abi "x86_64-unknown-linux-ohos" "x86_64" "$NDK_LLVM/x86_64-unknown-linux-ohos-clang"

echo "=== Both HarmonyOS N-API libraries built cleanly ==="
sha256sum "$LIBS_OUT/arm64-v8a/libztransfer_napi.so" "$LIBS_OUT/x86_64/libztransfer_napi.so"

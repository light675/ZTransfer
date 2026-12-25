#!/usr/bin/env bash
# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Headless HarmonyOS debug HAP build entry script (Route B: builds Rust N-API .so for
# arm64-v8a & x86_64 + packages unsigned debug HAP via ohpm & hvigorw).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HARMONY_DIR="$REPO_ROOT/apps/harmony"
COMMANDLINE_TOOL_DIR="${COMMANDLINE_TOOL_DIR:-$HOME/tools/command-line-tools}"

if [ -z "${JAVA_HOME:-}" ]; then
  if [ -x "$HOME/tools/jdk-21/bin/javac" ]; then
    JAVA_HOME="$HOME/tools/jdk-21"
    export JAVA_HOME
  elif command -v javac >/dev/null 2>&1; then
    JAVA_HOME="$(dirname "$(dirname "$(readlink -f "$(command -v javac)")")")"
    export JAVA_HOME
  fi
fi

if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ]; then
  export PATH="$JAVA_HOME/bin:$PATH"
fi

if [ -d "$COMMANDLINE_TOOL_DIR" ]; then
  export DEVECO_SDK_HOME="${DEVECO_SDK_HOME:-$COMMANDLINE_TOOL_DIR/sdk}"
  export PATH="$COMMANDLINE_TOOL_DIR/tool/node/bin:$COMMANDLINE_TOOL_DIR/node/bin:$COMMANDLINE_TOOL_DIR/bin:$COMMANDLINE_TOOL_DIR/hvigor/bin:$COMMANDLINE_TOOL_DIR/ohpm/bin:$DEVECO_SDK_HOME/default/openharmony/toolchains:$PATH"
fi

MISSING=()
for tool in java node ohpm hvigorw; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    MISSING+=("$tool")
  fi
done

if [ "${#MISSING[@]}" -gt 0 ]; then
  echo "鸿蒙构建状态: 未编译（受阻：缺少工具链 ${MISSING[*]}）" >&2
  echo "提示：请安装与主机架构 ($(uname -m)) 匹配的华为 Command Line Tools 至 \$COMMANDLINE_TOOL_DIR (默认 $HOME/tools/command-line-tools) 并配置完整 JDK (推荐 JDK 21)。" >&2
  exit 2
fi

# Step 1: Build Rust N-API native core (.so) for arm64-v8a & x86_64
"$REPO_ROOT/scripts/build-harmony-rust-napi.sh"

cd "$HARMONY_DIR"
test -f build-profile.json5
test -f oh-package.json5

echo "=== ZTransfer HarmonyOS Build ==="
echo "Git Commit : $(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo 'uncommitted')"
echo "Host Arch  : $(uname -m)"
echo "Sign State : unsigned (debug)"
java -version 2>&1 | head -n 1
echo "node       : $(node --version)"
echo "ohpm       : $(ohpm --version)"
echo "hvigorw    : $(hvigorw --version)"

ohpm install
(cd "$HARMONY_DIR/entry" && ohpm install)

marker="$(mktemp)"
trap 'rm -f "$marker"' EXIT

hvigorw assembleHap --mode module -p product=default -p buildMode=debug --no-daemon

echo "=== Freshly Generated HAP SHA-256 ==="
FOUND="$(find . -type f -name '*.hap' -path '*/build/*' -newer "$marker")"
if [ -z "$FOUND" ]; then
  echo "ERROR: No fresh HAP artifact generated after build start." >&2
  exit 1
fi
echo "$FOUND" | xargs sha256sum

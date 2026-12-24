#!/usr/bin/env bash
# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Repeatable Linux verification script for ZTransfer core & multi-process recovery tests.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

echo "=== ZTransfer Linux Verification ==="
echo "Host       : $(uname -srm)"
echo "glibc      : $(getconf GNU_LIBC_VERSION 2>/dev/null || echo unknown)"
echo "Git Commit : $(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo 'uncommitted')"
rustc --version
cargo --version

echo ""
echo "[1/4] Checking Rust formatting..."
cargo fmt --check --manifest-path "$REPO_ROOT/core/Cargo.toml"

echo ""
echo "[2/4] Running Clippy lint checks (-D warnings)..."
cargo clippy --offline --all-targets --manifest-path "$REPO_ROOT/core/Cargo.toml" -- -D warnings

echo ""
echo "[3/4] Running Core & Multi-Process Recovery Test Suites..."
cargo test --offline --manifest-path "$REPO_ROOT/core/Cargo.toml"

echo ""
echo "[4/4] Checking repository for prohibited secrets or signing artifacts..."
BAD_FILES="$(find "$REPO_ROOT" -maxdepth 6 \( -name '*.p12' -o -name '*.cer' -o -name '*.p7b' -o -name '*.keystore' -o -name '*.pem' -o -name '*.key' -o -name 'local.properties' \) ! -path '*/target/*' ! -path '*/.git/*')"
if [ -n "$BAD_FILES" ]; then
  echo "ERROR: Prohibited key/signing files detected:" >&2
  echo "$BAD_FILES" >&2
  exit 1
fi

echo ""
echo "Linux core & multi-process verification PASSED."

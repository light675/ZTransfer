// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Native Rust core bridge (`libztransfer_napi.so`) exposing ZTransferEngine
 * (LAN discovery, 3-tier visibility, SPAKE2 6-digit PIN pairing, mTLS 1.3,
 * 3-tier adaptive Zstd compression, SQLite WAL resume).
 */
export const invoke: (command: string, payloadJson: string) => string;

# ZTransfer Test Suites

All Linux-verifiable tests run offline against the compiled Rust workspace (`core/`), using real mutual TLS 1.3 (`rustls`), real SQLite WAL persistence, real 64-bit file I/O, and real independent OS processes (`ztransfer-cli`).

## Running All Linux Tests

```bash
./scripts/verify-linux.sh
```

Or manually via Cargo:

```bash
cargo fmt --check --manifest-path core/Cargo.toml
cargo clippy --offline --all-targets --manifest-path core/Cargo.toml -- -D warnings
cargo test --offline --manifest-path core/Cargo.toml
```

## Coverage Matrix

| Suite | File | Test Count | Status on Linux | Scope |
|---|---|---:|---|---|
| Core Protocol, Security & 64-bit Offset Suite | `core/ztransfer-core/tests/core_suite.rs` | 9 | **Verified passing** | Empty file, chunk boundaries (`-1`, `exact`, `+1`), real `>4 GiB` sparse file & mTLS chunk `PUT` above `0x1_0000_0000`, out-of-order/duplicate/conflicting chunks (asserting original committed bytes stay intact on disk), bad chunk SHA-256, out-of-bounds offset, receiver rejection, expired/wrong-scope tokens, impersonation rejection, path traversal/symlink/Windows reserved name/case-insensitive rename conflicts, legacy BLE privacy, safe owned temp cleanup |
| v0.2 Zero-Config UX, SPAKE2 & Compression Suite | `core/ztransfer-core/tests/v2_features.rs` | 5 | **Verified passing** | 3-tier visibility (`Everyone`, `TrustedOnly` anonymous rotating HMAC tags, `Invisible`), LAN discovery, 6-digit PIN SPAKE2 pairing & immediate transfer, 5-attempt lockout & MITM cert-binding defense, per-device trusted auto-accept, folder/empty-dir preservation & 3-tier adaptive Zstd compression |
| Direct-Link, Persistent Settings & Pull Save-As Suite | `core/ztransfer-core/tests/direct_link_suite.rs` | 5 | **Verified passing** | BLE 3-tier visibility & trusted tags, compact 10–22 byte beacon + Reverse-GATT wakeup bit (`0x10`), BLE SPAKE2 6-digit PIN + wrong-PIN retry, trusted zero-PIN Role-Swap + AES-256-GCM tamper rejection, SQLite persistent settings (`receive_dir`/`nickname`/`visibility`) + outbound mTLS Pull Offer + per-transfer Save As |
| True Multi-Process Loopback & Crash Recovery Suite | `core/ztransfer-cli/tests/multiprocess_recovery.rs` | 8 | **Verified passing** | Independent OS process upload & pull over loopback mTLS, real `exit(86)` crash at every commit boundary (`AfterTempWriteBeforeFsync`, `AfterFsyncBeforeDbCommit`, `AfterDbCommitBeforeAck`, `AfterFileCommitBeforeFinalizeDb`, `AfterFinalizeDbBeforeAck`), source mutation halt, simulated disk full (`507`) & recovery, corrupted temp rejection, pull crash & new-port resume |
| HarmonyOS N-API Command Dispatcher Unit Test | `core/ztransfer-ohos-napi/src/lib.rs` | 1 | **Verified passing** | Structured JSON error envelope for unknown native commands |
| Windows Native Build & Runtime | `apps/windows/src-tauri/` | — | **Pending local Windows run** | Compiled & verified on Windows via `scripts/verify-windows.ps1` / `cargo build --release` (cannot compile WinRT/Tauri on Linux) |
| Real-Device Wireless Acceptance (M4) | `docs/real-device-test-plan.md` | — | **Pending local hardware completion** | Executed on physical HarmonyOS NEXT phone + Windows PC over LAN and router-less BLE + Wi-Fi P2P |

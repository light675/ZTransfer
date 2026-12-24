# ZTransfer Test Suites

All Linux-verifiable tests run offline against the compiled Rust workspace (`core/`), using real mutual TLS 1.3 (`rustls`), real SQLite WAL persistence, real 64-bit file I/O, and real independent OS processes (`ztransfer-cli`).

## Running All Tests

```bash
./scripts/verify-linux.sh
```

Or manually via Cargo:

```bash
cargo fmt --check --manifest-path core/Cargo.toml
cargo clippy --all-targets --manifest-path core/Cargo.toml -- -D warnings
cargo test --manifest-path core/Cargo.toml
```

## Coverage Matrix

| Suite | File | Scope |
|---|---|---|
| Core Protocol, Security & 64-bit Offset Suite | `core/ztransfer-core/tests/core_suite.rs` | Empty file, chunk boundaries (`-1`, `exact`, `+1`), real `>4 GiB` sparse file & mTLS chunk `PUT` above `0x1_0000_0000`, out-of-order & duplicate chunks, conflicting chunks, bad chunk SHA-256, out-of-bounds offset, receiver rejection, expired/wrong-scope tokens, same-name impersonation rejected by mTLS, path traversal/symlink escape/Windows reserved names/case-insensitive rename conflicts, BLE 12-byte privacy, pairing QR expiry, network coordinator & BLE-disconnect-while-transferring guard, safe owned temp-file cleanup |
| True Multi-Process Loopback & Crash Recovery Suite | `core/ztransfer-cli/tests/multiprocess_recovery.rs` | Independent OS process upload & pull over loopback mTLS, real `exit(86)` crash at `AfterTempWriteBeforeFsync`, `AfterFsyncBeforeDbCommit`, `AfterDbCommitBeforeAck` (verified zero retransmission of committed chunks), `AfterFileCommitBeforeFinalizeDb` (verified zero duplicate files), `AfterFinalizeDbBeforeAck` (lost completion receipt recovery, zero duplicate files), source-file mutation detection, simulated disk full (`507`) & recovery, externally corrupted temp file rejection, pull-direction crash & new-port resume |
| Windows Client Logic & Bridge Tests | `apps/windows/src-tauri/` | Tested natively on Windows via `scripts/verify-windows.ps1` (platform-independent core shared directly with `core/ztransfer-core`) |
| Real-Device Wireless Acceptance | `docs/real-device-test-plan.md` | Executed on physical HarmonyOS NEXT phone + Windows PC from separate networks (1 GB, 10 GB, 50 GB bidirectional + 10%/50%/95% disconnect, IP change, sleep, restart) |

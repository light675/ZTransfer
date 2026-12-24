# ZTransfer

Local-first, high-reliability bidirectional large-file transfer between **HarmonyOS NEXT** smartphones and **Windows** PCs — with zero cloud relay, zero accounts, and crash-safe breakpoint resume across disconnects, IP changes, sleep, and restarts.

> **Status**: Initial v0.1 implementation (M0–M2 core & client architecture complete; M1 Linux multi-process encrypted transfer & crash recovery verified; HarmonyOS HAP build, Windows native build, and dual-device wireless acceptance pending local SDK/hardware — see [docs/STATUS.md](docs/STATUS.md)).

## Architecture

```text
ZTransfer/
├── core/                  # Portable Rust workspace (protocol, mTLS, SQLite store, engine, CLI)
│   ├── ztransfer-core/    # Library: BLE payload, pairing, mTLS, path safety, SQLite WAL store, chunk engine
│   └── ztransfer-cli/     # Standalone multi-process CLI daemon/sender/receiver for testing & automation
├── apps/
│   ├── windows/           # Windows Rust + Tauri v2 desktop client (uses core/ directly)
│   └── harmony/           # Native HarmonyOS NEXT ArkTS + ArkUI app (wire-compatible ztransfer/1)
├── tests/                 # Multi-process loopback transfer, fault-injection, >4 GiB & security tests
├── scripts/               # Linux verification, HarmonyOS CLI build, Windows PowerShell verification
└── docs/                  # Protocol spec, crash-consistency rules, dependency ledger, status & real-device plan
```

## Quick Verification (Linux)

```bash
./scripts/verify-linux.sh
```

## Documentation

- [Protocol Specification (ztransfer/1)](docs/protocol-v1.md)
- [Breakpoint Resume & Crash Consistency Rules](docs/resume-consistency.md)
- [Dependency & License Ledger](docs/dependencies.md)
- [Technical References Log](docs/references.md)
- [Real-Device Acceptance Plan](docs/real-device-test-plan.md)
- [Project Status & Handoff](docs/STATUS.md)

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) and [docs/dependencies.md](docs/dependencies.md).

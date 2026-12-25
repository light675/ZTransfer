# ZTransfer

Zero-config, local-only bidirectional large-file & folder transfer between **HarmonyOS NEXT** smartphones and **Windows** PCs — over **LAN** or **router-less BLE + temporary Wi-Fi P2P Direct-Link**, with 6-digit PIN SPAKE2 + mTLS 1.3 security, adaptive Zstd compression, and crash-safe breakpoint resume.

> **Status (v0.5)**: Linux core / v0.2 / direct-link / multi-process recovery suite (**28/28 passing**) and HarmonyOS unsigned debug HAP with native Rust N-API (`arm64-v8a` + `x86_64`) verified on Linux. Windows `.exe` builds and real-device wireless acceptance (nova 14 Pro ↔ Windows 11) run on local Windows + HarmonyOS hardware — see [docs/STATUS.md](docs/STATUS.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Highlights (v0.5)

- **LAN + Router-less Direct-Link (Campus Wi-Fi AP-Isolation Friendly)**:
  - **LAN**: Automatic multi-NIC UDP multicast/broadcast discovery with zero IP/port/fingerprint configuration.
  - **Router-less BLE + Wi-Fi P2P**: Compact 10–22 byte BLE beacons (`0xFE74` / `0x5A54`) + **Reverse-GATT wakeup** + **20-byte ATT Pull-Read** + **Role-Swap** so HarmonyOS hosts a DHCP-backed temporary Wi-Fi P2P AP (`192.168.49.1`) and Windows connects outbound for both Push (`Win -> HarmonyOS`) and Pull (`HarmonyOS -> Win`), avoiding Windows Public Firewall inbound drops.
- **6-Digit PIN Security Without Compromise**:
  - Three-tier visibility: `所有人可见` / `仅信任设备` (15-min rotating 12-byte anonymous HMAC tags) / `不可见`.
  - Short-lived 6-digit PIN (**SPAKE2 + TLS 1.3** certificate-bound key confirmation, 2-min TTL, 5-attempt lockout) + optional **Long-Term Trust** (zero-PIN thereafter) and per-device **Auto-Accept**.
- **Clean 3-List Device UI & Mutually Exclusive Multi-Select**:
  - Separate **「已连接设备」**, **「局域网设备」**, and **「蓝牙发现设备」** lists (connected peers are automatically hidden from discovery lists to eliminate duplicates).
  - Mutually exclusive LAN multi-select and BLE sequential queue multi-select (`send_queue.rs` / `BleSendQueue.ets`, cleanly decoupled for future epidemic/mesh dissemination).
- **Platform-Native Storage UX**:
  - **Windows**: Native file/folder pickers & OS drag-and-drop; permanently persisted default receive directory (SQLite `app_settings`); per-transfer **「保存到默认目录 / 另存为... / 拒绝」**.
  - **HarmonyOS NEXT**: System Share entry (`ohos.want.action.sendData`); standalone received images/videos route automatically to system Gallery (`来源相册 → ZTransfer` with full-write verification before temp cleanup); folders & other files save to `文件管理 → Download → org.ztransfer.harmony/`.
- **Smart Folder Transfer & 3-Tier Adaptive Zstd Compression**:
  - Preserves directory trees and empty folders verbatim; non-overwriting conflict rename (`Name (1)`).
  - Tier 1 extension fast-skip; Tier 2 chunk-0 Zstd level-1 speed/ratio probe (auto-falls back to Raw so total transfer time never degrades); Tier 3 `< 1 MiB` streaming small-file bundles (`ZTFB\x01`).

## Documentation Index

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — Modular crate/module map, data flows, and extension points
- [docs/STATUS.md](docs/STATUS.md) — Current iteration status, verified builds/tests, and active backlog
- [docs/protocol-v1.md](docs/protocol-v1.md) — Wire protocol (`ztransfer/1`, v0.2 LAN/SPAKE2/compression, v0.5 Direct-Link/Reverse-GATT)
- [docs/resume-consistency.md](docs/resume-consistency.md) — Crash-recovery & commit-ordering invariants
- [docs/real-device-test-plan.md](docs/real-device-test-plan.md) — Dual-device wireless acceptance & benchmark matrix
- [tests/README.md](tests/README.md) — Automated test suite catalog

## Quick Verification

- **Linux Core, Direct-Link & Multi-Process Recovery (28 tests)**:
  ```bash
  ./scripts/verify-linux.sh
  ```
- **HarmonyOS Unsigned Debug HAP (including `arm64-v8a` & `x86_64` `libztransfer_napi.so`)**:
  ```bash
  ./scripts/build-harmony.sh
  ```
- **Windows Desktop Client & HarmonyOS N-API `.so` (Windows PowerShell)**:
  ```powershell
  cargo build --release --manifest-path apps\windows\src-tauri\Cargo.toml
  powershell -ExecutionPolicy Bypass -File scripts\build-harmony-rust-napi.ps1 -SdkRoot "E:\HuaWei\SDK"
  ```

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) and [docs/dependencies.md](docs/dependencies.md).

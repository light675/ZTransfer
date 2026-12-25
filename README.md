# ZTransfer

Zero-config, local-only bidirectional large-file & folder transfer between **HarmonyOS NEXT** smartphones and **Windows** PCs — with 6-digit PIN pairing, long-term trusted devices, three-tier visibility, adaptive Zstd compression, and crash-safe breakpoint resume.

> **Status**: v0.2 ready for local Windows & HarmonyOS testing — Linux core/v0.2/multi-process suite (23/23 passing) and HarmonyOS unsigned debug HAP with native Rust N-API (`arm64-v8a` + `x86_64`) verified; Windows native build and physical dual-device wireless acceptance pending local hardware — see [docs/STATUS.md](docs/STATUS.md).

## Highlights (v0.2)

- **Instant Zero-Config UX**: Automatic LAN discovery, zero IP/port/fingerprint configuration, three visibility modes (`所有人可见` / `仅信任设备` / `不可见`).
- **6-Digit PIN Security Without Compromise**: Initiator displays a short-lived 6-digit code; receiver enters it to complete **SPAKE2 + TLS 1.3** certificate-bound authentication (5-attempt lockout, MITM-proof). Optional **Long-Term Trust** (skip PIN next time) and per-device **Auto-Accept** (still non-overwriting).
- **Windows Drag & Drop + HarmonyOS System Share**: Drop files or folders directly onto the Windows window; share directly from HarmonyOS Gallery or File Manager into ZTransfer.
- **Smart Folder Transfer & 3-Tier Adaptive Zstd Compression**: Preserves directory trees and empty folders verbatim; fast-skips pre-compressed media/archives; dynamically probes Zstd level 1 and drops back to Raw if compression would ever slow down total transfer time; batches small files (`< 1 MiB`) into streaming bundles.
- **Shared Rust Core on Both Platforms (Route B)**: Both Windows (Tauri v2) and HarmonyOS (native N-API `libztransfer_napi.so` for `arm64-v8a` + `x86_64`) run the exact same `ZTransferEngine`.

## Quick Verification

- **Linux Core & Multi-Process Recovery**:
  ```bash
  ./scripts/verify-linux.sh
  ```
- **HarmonyOS Unsigned Debug HAP (including Rust N-API `.so` for `arm64-v8a` & `x86_64`)**:
  ```bash
  ./scripts/build-harmony.sh
  ```
- **Windows Desktop Client (on Windows PowerShell)**:
  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\verify-windows.ps1
  powershell -ExecutionPolicy Bypass -File scripts\build-harmony-rust-napi.ps1  # before opening apps\harmony in DevEco Studio
  ```

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) and [docs/dependencies.md](docs/dependencies.md).

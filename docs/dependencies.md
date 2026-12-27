# ZTransfer Dependency & License Ledger

Generated from locked `core/Cargo.lock` via `cargo metadata --offline` on 2026-12-25 (v0.2).
Project own code is licensed under **Apache-2.0** (see root `LICENSE` and `NOTICE`).
Zero reference file-transfer projects (LocalSend, Syncthing, Flying Carpet) are used as dependencies.

## 0.8 本地构建补充（2026-12-27）

按两份 Cargo.lock 逐项比较本轮修改前后登记的外部 crate 名称与版本。核心锁文件有 160 组，桌面锁文件有 457 组，集合均未增加或移除条目。两份文件各自包含传递依赖，不能合并计算。下方旧表是核心项目的历史清单，并不等于桌面发行许可审查。

Windows 桌面实际锁定 tauri 2.13.1、tauri-build 2.8.1、tauri-plugin-dialog 2.9.0。热点适配使用已锁定的 windows 0.62.2（项目别名 windows-hotspot，WiFiDirect、Devices_Enumeration、Security_Credentials 和 WinRT）、windows-future 0.3.2（异步接入确认）与 windows-sys 0.59.0（WLAN）。三者在 Windows Cargo.lock 中已有记录。0.8.1 将 windows-future 列为直接依赖，使用同一 crates.io 版本，许可证为 MIT OR Apache-2.0，随分发物保留所选许可文本和声明。windows 0.58.0 保留给默认关闭的 radio-prototype。鸿蒙无线调用使用 SDK 自带的 ConnectivityKit。独立二维码演练用开发机的 OpenCV 和 NumPy，不随 HAP 或 Windows 应用分发。

## Summary of License Audit (`core/Cargo.lock`)

- Total external crates (direct + transitive): **160**
- Pure copyleft (GPL/LGPL/AGPL/MPL-only) or unknown licenses: **0**
- Notable dual/triple-licensed crates consumed under permissive option: `r-efi` (`MIT OR Apache-2.0`), `zstd-sys` (`MIT` wrapper + Facebook Zstandard `BSD-3-Clause`), `libsqlite3-sys` (`MIT` wrapper + SQLite Public Domain).

### License Breakdown

| SPDX / License Field | Crate Count |
|---|---|
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 |
| `Apache-2.0 AND ISC` | 1 |
| `Apache-2.0 OR ISC OR MIT` | 1 |
| `Apache-2.0 OR MIT` | 6 |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | 3 |
| `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 |
| `BSD-3-Clause` | 4 |
| `BSD-3-Clause AND BSD-2-Clause` | 1 |
| `ISC` | 2 |
| `MIT` | 25 |
| `MIT OR Apache-2.0` | 102 |
| `MIT OR Apache-2.0 OR BSD-1-Clause` | 1 |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 1 |
| `MIT/Apache-2.0` | 5 |
| `Unlicense OR MIT` | 3 |
| `Unlicense/MIT` | 2 |

## Direct Rust Core Dependencies (`core/`) + Platform Clients

| Crate / Package | Locked Version | Scope | Source | SPDX License | Obligation |
|---|---|---|---|---|---|
| `bytes` | `1.12.2` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `clap` | `4.6.10` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `hex` | `0.4.3` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `hmac` | `0.12.1` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `http` | `1.6.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `http-body-util` | `0.1.5` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `hyper` | `1.13.1` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `hyper-util` | `0.1.22` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `libc` | `0.2.192` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `rand` | `0.8.8` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `rcgen` | `0.13.2` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `rusqlite` | `0.32.1` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `rustls` | `0.23.49` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `Apache-2.0 OR ISC OR MIT` | Retain copyright & license notice |
| `rustls-pki-types` | `1.16.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `serde` | `1.0.230` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `serde_json` | `1.0.157` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `sha2` | `0.10.9` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `socket2` | `0.5.10` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `socket2` | `0.6.7` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `spake2` | `0.4.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `subtle` | `2.6.1` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `BSD-3-Clause` | Retain copyright & license notice |
| `tempfile` | `3.27.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `thiserror` | `2.0.24` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `tokio` | `1.55.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `tokio-rustls` | `0.26.6` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `tracing` | `0.1.45` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `tracing-subscriber` | `0.3.24` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT` | Retain copyright & license notice |
| `uuid` | `1.30.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `Apache-2.0 OR MIT` | Retain copyright & license notice |
| `walkdir` | `2.5.1` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `Unlicense/MIT` | Retain copyright & license notice |
| `windows-sys` | `0.101.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `windows-sys` | `0.52.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `windows-sys` | `0.59.0` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `windows-sys` | `0.61.2` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `MIT OR Apache-2.0` | Retain copyright & license notice |
| `zstd` | `0.13.6` | Core direct | `registry+https://github.com/rust-lang/crates.io-index` | `BSD-3-Clause` | Retain copyright & license notice |
| `tauri` / `tauri-build` / `tauri-plugin-dialog` (`apps/windows`) | `^2.2` / `^2.0` / `^2.2` | Windows client | crates.io | `Apache-2.0 OR MIT` | Verify exact `Cargo.lock` on Windows build host |
| `windows` (`apps/windows`, `cfg(windows)`) | `0.58` | Windows BLE / Wi-Fi Direct | crates.io | `MIT OR Apache-2.0` | Verify exact `Cargo.lock` on Windows build host |
| HarmonyOS Official SDK Kits & NDK (`@kit.*`, `libace_napi.z.so`) | HarmonyOS 26.0.1 (API 26) | HarmonyOS app | Huawei Official SDK | Huawei HarmonyOS SDK Terms | Review Huawei SDK distribution terms before public release |

## Complete Transitive Dependency List (`core/Cargo.lock`)

| Crate | Version | SPDX / License Field | Source |
|---|---|---|---|
| `ahash` | `0.8.17` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `aho-corasick` | `1.1.5` | `Unlicense OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `anstream` | `1.0.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `anstyle` | `1.0.15` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `anstyle-parse` | `1.0.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `anstyle-query` | `1.1.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `anstyle-wincon` | `3.0.12` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `atomic-waker` | `1.1.2` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `bitflags` | `2.13.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `block-buffer` | `0.10.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `bumpalo` | `3.20.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `bytes` | `1.12.2` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `cc` | `1.15.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `cfg-if` | `1.0.5` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `clap` | `4.6.10` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `clap_builder` | `4.6.10` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `clap_derive` | `4.6.9` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `clap_lex` | `1.1.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `colorchoice` | `1.0.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `cpufeatures` | `0.2.17` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `crypto-common` | `0.1.7` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `curve25519-dalek` | `4.1.3` | `BSD-3-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |
| `curve25519-dalek-derive` | `0.1.1` | `MIT/Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `deranged` | `0.5.9` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `digest` | `0.10.7` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `errno` | `0.3.15` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `fallible-iterator` | `0.3.0` | `MIT/Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `fallible-streaming-iterator` | `0.1.9` | `MIT/Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `fastrand` | `2.5.0` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `fiat-crypto` | `0.2.9` | `MIT OR Apache-2.0 OR BSD-1-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |
| `find-msvc-tools` | `0.1.18` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `futures-core` | `0.3.34` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `futures-task` | `0.3.34` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `futures-util` | `0.3.34` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `generic-array` | `0.14.7` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `getrandom` | `0.2.17` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `getrandom` | `0.4.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hashbrown` | `0.14.5` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hashlink` | `0.9.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `heck` | `0.5.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hex` | `0.4.3` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hkdf` | `0.12.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hmac` | `0.12.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `http` | `1.6.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `http-body` | `1.1.0` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `http-body-util` | `0.1.5` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `httparse` | `1.10.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `httpdate` | `1.0.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hyper` | `1.13.1` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `hyper-util` | `0.1.22` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `is_terminal_polyfill` | `1.70.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `itoa` | `1.0.19` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `jobserver` | `0.1.36` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `js-sys` | `0.3.107` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `lazy_static` | `1.5.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `libc` | `0.2.192` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `libsqlite3-sys` | `0.30.1` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `linux-raw-sys` | `0.12.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `log` | `0.4.35` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `matchers` | `0.2.0` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `memchr` | `2.8.4` | `Unlicense OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `mio` | `1.2.6` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `nu-ansi-term` | `0.50.3` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `num-conv` | `0.2.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `once_cell` | `1.21.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `once_cell_polyfill` | `1.70.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `pin-project-lite` | `0.2.19` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `pkg-config` | `0.3.34` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `powerfmt` | `0.2.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `ppv-lite86` | `0.2.21` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `proc-macro2` | `1.0.107` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `r-efi` | `7.2.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rand` | `0.8.8` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rand_chacha` | `0.3.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rand_core` | `0.6.4` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rcgen` | `0.13.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `regex-automata` | `0.4.19` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `regex-syntax` | `0.8.12` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `ring` | `0.17.14` | `Apache-2.0 AND ISC` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rusqlite` | `0.32.1` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustc_version` | `0.4.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustix` | `1.1.7` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustls` | `0.23.49` | `Apache-2.0 OR ISC OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustls-pki-types` | `1.16.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustls-webpki` | `0.103.17` | `ISC` | `registry+https://github.com/rust-lang/crates.io-index` |
| `rustversion` | `1.0.23` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `same-file` | `1.0.6` | `Unlicense/MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `semver` | `1.0.28` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `serde` | `1.0.230` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `serde_core` | `1.0.230` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `serde_derive` | `1.0.230` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `serde_json` | `1.0.157` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `sharded-slab` | `0.1.7` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `signal-hook-registry` | `1.4.9` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `slab` | `0.4.12` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `smallvec` | `1.16.7` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `socket2` | `0.5.10` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `socket2` | `0.6.7` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `spake2` | `0.4.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `strsim` | `0.11.1` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `subtle` | `2.6.1` | `BSD-3-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `thiserror` | `2.0.24` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `thiserror-impl` | `2.0.24` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `thread_local` | `1.1.10` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `time` | `0.3.55` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `time-core` | `0.1.9` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tokio` | `1.55.0` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tokio-macros` | `2.7.2` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tokio-rustls` | `0.26.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tracing` | `0.1.45` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tracing-attributes` | `0.1.32` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tracing-core` | `0.1.37` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tracing-log` | `0.2.0` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `tracing-subscriber` | `0.3.24` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `try-lock` | `0.2.5` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `untrusted` | `0.9.0` | `ISC` | `registry+https://github.com/rust-lang/crates.io-index` |
| `utf8parse` | `0.2.2` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `uuid` | `1.30.0` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `valuable` | `0.1.1` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `vcpkg` | `0.2.15` | `MIT/Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `walkdir` | `2.5.1` | `Unlicense/MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `want` | `0.3.2` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `wasi` | `0.11.1+wasi-snapshot-preview1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `wasm-bindgen` | `0.2.130` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `wasm-bindgen-macro` | `0.2.130` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `wasm-bindgen-macro-support` | `0.2.130` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `wasm-bindgen-shared` | `0.2.130` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `winapi-util` | `0.1.11` | `Unlicense OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-link` | `0.101.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-sys` | `0.101.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-sys` | `0.52.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-sys` | `0.59.0` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows-targets` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_aarch64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_aarch64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_i686_gnu` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_i686_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_i686_msvc` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_x86_64_gnu` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_x86_64_gnullvm` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `windows_x86_64_msvc` | `0.52.6` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `yasna` | `0.5.2` | `MIT OR Apache-2.0` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zerocopy` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zerocopy-derive` | `0.8.66` | `BSD-2-Clause OR Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zmij` | `1.0.23` | `MIT` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zstd` | `0.13.6` | `BSD-3-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zstd-safe` | `7.4.2` | `BSD-3-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |
| `zstd-sys` | `2.2.1+zstd.1.6.0` | `BSD-3-Clause AND BSD-2-Clause` | `registry+https://github.com/rust-lang/crates.io-index` |

# ZTransfer Real-Device Acceptance & Benchmark Plan (M3–M4)

> **Important**: Linux loopback tests prove protocol, cryptography, and crash-recovery correctness ONLY. They MUST NEVER be reported as Wi-Fi throughput or as completion of M4 real-device acceptance.

## 1. Prerequisites

1. **Windows PC**: Windows 10/11 with Wi-Fi + Bluetooth LE adapter; build `apps/windows/src-tauri` via `cargo build --release --manifest-path apps\windows\src-tauri\Cargo.toml`.
2. **HarmonyOS NEXT Phone**: Developer Mode + USB Debugging enabled; run `scripts\build-harmony-rust-napi.ps1 -SdkRoot "E:\HuaWei\SDK"`, open `apps/harmony/` in DevEco Studio on Windows, apply local debug signing, and run on the physical phone.
3. **No Shared-LAN Dependency**: Test both (a) same LAN and (b) isolated/separate networks (phone on cellular / different Wi-Fi, PC on campus Wi-Fi with AP isolation).
4. **Dedicated Test Directory**: Generate 1 GB / 10 GB / 50 GB test files on-demand in a dedicated scratch folder with sufficient free space (do NOT commit test files to Git).

## 2. Mandatory Acceptance Matrix

| # | Scenario | Procedure | Pass Criteria |
|---|---|---|---|
| 1 | Near-field discovery & 3-tier visibility | Toggle `所有人可见` / `仅信任设备` / `不可见` on both sides; verify strangers cannot see `仅信任设备` / `不可见` | Discovery obeys all 3 modes over both LAN and BLE; connected peers move into「已连接设备」and disappear from discovery lists |
| 2 | Router-less Direct-Link: HarmonyOS -> Windows | Separate networks; pick file/photo on HarmonyOS -> click Windows in「蓝牙发现设备」-> enter 6-digit PIN on Windows -> click「保存到默认目录」or「另存为...」 | HarmonyOS creates `DIRECT-ZT-*` P2P group; Windows joins via `wlanapi`, pulls file outbound (bypassing Public Firewall), verifies SHA-256;「另存为...」does not alter persisted default save dir |
| 3 | Router-less Direct-Link: Windows -> HarmonyOS (Reverse-GATT + Role-Swap) | Separate networks; drag file/folder on Windows -> click HarmonyOS in「蓝牙发现设备」-> enter 6-digit PIN on HarmonyOS | Windows sets wakeup bit `0x10`; HarmonyOS reverse-connects GATT, hosts DHCP-backed P2P AP; Windows joins & uploads outbound; standalone media saves to Gallery `ZTransfer`, folders save to `Download/org.ztransfer.harmony/` |
| 4 | Persistent default dir & smooth teardown | Change Windows default receive dir -> restart `ztransfer-windows.exe`; click「关闭直连」on HarmonyOS | Windows remembers custom default dir across restart; HarmonyOS UI remains responsive during P2P group teardown; Windows restores prior Wi-Fi |
| 5 | Bidirectional 1 GB / 10 GB / 50 GB & adaptive Zstd | Transfer 1 GB / 10 GB / 50 GB (both incompressible `.mp4`/random and compressible text/logs/folders with empty dirs) | Independent `sha256sum` / `Get-FileHash` matches; empty dirs preserved; compressible batches show bytes saved without degrading total transfer time |
| 6 | Disconnect + IP change at 10%, 50%, 95% | Drop Wi-Fi mid-transfer, reconnect (including with changed IP), resume | Task resumes by verified peer fingerprint + `transfer_id`; committed chunks are NOT retransmitted |
| 7 | Multi-device & security isolation | Run two devices nearby; send conflicting chunk / wrong PIN 5x / reject transfer | 5 wrong PINs lock session; rejected transfer writes 0 bytes; Reverse-GATT send cannot be hijacked by another device's handshake |
| 8 | Exception protection | Mutate source file mid-pause; fill target disk; pre-create colliding filename; cancel mid-transfer | Source mutation halts task; low disk pauses recoverably; colliding file renamed (`Name (1)`); cancel cleans only `.ztransfer-staging/` owned temp file |

## 3. Required Measurement Log Template

Record every real-device run in sanitized form (no pairing secrets, passwords, or private paths):

| Field | Value |
|---|---|
| Git Commit | `<commit-sha>` |
| Phone Model & HarmonyOS Version | `<e.g. HUAWEI nova 14 Pro / HarmonyOS NEXT>` |
| PC Model, Windows Version & Wi-Fi/BT NIC | `<e.g. ASUS TUF 6 Pro / Win11>` |
| Link Mode & Wi-Fi Band | `<LAN / BLE Direct-Link (HarmonyOS P2P GO) · 5 GHz / 2.4 GHz>` |
| Direction & Payload | `<HarmonyOS->Win / Win->HarmonyOS · file/folder size>` |
| Discovery / Pairing / AP-Join / First-Chunk Latency (s) | `<t_disc / t_pair / t_link / t_first>` |
| Total Elapsed Time (s) & Effective MB/s | `<wall-clock from Confirm Send to Verified File Openable>` |
| Peak RSS Memory (Phone / PC) | `<MB>` |
| Independent SHA-256 Match | `<PASS / FAIL>` |

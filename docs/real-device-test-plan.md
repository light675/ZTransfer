# ZTransfer Real-Device Acceptance & Benchmark Plan (M3–M4)

> **Important**: Linux loopback tests prove protocol, cryptography, and crash-recovery correctness ONLY. They MUST NEVER be reported as Wi-Fi throughput or as completion of M4 real-device acceptance.

## 1. Prerequisites

1. **Windows PC**: Windows 10/11 with Wi-Fi + Bluetooth LE adapter; build `apps/windows/` via `scripts/verify-windows.ps1`.
2. **HarmonyOS NEXT Phone**: Developer Mode + USB Debugging enabled; open `apps/harmony/` in DevEco Studio on a trusted local Windows machine, apply local debug signing, install to phone.
3. **No Public Internet Dependency**: Phone on cellular data (or Router A), Windows on campus/home Wi-Fi (or Router B), plus a routerless test.
4. **Dedicated Test Directory**: Generate 1 GB / 10 GB / 50 GB test files on-demand in a dedicated scratch folder with sufficient free space (do NOT commit test files to Git).

## 2. Mandatory Acceptance Matrix

| # | Scenario | Procedure | Pass Criteria |
|---|---|---|---|
| 1 | Near-field discovery & duplicate device name | Place two devices with the exact same display name nearby; reject one transfer request | Correct device confirmed via BLE pairing / QR fingerprint; rejected request writes 0 bytes |
| 2 | Separate networks (Auto Wi-Fi Direct Legacy AP) | Phone on cellular, PC on Wi-Fi; confirm network switch prompt; transfer 1 GB | Temporary Wi-Fi Direct AP created by PC, credentials sent only over paired channel, phone joins and completes transfer; AP released on close |
| 3 | Separate networks (Manual Hotspot fallback) | Disable Wi-Fi Direct or keep existing user hotspot active; follow manual hotspot guide; transfer 1 GB | Existing user hotspot is NOT torn down; transfer completes cleanly; separately record auto vs manual results |
| 4 | Bidirectional 1 GB / 10 GB / 50 GB | Run HarmonyOS -> Windows (`upload`) and Windows -> HarmonyOS (`pull`) for 1 GB, 10 GB, and 50 GB | Independent `sha256sum` / `Get-FileHash` matches source & destination; UI shows progress, effective MB/s, ETA |
| 5 | Disconnect + IP change at 10%, 50%, 95% | In separate runs, drop Wi-Fi at ~10%, ~50%, and ~95%, reconnect with a changed IP address | Task resumes automatically by verified peer fingerprint + `transfer_id`; committed chunks are NOT retransmitted |
| 6 | PC sleep & App force-restart | Put Windows PC to sleep mid-transfer, wake up; separately force-close phone/PC app and reopen | Unfinished task shown in UI; resuming after re-auth finishes with exact SHA-256 and 0 duplicate files |
| 7 | BLE disconnect during active Wi-Fi transfer | Turn off/move out of BLE range after Wi-Fi session is active | Active encrypted Wi-Fi transfer continues uninterrupted |
| 8 | Exception protection | Mutate source file mid-pause; fill target disk; pre-create colliding filename; cancel mid-transfer | Source mutation halts old task; low disk pauses recoverably; colliding file renamed (not overwritten); cancel cleans only owned staging temp file |

## 3. Required Measurement Log Template

Record every real-device run in sanitized form (no pairing secrets, passwords, or private paths):

| Field | Value |
|---|---|
| Git Commit | `<commit-sha>` |
| Phone Model & HarmonyOS Version | `<e.g. Mate 60 Pro / HarmonyOS NEXT 5.x>` |
| PC Model, Windows Version & Wi-Fi NIC | `<e.g. Intel AX211 / Win11 24H2>` |
| Network Mode & Wi-Fi Band | `<Auto Wi-Fi Direct / Manual Hotspot / LAN · 5 GHz / 2.4 GHz>` |
| Direction & File Size | `<Phone->PC / PC->Phone · 1 / 10 / 50 GB>` |
| Discovery / Pairing / Link-Setup / First-Chunk Latency (s) | `<t_disc / t_pair / t_link / t_first>` |
| Total Elapsed Time (s) & Effective MB/s | `<wall-clock from Confirm Send to Verified File Openable>` |
| Peak RSS Memory (Phone / PC) | `<MB>` |
| Reconnect Time (s) & Retransmitted Bytes | `<s / bytes>` |
| Independent SHA-256 Match | `<PASS / FAIL>` |

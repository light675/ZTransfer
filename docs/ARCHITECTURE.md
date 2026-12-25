# ZTransfer Modular Architecture Guide (`docs/ARCHITECTURE.md`)

ZTransfer is organized into four cleanly separated layers so cryptographic/protocol core logic is written once in Rust, platform radio/storage APIs stay isolated in thin adapters, and future dissemination strategies (e.g. epidemic/mesh relay) can be swapped in without touching BLE GATT or UI layers.

```mermaid
flowchart TD
    subgraph UI["Presentation Layer"]
        WinUI["apps/windows/ui/\nindex.html · styles.css · device-lists.js · app.js"]
        HmUI["apps/harmony/entry/src/main/ets/\npages/Index.ets · components/DeviceListsPanel.ets"]
    end

    subgraph Adapters["Platform Radio & Storage Adapters"]
        WinRadio["apps/windows/src-tauri/src/radio/\nmod.rs · ble_gatt.rs · wifi_direct.rs · send_queue.rs"]
        HmNet["apps/harmony/.../network/\nDirectLinkManager.ets · GattFramer.ets\nP2pWifiHost.ets · BleSendQueue.ets · NativeBridge.ets"]
        HmStore["apps/harmony/.../storage/\nFilePicker.ets · StorageRouter.ets"]
    end

    subgraph Bridge["FFI / Runtime Bridges"]
        Tauri["apps/windows/src-tauri/src/main.rs\n(Tauri v2 Commands + Native Dialog/DragDrop)"]
        Napi["core/ztransfer-ohos-napi/src/lib.rs\n(libztransfer_napi.so C-ABI Bridge)"]
    end

    subgraph Core["Shared Rust Core (core/ztransfer-core)"]
        Engine["engine.rs (Unified ZTransferEngine Facade)"]
        Proto["server.rs · client.rs · protocol.rs · error.rs"]
        Sec["crypto.rs · pake.rs · path_safety.rs"]
        Net["discovery.rs · direct_link.rs · network.rs"]
        Data["compression.rs · storage.rs · store.rs · fault.rs"]
    end

    WinUI --> Tauri
    Tauri --> WinRadio
    Tauri --> Engine
    WinRadio --> Engine

    HmUI --> HmNet
    HmUI --> HmStore
    HmNet --> Napi
    Napi --> Engine

    Engine --> Proto
    Engine --> Sec
    Engine --> Net
    Engine --> Data
```

## 1. Layer Breakdown

### 1.1 Shared Rust Core (`core/ztransfer-core/src/`)
Zero GUI or OS-window dependencies; compiled identically into Windows (`ztransfer-windows.exe`), HarmonyOS (`libztransfer_napi.so` for `arm64-v8a` & `x86_64`), and the CLI test harness (`ztransfer-cli`):

| Module | Single Responsibility |
|---|---|
| `engine.rs` | High-level `ZTransferEngine` facade owning runtime handle (`rt_handle`), persistent settings, send/pull orchestration, and UI `EngineStateSnapshot` |
| `crypto.rs` | Ed25519 X.509 self-signed identity, dynamic mTLS 1.3 configs, cert fingerprint pinning, scoped HMAC transfer tokens |
| `pake.rs` | 6-digit PIN `SPAKE2<Ed25519Group>` session state machine with 120 s TTL, 5-attempt lockout, and TLS cert-fingerprint confirmation MACs |
| `discovery.rs` | Multi-NIC UDP multicast/broadcast LAN discovery & 3-tier visibility (`Everyone`, `TrustedOnly` rotating 12B HMAC tags, `Invisible`) |
| `direct_link.rs` | Compact 10–22 byte BLE beacons (`0xFE74`/`0x5A54`, Reverse-GATT wakeup bit `0x10`), AES-256-GCM AP credential sealing, and BLE SPAKE2/Role-Swap state machine |
| `compression.rs` | Folder tree & empty-dir scanner + 3-tier adaptive Zstd compressor (`ZTFB\x01` small-file bundles) |
| `server.rs` / `client.rs` | Hyper HTTP/1.1 over mTLS 1.3 server & client (pairing, single-file upload, folder batch upload, and outbound Pull) |
| `store.rs` / `storage.rs` / `path_safety.rs` | Crash-safe SQLite WAL persistence (`app_settings`, `paired_peers`, `transfers`, `received_chunks`, `batches`, `pull_offers`), 64-bit file I/O, atomic commit, symlink/traversal/rename guards |
| `network.rs` / `fault.rs` / `ble.rs` | Transport link decision guard, deterministic crash/fault injector for tests, and legacy v1 BLE test helper |

### 1.2 Windows Adapter (`apps/windows/`)
- `src-tauri/src/main.rs`: Tauri v2 commands, native file/folder/save-as pickers (`tauri-plugin-dialog`), OS drag-drop events.
- `src-tauri/src/radio/mod.rs`: `WindowsRadioController` state, `ConnectedPeerInfo`, `PendingOutboundBleSend` (session-bound), 20-byte GATT framing (with 65,535-byte bound), TCP reachability probe, debug logger.
- `src-tauri/src/radio/ble_gatt.rs`: WinRT `GattServiceProvider` (`0xFE74` + ServiceData + `Read` Pull-Read queue), `BluetoothLEAdvertisementWatcher`, and Reverse-GATT wakeup initiator.
- `src-tauri/src/radio/wifi_direct.rs`: Win32 `wlanapi.dll` temporary WPA2 profile join & prior Wi-Fi profile restoration.
- `src-tauri/src/radio/send_queue.rs`: **Pluggable multi-target BLE dispatch strategy** (currently Option A sequential queue).
- `ui/device-lists.js` & `ui/app.js`: Separated 3-list view + mutually exclusive multi-select + keyed incremental DOM updates.

### 1.3 HarmonyOS NEXT Adapter (`apps/harmony/entry/src/main/ets/`)
- `network/NativeBridge.ets`: Typed ArkTS wrapper over `libztransfer_napi.so` + collision-safe bounded-memory URI staging (`resolveUrisToSendablePaths`).
- `network/GattFramer.ets`: 20-byte ATT-safe GATT chunk framing/reassembly (with 65,535-byte bound) and AD beacon parser (`0x16`/`0xFF`).
- `network/P2pWifiHost.ets`: HarmonyOS `wifiManager.createGroup` P2P AP host + deferred non-blocking teardown (`removeGroup`).
- `network/BleSendQueue.ets`: **Pluggable multi-target BLE dispatch strategy** (Option A sequential queue).
- `network/DirectLinkManager.ets`: BLE advertising/scanning, Reverse-GATT wakeup client, Pull-Read transport, and connected-peer registry.
- `storage/FilePicker.ets` & `storage/StorageRouter.ets`: System document picker + Option A smart Gallery (`ZTransfer` album with full-write verification) / `Download/org.ztransfer.harmony/` router.
- `components/DeviceListsPanel.ets` & `pages/Index.ets`: Reusable 3-list + multi-select ArkTS component and main page shell.

## 2. Extending Dissemination Strategies (e.g., Epidemic / Mesh Relay)

Both platforms isolate multi-device dispatch behind single-responsibility queue modules:
- Windows: [send_queue.rs](file:///home/ubuntu/ZTransfer/apps/windows/src-tauri/src/radio/send_queue.rs)
- HarmonyOS: [BleSendQueue.ets](file:///home/ubuntu/ZTransfer/apps/harmony/entry/src/main/ets/network/BleSendQueue.ets)

Future strategies (e.g., epidemic/gossip forwarding where receivers re-seed chunks to nearby peers) can be added as new strategy modules alongside `send_queue.rs` / `BleSendQueue.ets` without changing the mTLS core, BLE GATT transport, or 3-list UI.

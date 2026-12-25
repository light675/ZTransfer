# ZTransfer Wire Protocol Specification (`ztransfer/1` + v0.2–v0.5 Extensions)

**Version**: `1` (core transfer) + `v0.2` (LAN discovery / SPAKE2 / adaptive compression) + `v0.5` (BLE Direct-Link / Reverse-GATT / Pull-Read)  
**Scope**: HarmonyOS NEXT <-> Windows local-only bidirectional large-file & folder transfer with crash-safe resume.

---

## 1. Design Principles

1. **Zero cloud, zero account, zero external router requirement**: Transfers run over a local IP link (LAN or temporary Wi-Fi P2P Direct-Link).
2. **BLE is strictly for discovery, authenticated pairing, and encrypted AP rendezvous**: File payloads never traverse BLE.
3. **Always-on Mutual TLS 1.3**: Both endpoints authenticate via Ed25519 X.509 certificates pinned by SHA-256 DER fingerprint. Unpaired clients may ONLY reach `/api/v1/pair/*` (protected by SPAKE2 key confirmation bound to both observed TLS certificate fingerprints); all transfer, batch, offer, and health endpoints require the verified client certificate fingerprint to exist in SQLite `paired_peers`.
4. **64-bit offsets & bounded memory**: All file sizes and chunk offsets use unsigned 64-bit integers (`u64`, validated `<= i64::MAX`). Default chunk size is `8 MiB` (`8_388_608` bytes), negotiable within `[4 KiB, 32 MiB]`.
5. **Direction semantics**: `Upload` means HTTP/mTLS client pushes (`PUT`) chunks to the peer's HTTP/mTLS server; `Pull` means HTTP/mTLS client fetches (`GET`) offered chunks from the peer's HTTP/mTLS server.

---

## 2. Scoped Transfer Authorization Token

Each transfer uses an HMAC-SHA256 token derived from the paired `session_secret` and bound to `(transfer_id, sender_fingerprint, receiver_fingerprint, direction, expires_at_unix)`:

- Format: `v1.<expires_at_unix>.<hex_hmac_sha256>` in header `X-ZTransfer-Auth`.
- Unconditionally rejected on signature mismatch, expiry, wrong peer certificate fingerprint, or mismatched `transfer_id`.

---

## 3. File Version Identity

`file_version_hash = SHA-256(size_bytes || mtime_unix_ns || chunk_size || head_sha256 || tail_sha256)` (1 MiB head & tail samples).  
Any mismatch in size, mtime, head/tail digest, or previously committed chunk sample digests halts transfer with `409 SOURCE_FILE_CHANGED`.

---

## 4. HTTPS/mTLS Endpoints (`/api/v1`)

### 4.1 Pre-Pairing Routes (TLS 1.3 Client Cert Required; SPAKE2 Authenticated)
- `POST /api/v1/pair/start` — Initiator sends SPAKE2 `msg_a` + transfer preview.
- `POST /api/v1/pair/{session_id}/poll` — Initiator polls until responder enters the 6-digit PIN (`msg_b` + `confirm_b`).
- `POST /api/v1/pair/{session_id}/finish` — Initiator sends `confirm_a` bound to both observed TLS certificate fingerprints; both peers persist `session_secret` in SQLite.

### 4.2 Paired-Peer Routes (Verified Paired Certificate Fingerprint Required)
- `GET /api/v1/health` -> `{ protocol_version, device_fingerprint, status: "ready" }`

#### Upload Flow (Client -> Server)
1. `POST /api/v1/transfers/propose` — Checks auth, path safety, receiver accept policy (optional per-transfer `save_dir` override), and disk capacity; returns committed chunks + sample hashes for resume.
2. `GET /api/v1/transfers/{transfer_id}/status` — Returns durable SQLite state & completion receipt.
3. `PUT /api/v1/transfers/{transfer_id}/chunks/{chunk_index}` — Headers `X-ZTransfer-Auth`, `X-ZTransfer-Offset`, `X-ZTransfer-Length`, `X-ZTransfer-Chunk-Sha256`, `X-ZTransfer-File-Version-Hash`, optional `X-ZTransfer-Compression: none|zstd` & `X-ZTransfer-Raw-Length`. Checks SQLite committed chunk digest **before** writing staging file (idempotent on matching digest, `409 CHUNK_CONFLICT` without mutating disk on differing digest), writes + `sync_data()`, commits SQLite transaction.
4. `POST /api/v1/transfers/{transfer_id}/finalize` — Verifies full SHA-256 of staging file, resolves conflict-safe non-overwriting path, atomically renames into target directory, marks `completed`.
5. `POST /api/v1/transfers/{transfer_id}/cancel` — Optional safe cleanup of owned `.ztransfer-staging/` temp file only.

#### Folder / Small-File Batch Flow
- `POST /api/v1/batches/propose` — Negotiates top-level folder conflict rename (`Folder` -> `Folder (1)`), checks capacity, recreates `empty_dirs` verbatim.
- `PUT /api/v1/batches/{batch_id}/bundles/{bundle_index}` — Checks SQLite committed bundle digest **before** unpacking (preventing duplicate files on replay), streams `ZTFB\x01` bundle (`< 1 MiB` files, `<= 8 MiB` / 500 files), writes each small file via sibling temp file + `sync_data()` + atomic rename.

#### Pull Flow (Server -> Client; also used for Firewall-Proof HarmonyOS -> Windows Direct-Link)
1. `GET /api/v1/offers` — Lists pending `PullOffer`s authorized for the authenticated client's fingerprint.
2. `POST /api/v1/offers/{transfer_id}/respond` — Client accepts or rejects an offer.
3. `GET /api/v1/offers/{transfer_id}/chunks/{chunk_index}` — Re-verifies source `file_version_hash`, serves chunk + SHA-256 headers.
4. `POST /api/v1/offers/{transfer_id}/complete` — Client reports locally verified `final_sha256` and `bytes_verified`.

---

## 5. Structured Error Codes

| HTTP Status | Error Code | Meaning / Recovery |
|---|---|---|
| 400 | `INVALID_PATH` | Absolute path, `..`, reserved Windows device name, or symlink escape rejected |
| 400 | `INVALID_CHUNK_BOUNDS` | Offset/length mismatch, overflow, or out-of-range chunk index |
| 401 | `AUTH_INVALID_OR_EXPIRED` | Invalid signature, unpaired cert, wrong peer/transfer, or expired token |
| 403 | `TRANSFER_REJECTED` | Receiver rejected transfer |
| 409 | `SOURCE_FILE_CHANGED` | Source file version mismatch; halt old task |
| 409 | `CHUNK_CONFLICT` | Committed chunk/bundle digest conflicts with incoming payload (existing data preserved) |
| 409 | `TEMP_FILE_CORRUPTED` | Final full-file SHA-256 or size mismatch |
| 422 | `CHECKSUM_MISMATCH` | Incoming chunk/bundle SHA-256 mismatch; retryable |
| 507 | `INSUFFICIENT_STORAGE` | Target storage below required capacity; recoverable pause |

---

## 6. v0.2 LAN Discovery, SPAKE2 & Adaptive Zstd Compression

- **LAN Discovery (`discovery.rs`)**: Multi-NIC UDP multicast `239.255.77.84:47442` + directed subnet broadcast.
  - `everyone`: ephemeral ID + editable nickname + HTTPS port + rotating trust tags.
  - `trusted_only`: ONLY 15-min rotating 12-byte anonymous HMAC tags (invisible to strangers).
  - `invisible`: emits zero beacons (outbound sends still allowed).
- **6-Digit PIN SPAKE2 (`pake.rs`)**: `SPAKE2<Ed25519Group>`, 120 s TTL, max 5 wrong attempts, certificate-fingerprint-bound confirmation MACs (`confirm_a`, `confirm_b`).
- **3-Tier Adaptive Compression (`compression.rs`)**: Tier 1 extension fast-skip; Tier 2 chunk-0 Zstd level-1 speed/ratio probe (`ratio <= 0.85` AND `compress_speed >= 2x wifi_speed`, else raw); Tier 3 `< 1 MiB` bundles. `X-ZTransfer-Chunk-Sha256` always hashes uncompressed raw bytes.

---

## 7. v0.5 Router-less BLE Direct-Link (`direct_link.rs`, Reverse-GATT & Pull-Read)

*(Note: `core/ztransfer-core/src/ble.rs` contains the legacy v1 12-byte BLE helper kept for historical core tests; production BLE discovery and rendezvous use `direct_link.rs`.)*

### 7.1 Compact BLE Beacon (`10..=22` bytes)
- **HarmonyOS advertises**: Manufacturer Specific Data (Company ID `0x5A54`) + Scan Response 16-bit Service UUID `0xFE74` (`0000fe74-0000-1000-8000-00805f9b34fb`).
- **Windows advertises**: Connectable `GattServiceProvider` 16-bit Service UUID `0xFE74` with `ServiceData` (AD Type `0x16`) carrying the exact same `10..=22` byte payload:
  - `[0..2]`: magic `0x5A, 0x54` (`"ZT"`)
  - `[2]`: version `0x02`
  - `[3]`: `flags`:
    - `bits 0..1`: `0 = Everyone`, `1 = TrustedOnly`
    - `bit 2 (0x04)`: `can_host_ap` (`true` on HarmonyOS, `false` on Windows)
    - `bit 3 (0x08)`: `can_join_ap`
    - `bit 4 (0x10)`: `has_pending_offer` (Reverse-GATT wakeup signal)
  - `[4..8]`: first 4 bytes of ephemeral ID
  - `[8..10]`: HTTPS listen port (big-endian `u16`)
  - `[10..22]`: UTF-8 nickname truncated to `<= 12` bytes (`Everyone`), or 12-byte rotating HMAC trust tag (`TrustedOnly`).

### 7.2 GATT Service & 20-Byte Framed Pull-Read (`0xFE74`)
- `INFO_CHAR` (`7a540003-5a54-4652-8000-00805f9b34fb`): `READ` JSON device info.
- `PAIRING_CHAR` (`7a540002-5a54-4652-8000-00805f9b34fb`): `READ | WRITE | WRITE_NO_RESPONSE | NOTIFY` on Windows; handles framed JSON `DirectLinkPacket`s.
- **Framing**: `[0x5A, 0x54, len_hi, len_lo, ...utf8_json]` (strictly bounded to `<= 65,535` bytes), sliced into `20`-byte ATT-minimum-safe chunks.
- **Pull-Read**: Windows queues outbound reply/offer frames in `outbound_gatt_frames` (bound by `session_id`) and serves one 20-byte chunk per `ReadRequested` (with a 1-byte Notify hint), avoiding multi-frame unconfirmed Notify drops.

### 7.3 Reverse-GATT Wakeup & Role-Swap P2P Group Owner
- **HarmonyOS -> Windows**: HarmonyOS creates a DHCP-backed Wi-Fi P2P group (`wifiManager.createGroup`, `192.168.49.1`), connects its GATT client to Windows `0xFE74`, runs SPAKE2 PIN or trusted handshake, publishes `PullOffer`s via `publish_pull_offers`, and sends AES-256-GCM sealed AP credentials (`PinDirectCommit`). Windows joins via Win32 `wlanapi` temporary profile and pulls files **outbound** via `start_direct_pull_watcher` (bypassing Windows Public Firewall inbound blocks).
- **Windows -> HarmonyOS**: Windows queues a Role-Swap offer (`initiator_can_host_ap: false` / `role_swap_requested: true`) bound to `session_id` and sets `flags |= 0x10` (`has_pending_offer`). HarmonyOS spots the wakeup bit, reverse-connects its GATT client to Windows `0xFE74`, pulls the offer, prompts PIN (or auto-verifies trusted peer), creates its DHCP-backed Wi-Fi P2P group (`receiver_hosts`), and sends AES-256-GCM sealed AP credentials back. Windows joins via `wlanapi` and uploads **outbound** via `start_send_paths`.

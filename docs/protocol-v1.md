# ZTransfer Wire Protocol Specification (`ztransfer/1`)

**Version**: `1`  
**Status**: Initial Implementation Draft (v0.1)  
**Scope**: HarmonyOS NEXT (phone) <-> Windows (PC) local-only bidirectional large-file transfer with crash-safe resume.

## 1. Design Principles

1. **Zero cloud, zero account, zero external router requirement**: All data transfers occur over a local IP link (reused LAN, Windows Wi-Fi Direct Legacy AP, or user-guided manual hotspot).
2. **BLE is strictly for discovery, authenticated pairing, and connection negotiation**: No file content travels over BLE.
3. **Always-on Mutual TLS 1.3**: Both endpoints authenticate each other with Ed25519 X.509 certificates pinned by SHA-256 DER fingerprint exchanged over an authenticated pairing channel. Certificate verification is never disabled and plaintext fallback is prohibited.
4. **Windows listens, phone initiates**: Windows binds only to the selected local network interface; HarmonyOS opens the HTTPS/mTLS connection. Upload (phone -> PC) uses `PUT` chunks; Pull (PC -> phone) uses `GET` chunks.
5. **64-bit offsets & bounded memory**: All file sizes and chunk offsets use unsigned 64-bit integers (`u64`, validated `<= i64::MAX` for SQLite storage). Default chunk size is `8 MiB` (`8_388_608` bytes), negotiable within `[64 KiB, 32 MiB]` (and test profiles down to `4 KiB`).

## 2. BLE Advertisement Format (`ztransfer/ble/v1`)

- **Service UUID**: `7a540001-5a54-4652-8000-00805f9b34fb`
- **Service Data Payload** (exactly 12 bytes):
  - `byte[0]`: Protocol version (`0x01`)
  - `byte[1]`: Capability bitmask:
    - `0x01`: Supports joining Wi-Fi Direct Legacy AP / WLAN
    - `0x02`: Supports hosting Wi-Fi Direct Legacy AP (Group Owner)
    - `0x04`: Supports Manual Hotspot fallback
    - `0x08`: Ready to accept pairing
  - `byte[2..10]`: 8-byte cryptographically random ephemeral ID (rotated on every discovery session and at least every 15 minutes)
  - `byte[10..12]`: 2-byte random session salt

**Privacy invariant**: The BLE advertisement MUST NOT contain filenames, device display names, phone numbers, email addresses, IP addresses, long-term certificate fingerprints, or cryptographic keys.

## 3. Authenticated Pairing & Session Authorization

### 3.1 Pairing Bootstrap

Exchanged ONLY over system-authenticated encrypted BLE GATT (Numeric Comparison / Passkey) or via user-scanned one-time QR/pairing code:

```json
{
  "version": 1,
  "session_id": "uuid-v4",
  "peer_fingerprint": "64-hex-sha256-of-cert-der",
  "display_label": "Human friendly label (never used as identity)",
  "pairing_nonce": "32-byte-base64url-random",
  "expires_at_unix": 1798139200,
  "network_hints": [
    {
      "kind": "lan_ipv4",
      "host": "192.168.137.1",
      "port": 47443,
      "interface_name": "Wi-Fi Direct"
    }
  ]
}
```

### 3.2 Scoped Transfer Authorization Token

Each transfer uses a signed HMAC-SHA256 token derived from the paired session secret and bound to:
- `transfer_id`
- `sender_fingerprint`
- `receiver_fingerprint`
- `direction` (`upload` | `pull`)
- `expires_at_unix`

Format: `v1.<expires_at_unix>.<hex_hmac_sha256>` transmitted in HTTP header `X-ZTransfer-Auth`.

Rejected unconditionally if:
- Signature fails verification
- Current UTC timestamp `> expires_at_unix` (expired / replayed authorization)
- Peer mTLS certificate fingerprint does not match the authorized sender/receiver for that transfer
- `transfer_id` does not match URL path

## 4. File Version Identity

```json
{
  "file_id": "uuid-or-stable-id",
  "relative_path": "vacation_4k.mp4",
  "size_bytes": 53687091200,
  "mtime_unix_ns": 1798130000000000000,
  "chunk_size": 8388608,
  "total_chunks": 6400,
  "head_sha256": "sha256-of-first-min(1MiB,size)",
  "tail_sha256": "sha256-of-last-min(1MiB,size)",
  "full_sha256": "optional-or-final-sha256"
}
```

`file_version_hash = SHA-256(size_bytes || mtime_unix_ns || chunk_size || head_sha256 || tail_sha256)`.
Any change to source size, modification timestamp, head/tail digest, or previously committed chunk sample digests immediately halts the transfer with `SOURCE_FILE_CHANGED`.

## 5. HTTPS/mTLS Endpoints (`/api/v1`)

All endpoints require mTLS with a paired peer fingerprint.

### 5.1 Health & Peer Identity
- `GET /api/v1/health` -> `200 OK { "protocol_version": 1, "device_fingerprint": "...", "status": "ready" }`

### 5.2 Upload Flow (Client -> Server, e.g., HarmonyOS -> Windows)
1. `POST /api/v1/transfers/propose`
   - Request: `{ transfer_id, direction: "upload", manifest: FileManifest, conflict_policy: "rename" | "reject" }`
   - Checks auth token, peer identity, path safety, receiver user acceptance policy, and free disk space (`available_bytes >= size_bytes + safety_margin`).
   - Returns `200 OK` with `{ accepted: true, status, transfer_id, committed_chunks, committed_sample_hashes }` or `403` / `409` / `507` with structured `ApiError`.
2. `GET /api/v1/transfers/{transfer_id}/status`
   - Returns current durable SQLite state: `{ transfer_id, status, file_version_hash, total_chunks, committed_chunks, committed_bytes, committed_sample_hashes, final_sha256, final_path, error_code }`.
   - Used for resume after disconnect/IP change/reboot AND recovery after lost completion receipt.
3. `PUT /api/v1/transfers/{transfer_id}/chunks/{chunk_index}`
   - Headers:
     - `X-ZTransfer-Auth`: transfer token
     - `X-ZTransfer-Offset`: decimal `u64`
     - `X-ZTransfer-Length`: decimal `u32`
     - `X-ZTransfer-Chunk-Sha256`: 64-char lowercase hex
     - `X-ZTransfer-File-Version-Hash`: 64-char lowercase hex
   - Body: raw chunk bytes.
   - Server validates offset (`== chunk_index * chunk_size`), length, bounds, SHA-256, writes to controlled temp file, `sync_data()`, commits SQLite transaction, returns `200 OK`.
   - Idempotent: re-sending an already committed chunk with matching SHA-256 returns `200 OK { already_committed: true }`; conflicting SHA-256 returns `409 Conflict`.
4. `POST /api/v1/transfers/{transfer_id}/finalize`
   - Body: `{ expected_size_bytes, expected_file_sha256 }`
   - Server verifies all chunks committed, streams temp file to verify full SHA-256, resolves conflict-safe path, syncs & atomically renames into target dir, commits SQLite `completed`, returns `200 OK { status: "completed", final_sha256, final_path }`.
   - Idempotent if already `completed` with matching `final_sha256`.
5. `POST /api/v1/transfers/{transfer_id}/cancel`
   - Body: `{ discard_partial: bool }`

### 5.3 Pull Flow (Server -> Client, e.g., Windows -> HarmonyOS)
1. `GET /api/v1/offers`
   - Lists active outgoing offers authorized for the authenticated client's certificate fingerprint.
2. `POST /api/v1/offers/{transfer_id}/respond`
   - Body: `{ accepted: bool, reason?: string }`
   - Client (receiver) records accept/reject after verifying manifest & local disk space.
3. `GET /api/v1/offers/{transfer_id}/chunks/{chunk_index}`
   - Server re-verifies source file version hasn't changed; if changed returns `409 Conflict` (`SOURCE_FILE_CHANGED`).
   - Returns raw chunk bytes with `X-ZTransfer-Offset`, `X-ZTransfer-Length`, `X-ZTransfer-Chunk-Sha256`, `X-ZTransfer-File-Version-Hash`.
4. `POST /api/v1/offers/{transfer_id}/complete`
   - Body: `{ final_sha256, bytes_verified }`
   - Client notifies server after locally verifying SHA-256 and committing the final file. Idempotent.

## 6. Structured Error Codes

| HTTP Status | Error Code | Meaning / Recovery |
|---|---|---|
| 400 | `INVALID_PATH` | Absolute path, `..`, reserved device name, or symlink escape rejected |
| 400 | `INVALID_CHUNK_BOUNDS` | Offset/length mismatch, overflow, or out-of-range chunk index |
| 401 | `AUTH_INVALID_OR_EXPIRED` | Invalid signature, wrong peer, wrong transfer, or expired token |
| 403 | `TRANSFER_REJECTED` | Receiver rejected transfer |
| 409 | `SOURCE_FILE_CHANGED` | Source file version mismatch; halt old task, require user restart |
| 409 | `CHUNK_CONFLICT` | Committed chunk digest conflicts with incoming chunk |
| 409 | `TEMP_FILE_CORRUPTED` | Final full-file SHA-256 or size mismatch; recoverable state preserved |
| 422 | `CHECKSUM_MISMATCH` | Incoming chunk SHA-256 mismatch; retry chunk |
| 507 | `INSUFFICIENT_STORAGE` | Target storage below required capacity; preserve recoverable state |

## 7. v0.2 Extensions (Zero-Config LAN Discovery, 6-Digit SPAKE2 Pairing & Adaptive Compression)

### 7.1 Zero-Config LAN Discovery & Three-Tier Visibility (`ztransfer-core/src/discovery.rs`)
- UDP multicast `239.255.77.84:47442` (+ local broadcast fallback).
- **`everyone`**: broadcasts random ephemeral ID, user-editable nickname, local HTTPS port, and rotating trust tags.
- **`trusted_only`**: broadcasts ONLY 15-minute rotating 12-byte anonymous HMAC tags (`HMAC-SHA256(session_secret, "ztransfer-lan-trust-tag-v2\0" || time_slot)[:12]`) — zero nickname, zero fingerprint, completely invisible to strangers.
- **`invisible`**: emits zero beacons and ignores discovery probes (outbound sends still permitted).

### 7.2 6-Digit PIN SPAKE2 Pairing Bound to TLS 1.3 Certificates (`ztransfer-core/src/pake.rs`)
- Initiator displays a cryptographically random 6-digit PIN (`XXX XXX`, 120 s TTL, max 5 wrong attempts before permanent lockout) and sends `POST /api/v1/pair/start` over TLS 1.3.
- Responder prompts the user to enter the 6-digit PIN and runs `SPAKE2<Ed25519Group>`, computing key-confirmation MACs bound to `(session_id, initiator_cert_fp, responder_cert_fp, msg_a, msg_b)`.
- Initiator verifies `confirm_b` against the **exact TLS server certificate observed on the socket** (`POST /api/v1/pair/{id}/poll` -> `POST /api/v1/pair/{id}/finish`), defeating both offline dictionary attacks and active MITM certificate substitution.
- Upon confirmation, either peer may mark the other as **Long-Term Trusted** (skipping 6-digit PIN on future transfers) and optionally enable per-device **Auto-Accept** (still enforcing path safety, disk space checks, and non-overwriting rename).

### 7.3 Folder Trees, Empty Directories & Three-Tier Adaptive Zstd Compression (`ztransfer-core/src/compression.rs`)
- `POST /api/v1/batches/propose`: negotiates top-level folder conflict rename (`Folder` -> `Folder (1)`), validates capacity, and recreates all `empty_dirs` verbatim.
- `PUT /api/v1/batches/{batch_id}/bundles/{bundle_index}`: streams Tier-3 `SmallFileBundle` (`ZTFB\x01`) batches of continuous `< 1 MiB` files (up to 8 MiB raw / 500 files per bundle) with per-file SHA-256 verification and SQLite batch commit.
- Chunk headers `X-ZTransfer-Compression: none | zstd` and `X-ZTransfer-Raw-Length`:
  - Tier 1 fast-skips known pre-compressed extensions (`.mp4/.jpg/.zip/.zst/...`).
  - Tier 2 probes chunk 0 with **Zstd level 1** and enables compression ONLY when `ratio <= 0.85` AND `compress_speed >= 2x observed_wifi_speed`, auto-downgrading to `none` if compression would ever increase total transfer time.
  - `X-ZTransfer-Chunk-Sha256` ALWAYS hashes the uncompressed raw chunk bytes so crash-safe resume is compression-invariant.

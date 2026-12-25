// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Router-less Direct-Link rendezvous over BLE GATT + temporary Wi-Fi Direct / P2P AP.
//!
//! Architecture (Role-Swap + Reverse-GATT Beacon Wakeup):
//! 1. Discovery over BLE strictly obeys 3-tier visibility (`Everyone`, `TrustedOnly`, `Invisible`).
//! 2. Temporary AP credentials (`ssid`, `passphrase`, `host_ip`, `https_port`) are NEVER broadcast
//!    in plaintext. They are always authenticated & encrypted with AES-256-GCM (HKDF-SHA256):
//!    - **Trusted peer**: uses the existing paired `session_secret` (zero PIN).
//!    - **New peer**: runs 6-digit PIN SPAKE2 over BLE GATT (2-min TTL, 5-attempt lockout),
//!      binds both devices' TLS cert fingerprints, and seals the temporary AP credentials under
//!      the SPAKE2-derived key.
//! 3. For Windows <-> HarmonyOS links, HarmonyOS acts as the DHCP-backed Wi-Fi P2P Group Owner
//!    (`192.168.49.1`): when HarmonyOS initiates it hosts directly (`InitiatorHosts`); when
//!    Windows initiates it requests Role-Swap (`ReceiverHosts`) via the beacon wakeup flag so
//!    HarmonyOS reverse-connects over BLE GATT and hosts the temporary P2P AP.
//! 4. Once Windows joins HarmonyOS's temporary P2P AP, data transfer runs over mTLS 1.3
//!    (Windows outbound `Upload` for Win->HarmonyOS, Windows outbound `Pull` for HarmonyOS->Win).

use crate::crypto::now_unix_secs;
use crate::discovery::{compute_trusted_tag, VisibilityMode, TRUSTED_TAG_SLOT_SECS};
use crate::error::{CoreError, Result};
use crate::pake::{
    compute_confirmation_mac, derive_pake_session_secret, format_pin, generate_6_digit_pin,
    validate_pin, InitiatorPakeSession, PairSessionState, PendingPairingView, TransferPreview,
    PAIRING_MAX_ATTEMPTS, PAIRING_PIN_TTL_SECS, PAKE_ID_INITIATOR, PAKE_ID_RESPONDER,
};
use crate::store::{PairedPeer, StateStore};
use rand::RngCore;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hkdf::{Salt, HKDF_SHA256};
use serde::{Deserialize, Serialize};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::collections::HashMap;
use std::sync::Mutex;
use subtle::ConstantTimeEq;
use uuid::Uuid;

const DIRECT_AP_AEAD_INFO: &[u8] = b"ztransfer-direct-ap-aead-v1";
const TEMP_AP_TTL_SECS: i64 = 180;

/// Bluetooth SIG custom Manufacturer Company ID (`0x5A54` = "ZT") used for
/// zero-connect compact BLE discovery beacons that fit inside 31-byte legacy ADV packets.
pub const ZTRANSFER_BLE_MFR_COMPANY_ID: u16 = 0x5A54;
const BLE_MFR_MAGIC: [u8; 2] = [0x5A, 0x54];
const BLE_MFR_VERSION: u8 = 0x02;
const BLE_MFR_HEADER_LEN: usize = 10;
const BLE_MFR_MAX_PAYLOAD_LEN: usize = 12;

/// Device capabilities & visibility-filtered metadata read from `ZTRANSFER_BLE_INFO_CHAR_UUID`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleDeviceInfo {
    pub v: u8,
    pub ephemeral_id: String,
    pub mode: VisibilityMode,
    /// Present ONLY when `mode == VisibilityMode::Everyone`.
    pub nickname: Option<String>,
    pub can_host_ap: bool,
    pub can_join_ap: bool,
    pub https_port: u16,
    #[serde(default)]
    pub trust_tags: Vec<String>,
}

/// Evaluated nearby BLE peer ready to show in UI (when not on the same LAN).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BleDiscoveredPeer {
    pub id: String,
    pub ble_address: String,
    pub nickname: String,
    pub rssi_dbm: i16,
    pub trusted: bool,
    pub trusted_fingerprint: Option<String>,
    pub can_host_ap: bool,
    pub can_join_ap: bool,
    #[serde(default)]
    pub has_pending_offer: bool,
    pub https_port: u16,
    pub last_seen_unix: i64,
}

/// Which side hosts the temporary Wi-Fi Direct / P2P hotspot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectApRole {
    /// Initiator creates the temporary hotspot and Receiver joins it (default).
    InitiatorHosts,
    /// Fallback when Initiator cannot host an AP: Receiver creates the temporary hotspot.
    ReceiverHosts,
}

/// Temporary hotspot credentials sealed inside AES-256-GCM before transmission over BLE GATT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectApCredentials {
    pub role: DirectApRole,
    pub ssid: String,
    pub passphrase: String,
    /// Local IPv4 of the mTLS server inside the temporary hotspot subnet.
    /// (e.g. `192.168.49.1` on HarmonyOS P2P GO, `192.168.137.1` on Windows Legacy AP)
    pub host_ip: String,
    pub https_port: u16,
    /// 64-hex TLS certificate fingerprint of the credential sender for immediate mTLS pinning.
    pub sender_fingerprint: String,
    pub expires_at_unix: i64,
}

/// AES-256-GCM ciphertext container serialized over BLE GATT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedCredentialsBox {
    pub nonce_hex: String,
    pub ciphertext_hex: String,
}

/// Authenticated control packet exchanged over `ZTRANSFER_BLE_PAIRING_CHAR_UUID`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DirectLinkPacket {
    /// Trusted peer initiates direct link without PIN.
    TrustedDirectOffer {
        session_id: String,
        sender_trust_tag: String,
        role_swap_requested: bool,
        encrypted_creds: Option<EncryptedCredentialsBox>,
    },
    /// Trusted receiver acknowledges (and attaches its own AP creds if role-swap was requested).
    TrustedDirectReply {
        session_id: String,
        accepted: bool,
        role_swap_creds: Option<EncryptedCredentialsBox>,
        error: Option<String>,
    },
    /// Untrusted peer starts 6-digit PIN SPAKE2 handshake over BLE.
    PinDirectStart {
        session_id: String,
        initiator_nickname: String,
        initiator_fingerprint: String,
        pake_msg_a_hex: String,
        preview: TransferPreview,
        initiator_can_host_ap: bool,
    },
    /// Receiver submits SPAKE2 response after user enters the 6-digit PIN.
    PinDirectRespond {
        session_id: String,
        receiver_nickname: String,
        receiver_fingerprint: String,
        pake_msg_b_hex: String,
        confirm_b_hex: String,
        trust_long_term: bool,
        role_swap_creds: Option<EncryptedCredentialsBox>,
    },
    /// Initiator verifies receiver's PIN proof and delivers encrypted temporary AP credentials.
    PinDirectCommit {
        session_id: String,
        confirm_a_hex: String,
        trust_long_term: bool,
        encrypted_creds: Option<EncryptedCredentialsBox>,
    },
    /// Explicit error or retry rejection returned over BLE GATT.
    Reject {
        session_id: String,
        reason: String,
        /// Fresh SPAKE2 round-1 message if retries remain, so ephemeral scalar is never reused.
        #[serde(default)]
        retry_pake_msg_a_hex: Option<String>,
    },
}

/// Outcome emitted by `DirectLinkCoordinator` for platform BLE/Wi-Fi drivers to execute.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DirectLinkAction {
    /// Reply with `packet` over BLE GATT and wait for next step.
    SendPacket { packet: DirectLinkPacket },
    /// Pending user 6-digit PIN input on Receiver UI.
    AwaitUserPin {
        pending: PendingPairingView,
        initiator_can_host_ap: bool,
    },
    /// Join peer's temporary Wi-Fi Direct AP, then connect to `creds.host_ip:creds.https_port`.
    JoinPeerAp {
        session_id: String,
        peer_fingerprint: String,
        peer_nickname: String,
        creds: DirectApCredentials,
        reply_packet: Option<DirectLinkPacket>,
    },
    /// Role-swap: Receiver must start its own temporary AP and then call `build_trusted_role_swap_reply`.
    HostTemporaryApForPeer {
        session_id: String,
        peer_fingerprint: String,
        peer_nickname: String,
    },
    /// Initiator (or role-swapped Receiver) is hosting its temporary AP; send `reply_packet` and await peer.
    WaitOnHostedAp {
        session_id: String,
        peer_fingerprint: String,
        peer_nickname: String,
        reply_packet: DirectLinkPacket,
    },
    /// Handshake rejected or failed.
    Failed { session_id: String, reason: String },
}

/// Generate a valid Wi-Fi Direct temporary SSID (`DIRECT-ZT-XXXX`) and strong 16-char WPA2 passphrase.
pub fn generate_temp_ap_identity() -> (String, String) {
    const SSID_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    const PASS_ALPHABET: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";

    let mut rand_bytes = [0u8; 20];
    rand::thread_rng().fill_bytes(&mut rand_bytes);

    let mut suffix = String::with_capacity(4);
    for &b in &rand_bytes[..4] {
        suffix.push(SSID_ALPHABET[(b as usize) % SSID_ALPHABET.len()] as char);
    }
    let ssid = format!("DIRECT-ZT-{suffix}");

    let mut passphrase = String::with_capacity(16);
    for &b in &rand_bytes[4..20] {
        passphrase.push(PASS_ALPHABET[(b as usize) % PASS_ALPHABET.len()] as char);
    }
    (ssid, passphrase)
}

fn derive_aead_key(shared_secret: &[u8; 32], session_id: &str) -> Result<LessSafeKey> {
    let salt = Salt::new(HKDF_SHA256, session_id.as_bytes());
    let prk = salt.extract(shared_secret);
    let info = [DIRECT_AP_AEAD_INFO];
    let okm = prk
        .expand(&info, &AES_256_GCM)
        .map_err(|_| CoreError::Crypto("HKDF expand failed for direct AP key".into()))?;
    let mut key_bytes = [0u8; 32];
    okm.fill(&mut key_bytes)
        .map_err(|_| CoreError::Crypto("HKDF fill failed for direct AP key".into()))?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| CoreError::Crypto("AES-256-GCM key init failed".into()))?;
    Ok(LessSafeKey::new(unbound))
}

/// Encrypt temporary AP credentials using AES-256-GCM bound to `session_id`.
pub fn seal_credentials(
    shared_secret: &[u8; 32],
    session_id: &str,
    creds: &DirectApCredentials,
) -> Result<EncryptedCredentialsBox> {
    let key = derive_aead_key(shared_secret, session_id)?;
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut buf = serde_json::to_vec(creds)?;
    key.seal_in_place_append_tag(nonce, Aad::from(session_id.as_bytes()), &mut buf)
        .map_err(|_| CoreError::Crypto("AES-256-GCM seal failed".into()))?;

    Ok(EncryptedCredentialsBox {
        nonce_hex: hex::encode(nonce_bytes),
        ciphertext_hex: hex::encode(buf),
    })
}

/// Decrypt and authenticate temporary AP credentials using AES-256-GCM bound to `session_id`.
pub fn open_credentials(
    shared_secret: &[u8; 32],
    session_id: &str,
    boxed: &EncryptedCredentialsBox,
) -> Result<DirectApCredentials> {
    let key = derive_aead_key(shared_secret, session_id)?;
    let nonce_vec = hex::decode(&boxed.nonce_hex)
        .map_err(|e| CoreError::Crypto(format!("invalid AEAD nonce hex: {e}")))?;
    if nonce_vec.len() != 12 {
        return Err(CoreError::Crypto("invalid AEAD nonce length".into()));
    }
    let mut nonce_arr = [0u8; 12];
    nonce_arr.copy_from_slice(&nonce_vec);
    let nonce = Nonce::assume_unique_for_key(nonce_arr);

    let mut ciphertext = hex::decode(&boxed.ciphertext_hex)
        .map_err(|e| CoreError::Crypto(format!("invalid AEAD ciphertext hex: {e}")))?;
    let plain = key
        .open_in_place(nonce, Aad::from(session_id.as_bytes()), &mut ciphertext)
        .map_err(|_| {
            CoreError::AuthInvalidOrExpired(
                "direct AP credentials decryption failed (wrong key or tampered)".into(),
            )
        })?;
    let creds: DirectApCredentials = serde_json::from_slice(plain)?;
    if now_unix_secs() > creds.expires_at_unix {
        return Err(CoreError::AuthInvalidOrExpired(
            "temporary direct AP credentials expired".into(),
        ));
    }
    Ok(creds)
}

/// Build local `BleDeviceInfo` obeying 3-tier visibility.
#[allow(clippy::too_many_arguments)]
pub fn build_ble_device_info(
    mode: VisibilityMode,
    ephemeral_id: &str,
    nickname: &str,
    can_host_ap: bool,
    can_join_ap: bool,
    https_port: u16,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<BleDeviceInfo> {
    if mode == VisibilityMode::Invisible {
        return None;
    }
    let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
    let trust_tags: Vec<String> = trusted_peers
        .iter()
        .filter(|p| p.trusted)
        .map(|p| compute_trusted_tag(&p.session_secret, slot))
        .collect();
    match mode {
        VisibilityMode::Everyone => Some(BleDeviceInfo {
            v: 2,
            ephemeral_id: ephemeral_id.to_string(),
            mode,
            nickname: Some(nickname.to_string()),
            can_host_ap,
            can_join_ap,
            https_port,
            trust_tags,
        }),
        VisibilityMode::TrustedOnly => {
            if trust_tags.is_empty() {
                return None;
            }
            Some(BleDeviceInfo {
                v: 2,
                ephemeral_id: ephemeral_id.to_string(),
                mode,
                nickname: None,
                can_host_ap,
                can_join_ap,
                https_port,
                trust_tags,
            })
        }
        VisibilityMode::Invisible => None,
    }
}

/// Evaluate a scanned BLE peer's `BleDeviceInfo` against local visibility & trusted peers.
pub fn evaluate_ble_peer(
    info: &BleDeviceInfo,
    ble_address: &str,
    rssi_dbm: i16,
    local_ephemeral_id: &str,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<BleDiscoveredPeer> {
    if info.v != 2 || info.ephemeral_id == local_ephemeral_id {
        return None;
    }
    let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
    let mut matched_peer: Option<&PairedPeer> = None;
    'outer: for peer in trusted_peers.iter().filter(|p| p.trusted) {
        for delta in [-1i64, 0, 1] {
            let expected = compute_trusted_tag(&peer.session_secret, slot + delta);
            if info.trust_tags.iter().any(|t| t == &expected) {
                matched_peer = Some(peer);
                break 'outer;
            }
        }
    }
    match (info.mode, matched_peer) {
        (_, Some(peer)) => Some(BleDiscoveredPeer {
            id: format!("ble-trusted:{}", &peer.peer_fingerprint[..16]),
            ble_address: ble_address.to_string(),
            nickname: peer.display_name.clone(),
            rssi_dbm,
            trusted: true,
            trusted_fingerprint: Some(peer.peer_fingerprint.clone()),
            can_host_ap: info.can_host_ap,
            can_join_ap: info.can_join_ap,
            has_pending_offer: false,
            https_port: info.https_port,
            last_seen_unix: now_unix,
        }),
        (VisibilityMode::Everyone, None) => Some(BleDiscoveredPeer {
            id: format!("ble-ephem:{}", info.ephemeral_id),
            ble_address: ble_address.to_string(),
            nickname: info
                .nickname
                .clone()
                .unwrap_or_else(|| "附近蓝牙设备".to_string()),
            rssi_dbm,
            trusted: false,
            trusted_fingerprint: None,
            can_host_ap: info.can_host_ap,
            can_join_ap: info.can_join_ap,
            has_pending_offer: false,
            https_port: info.https_port,
            last_seen_unix: now_unix,
        }),
        (VisibilityMode::TrustedOnly, None) | (VisibilityMode::Invisible, None) => None,
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &[u8] {
    if s.len() <= max_bytes {
        return s.as_bytes();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s.as_bytes()[..end]
}

/// Encode a compact 10..=22 byte BLE ManufacturerData beacon (for Company ID `0x5A54`)
/// that fits cleanly inside a standard 31-byte legacy BLE advertising packet (zero GATT
/// connection required for discovery!).
///
/// Layout:
/// - `[0..2]`: magic `0x5A, 0x54` ("ZT")
/// - `[2]`: version `0x02`
/// - `[3]`: flags (`bits 0..2`: 0=Everyone, 1=TrustedOnly; `bit 2`: can_host_ap; `bit 3`: can_join_ap)
/// - `[4..8]`: first 4 bytes of ephemeral_id
/// - `[8..10]`: https_port (big-endian u16)
/// - `[10..22]`:
///   - `Everyone`: UTF-8 nickname truncated cleanly to `<= 12` bytes
///   - `TrustedOnly`: exact 12-byte rotating anonymous HMAC trust tag
#[allow(clippy::too_many_arguments)]
pub fn encode_ble_mfr_beacon(
    mode: VisibilityMode,
    ephemeral_id: &str,
    nickname: &str,
    can_host_ap: bool,
    can_join_ap: bool,
    https_port: u16,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<Vec<u8>> {
    encode_ble_mfr_beacon_with_wakeup(
        mode,
        ephemeral_id,
        nickname,
        can_host_ap,
        can_join_ap,
        false,
        https_port,
        trusted_peers,
        now_unix,
    )
}

/// Same compact 10..=22 byte BLE beacon with `bit 4 (0x10)` signaling `has_pending_offer`
/// so a mobile peer (e.g. HarmonyOS) immediately reverse-connects its BLE GATT client to
/// pull the desktop's pending send offer without desktop ever needing `FromBluetoothAddress`.
#[allow(clippy::too_many_arguments)]
pub fn encode_ble_mfr_beacon_with_wakeup(
    mode: VisibilityMode,
    ephemeral_id: &str,
    nickname: &str,
    can_host_ap: bool,
    can_join_ap: bool,
    has_pending_offer: bool,
    https_port: u16,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<Vec<u8>> {
    if mode == VisibilityMode::Invisible && !has_pending_offer {
        return None;
    }
    let effective_mode = if mode == VisibilityMode::Invisible {
        VisibilityMode::Everyone
    } else {
        mode
    };
    let ephem_raw = hex::decode(ephemeral_id).unwrap_or_default();
    let mut ephem4 = [0u8; 4];
    for (i, b) in ephem_raw.iter().take(4).enumerate() {
        ephem4[i] = *b;
    }

    let mut flags: u8 = match effective_mode {
        VisibilityMode::Everyone => 0x00,
        VisibilityMode::TrustedOnly => 0x01,
        VisibilityMode::Invisible => return None,
    };
    if can_host_ap {
        flags |= 0x04;
    }
    if can_join_ap {
        flags |= 0x08;
    }
    if has_pending_offer {
        flags |= 0x10;
    }

    let mut out = Vec::with_capacity(BLE_MFR_HEADER_LEN + BLE_MFR_MAX_PAYLOAD_LEN);
    out.extend_from_slice(&BLE_MFR_MAGIC);
    out.push(BLE_MFR_VERSION);
    out.push(flags);
    out.extend_from_slice(&ephem4);
    out.extend_from_slice(&https_port.to_be_bytes());

    match effective_mode {
        VisibilityMode::Everyone => {
            let trimmed = nickname.trim();
            let slice = truncate_utf8_bytes(trimmed, BLE_MFR_MAX_PAYLOAD_LEN);
            out.extend_from_slice(slice);
        }
        VisibilityMode::TrustedOnly => {
            let trusted: Vec<&PairedPeer> = trusted_peers.iter().filter(|p| p.trusted).collect();
            if trusted.is_empty() {
                return None;
            }
            let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
            // Rotate across multiple trusted peers every 4 seconds so all trusted peers can see us.
            let idx = ((now_unix.max(0) as usize) / 4) % trusted.len();
            let tag_hex = compute_trusted_tag(&trusted[idx].session_secret, slot);
            if let Ok(tag_bytes) = hex::decode(&tag_hex) {
                out.extend_from_slice(&tag_bytes[..tag_bytes.len().min(BLE_MFR_MAX_PAYLOAD_LEN)]);
            }
        }
        VisibilityMode::Invisible => return None,
    }

    Some(out)
}

/// Decode a raw ManufacturerData payload received under Company ID `0x5A54` and evaluate
/// visibility/trust without needing any GATT connection.
pub fn decode_ble_mfr_beacon(
    mfr_bytes: &[u8],
    ble_address: &str,
    rssi_dbm: i16,
    local_ephemeral_id: &str,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<BleDiscoveredPeer> {
    if mfr_bytes.len() < BLE_MFR_HEADER_LEN || mfr_bytes[0..2] != BLE_MFR_MAGIC {
        return None;
    }
    if mfr_bytes[2] != BLE_MFR_VERSION {
        return None;
    }
    let flags = mfr_bytes[3];
    let mode = match flags & 0x03 {
        0x00 => VisibilityMode::Everyone,
        0x01 => VisibilityMode::TrustedOnly,
        _ => return None,
    };
    let can_host_ap = (flags & 0x04) != 0;
    let can_join_ap = (flags & 0x08) != 0;
    let has_pending_offer = (flags & 0x10) != 0;
    let ephem4_hex = hex::encode(&mfr_bytes[4..8]);
    if local_ephemeral_id.starts_with(&ephem4_hex) {
        return None;
    }
    let https_port = u16::from_be_bytes([mfr_bytes[8], mfr_bytes[9]]);
    let tail = &mfr_bytes[BLE_MFR_HEADER_LEN..];

    match mode {
        VisibilityMode::Everyone => {
            let nick = String::from_utf8_lossy(tail).trim().to_string();
            let display = if nick.is_empty() {
                "附近 ZTransfer 设备".to_string()
            } else {
                nick
            };
            Some(BleDiscoveredPeer {
                id: format!("ble-mfr:{ephem4_hex}"),
                ble_address: ble_address.to_string(),
                nickname: display,
                rssi_dbm,
                trusted: false,
                trusted_fingerprint: None,
                can_host_ap,
                can_join_ap,
                has_pending_offer,
                https_port,
                last_seen_unix: now_unix,
            })
        }
        VisibilityMode::TrustedOnly => {
            if tail.len() != BLE_MFR_MAX_PAYLOAD_LEN {
                return None;
            }
            let tag_hex = hex::encode(tail);
            let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
            let matched = trusted_peers.iter().filter(|p| p.trusted).find(|peer| {
                [-1i64, 0, 1]
                    .iter()
                    .any(|d| compute_trusted_tag(&peer.session_secret, slot + d) == tag_hex)
            })?;
            Some(BleDiscoveredPeer {
                id: format!("ble-trusted:{}", &matched.peer_fingerprint[..16]),
                ble_address: ble_address.to_string(),
                nickname: matched.display_name.clone(),
                rssi_dbm,
                trusted: true,
                trusted_fingerprint: Some(matched.peer_fingerprint.clone()),
                can_host_ap,
                can_join_ap,
                has_pending_offer,
                https_port,
                last_seen_unix: now_unix,
            })
        }
        VisibilityMode::Invisible => None,
    }
}

struct OutboundBlePinSession {
    pake: Option<InitiatorPakeSession>,
    pin: String,
    local_fingerprint: String,
    trust_long_term: bool,
    hosted_creds: Option<DirectApCredentials>,
    expires_at_unix: i64,
    attempts_remaining: u32,
}

struct InboundBlePinSession {
    session_id: String,
    initiator_nickname: String,
    initiator_fingerprint: String,
    pake_msg_a: Vec<u8>,
    preview: TransferPreview,
    initiator_can_host_ap: bool,
    expires_at_unix: i64,
    attempts_remaining: u32,
    derived_session_secret: Option<[u8; 32]>,
    expected_confirm_a: Option<[u8; 32]>,
    trust_long_term: bool,
}

struct PendingRoleSwapSession {
    peer_fingerprint: String,
    session_secret: [u8; 32],
}

/// Stateful BLE Direct-Link coordinator shared by Windows and HarmonyOS.
pub struct DirectLinkCoordinator {
    store: StateStore,
    outbound_pin: Mutex<HashMap<String, OutboundBlePinSession>>,
    inbound_pin: Mutex<HashMap<String, InboundBlePinSession>>,
    pending_role_swap: Mutex<HashMap<String, PendingRoleSwapSession>>,
    ble_peers: Mutex<HashMap<String, BleDiscoveredPeer>>,
}

impl DirectLinkCoordinator {
    pub fn new(store: StateStore) -> Self {
        Self {
            store,
            outbound_pin: Mutex::new(HashMap::new()),
            inbound_pin: Mutex::new(HashMap::new()),
            pending_role_swap: Mutex::new(HashMap::new()),
            ble_peers: Mutex::new(HashMap::new()),
        }
    }

    pub fn upsert_ble_peer(&self, peer: BleDiscoveredPeer) {
        self.ble_peers.lock().unwrap().insert(peer.id.clone(), peer);
    }

    pub fn list_ble_peers(&self) -> Vec<BleDiscoveredPeer> {
        let now = now_unix_secs();
        let mut map = self.ble_peers.lock().unwrap();
        map.retain(|_, p| now - p.last_seen_unix <= 25);
        let mut out: Vec<BleDiscoveredPeer> = map.values().cloned().collect();
        out.sort_by(|a, b| {
            b.trusted
                .cmp(&a.trusted)
                .then_with(|| b.rssi_dbm.cmp(&a.rssi_dbm))
        });
        out
    }

    pub fn list_pending_ble_pairings(&self) -> Vec<PendingPairingView> {
        let now = now_unix_secs();
        let mut map = self.inbound_pin.lock().unwrap();
        map.retain(|_, s| now <= s.expires_at_unix);
        map.values()
            .filter(|s| s.derived_session_secret.is_none())
            .map(|s| PendingPairingView {
                session_id: s.session_id.clone(),
                initiator_nickname: s.initiator_nickname.clone(),
                initiator_fingerprint_short: s.initiator_fingerprint.chars().take(12).collect(),
                preview: s.preview.clone(),
                expires_at_unix: s.expires_at_unix,
                attempts_remaining: s.attempts_remaining,
                state: PairSessionState::PendingUserPin,
            })
            .collect()
    }

    /// Returns whether an incoming BLE pairing session requires the Receiver to host the AP (role-swap).
    pub fn inbound_session_needs_role_swap(&self, session_id: &str) -> bool {
        self.inbound_pin
            .lock()
            .unwrap()
            .get(session_id)
            .map(|s| !s.initiator_can_host_ap)
            .unwrap_or(false)
    }

    /// Reject and remove an incoming BLE pairing session immediately.
    pub fn reject_inbound_ble_pairing(&self, session_id: &str) -> bool {
        self.inbound_pin
            .lock()
            .unwrap()
            .remove(session_id)
            .is_some()
    }

    /// Cancel and remove an outbound BLE pairing session immediately.
    pub fn cancel_outbound_ble_pairing(&self, session_id: &str) -> bool {
        self.outbound_pin
            .lock()
            .unwrap()
            .remove(session_id)
            .is_some()
    }

    /// Initiator creates an encrypted BLE direct-link offer for a long-term trusted peer (zero PIN).
    pub fn create_trusted_offer(
        &self,
        trusted_peer_fp: &str,
        hosted_creds: Option<DirectApCredentials>,
    ) -> Result<DirectLinkPacket> {
        let peer = self
            .store
            .get_paired_peer(trusted_peer_fp)?
            .filter(|p| p.trusted)
            .ok_or_else(|| {
                CoreError::AuthInvalidOrExpired("peer is not long-term trusted".into())
            })?;
        let session_id = format!("ble-{}", Uuid::new_v4());
        let slot = now_unix_secs() / TRUSTED_TAG_SLOT_SECS;
        let sender_trust_tag = compute_trusted_tag(&peer.session_secret, slot);

        self.pending_role_swap.lock().unwrap().insert(
            session_id.clone(),
            PendingRoleSwapSession {
                peer_fingerprint: peer.peer_fingerprint.clone(),
                session_secret: peer.session_secret,
            },
        );

        let (role_swap_requested, encrypted_creds) = match hosted_creds {
            Some(creds) => (
                false,
                Some(seal_credentials(&peer.session_secret, &session_id, &creds)?),
            ),
            None => (true, None),
        };

        Ok(DirectLinkPacket::TrustedDirectOffer {
            session_id,
            sender_trust_tag,
            role_swap_requested,
            encrypted_creds,
        })
    }

    /// Initiator starts a 6-digit PIN SPAKE2 BLE direct-link session for a new device.
    /// Returns `(session_id, formatted_pin_display, packet_to_write_over_ble)`.
    pub fn start_pin_offer(
        &self,
        local_nickname: &str,
        local_fingerprint: &str,
        preview: TransferPreview,
        hosted_creds: Option<DirectApCredentials>,
        trust_long_term: bool,
        custom_pin: Option<String>,
    ) -> Result<(String, String, DirectLinkPacket)> {
        let pin = match custom_pin {
            Some(p) => validate_pin(&p)?,
            None => generate_6_digit_pin(),
        };
        let pin_display = format_pin(&pin);
        let session_id = format!("ble-{}", Uuid::new_v4());
        let pake = InitiatorPakeSession::start(
            session_id.clone(),
            local_fingerprint.to_string(),
            Some(pin.clone()),
        )?;
        let pake_msg_a_hex = pake.msg_a_hex();
        let can_host = hosted_creds.is_some();

        self.outbound_pin.lock().unwrap().insert(
            session_id.clone(),
            OutboundBlePinSession {
                pake: Some(pake),
                pin,
                local_fingerprint: local_fingerprint.to_string(),
                trust_long_term,
                hosted_creds,
                expires_at_unix: now_unix_secs() + PAIRING_PIN_TTL_SECS,
                attempts_remaining: PAIRING_MAX_ATTEMPTS,
            },
        );

        let pkt = DirectLinkPacket::PinDirectStart {
            session_id: session_id.clone(),
            initiator_nickname: local_nickname.to_string(),
            initiator_fingerprint: local_fingerprint.to_string(),
            pake_msg_a_hex,
            preview,
            initiator_can_host_ap: can_host,
        };
        Ok((session_id, pin_display, pkt))
    }

    /// Receiver submits the 6-digit PIN typed by the user for an incoming BLE pairing session.
    /// If the initiator requested role-swap (`!initiator_can_host_ap`), pass Receiver's hosted AP `role_swap_creds`.
    pub fn submit_receiver_ble_pin(
        &self,
        session_id: &str,
        pin_input: &str,
        local_nickname: &str,
        local_fingerprint: &str,
        trust_long_term: bool,
        role_swap_creds: Option<DirectApCredentials>,
    ) -> Result<DirectLinkPacket> {
        let pin = validate_pin(pin_input)?;
        let mut map = self.inbound_pin.lock().unwrap();
        let sess = map.get_mut(session_id).ok_or_else(|| {
            CoreError::AuthInvalidOrExpired("BLE pairing session not found".into())
        })?;
        if now_unix_secs() > sess.expires_at_unix {
            return Err(CoreError::AuthInvalidOrExpired("6 位配对码已过期".into()));
        }
        if sess.attempts_remaining == 0 {
            return Err(CoreError::AuthInvalidOrExpired(
                "配对码错误次数过多，已作废".into(),
            ));
        }

        let (state_b, msg_b) = Spake2::<Ed25519Group>::start_b(
            &Password::new(pin.as_bytes()),
            &Identity::new(PAKE_ID_INITIATOR),
            &Identity::new(PAKE_ID_RESPONDER),
        );
        let shared_key = state_b.finish(&sess.pake_msg_a).map_err(|e| {
            CoreError::AuthInvalidOrExpired(format!("BLE SPAKE2 finish failed: {e}"))
        })?;

        let confirm_b = compute_confirmation_mac(
            b"ztransfer-pake-confirm-b-v2",
            &shared_key,
            session_id,
            &sess.initiator_fingerprint,
            local_fingerprint,
            &sess.pake_msg_a,
            &msg_b,
        );
        let confirm_a = compute_confirmation_mac(
            b"ztransfer-pake-confirm-a-v2",
            &shared_key,
            session_id,
            &sess.initiator_fingerprint,
            local_fingerprint,
            &sess.pake_msg_a,
            &msg_b,
        );
        let session_secret = derive_pake_session_secret(
            &shared_key,
            session_id,
            &sess.initiator_fingerprint,
            local_fingerprint,
        );

        let encrypted_swap = match role_swap_creds {
            Some(creds) => Some(seal_credentials(&session_secret, session_id, &creds)?),
            None => None,
        };

        sess.derived_session_secret = Some(session_secret);
        sess.expected_confirm_a = Some(confirm_a);
        sess.trust_long_term = trust_long_term;

        Ok(DirectLinkPacket::PinDirectRespond {
            session_id: session_id.to_string(),
            receiver_nickname: local_nickname.to_string(),
            receiver_fingerprint: local_fingerprint.to_string(),
            pake_msg_b_hex: hex::encode(msg_b),
            confirm_b_hex: hex::encode(confirm_b),
            trust_long_term,
            role_swap_creds: encrypted_swap,
        })
    }

    /// Complete a role-swap where Receiver created a temporary AP after receiving a `HostTemporaryApForPeer` action.
    pub fn build_trusted_role_swap_reply(
        &self,
        session_id: &str,
        hosted_creds: DirectApCredentials,
    ) -> Result<DirectLinkPacket> {
        let swap = self
            .pending_role_swap
            .lock()
            .unwrap()
            .remove(session_id)
            .ok_or_else(|| CoreError::AuthInvalidOrExpired("role-swap session not found".into()))?;
        let encrypted = seal_credentials(&swap.session_secret, session_id, &hosted_creds)?;
        Ok(DirectLinkPacket::TrustedDirectReply {
            session_id: session_id.to_string(),
            accepted: true,
            role_swap_creds: Some(encrypted),
            error: None,
        })
    }

    /// Handle ANY incoming `DirectLinkPacket` received over BLE GATT on either Initiator or Receiver.
    pub fn handle_incoming_packet(&self, packet: DirectLinkPacket) -> Result<DirectLinkAction> {
        match packet {
            DirectLinkPacket::TrustedDirectOffer {
                session_id,
                sender_trust_tag,
                role_swap_requested,
                encrypted_creds,
            } => {
                let now = now_unix_secs();
                let slot = now / TRUSTED_TAG_SLOT_SECS;
                let peers = self.store.list_paired_peers()?;
                let matched = peers.into_iter().filter(|p| p.trusted).find(|peer| {
                    [-1i64, 0, 1].iter().any(|d| {
                        compute_trusted_tag(&peer.session_secret, slot + d) == sender_trust_tag
                    })
                });
                let Some(peer) = matched else {
                    return Ok(DirectLinkAction::SendPacket {
                        packet: DirectLinkPacket::TrustedDirectReply {
                            session_id,
                            accepted: false,
                            role_swap_creds: None,
                            error: Some("未识别的信任设备标签".into()),
                        },
                    });
                };
                if role_swap_requested {
                    self.pending_role_swap.lock().unwrap().insert(
                        session_id.clone(),
                        PendingRoleSwapSession {
                            peer_fingerprint: peer.peer_fingerprint.clone(),
                            session_secret: peer.session_secret,
                        },
                    );
                    return Ok(DirectLinkAction::HostTemporaryApForPeer {
                        session_id,
                        peer_fingerprint: peer.peer_fingerprint,
                        peer_nickname: peer.display_name,
                    });
                }
                let Some(boxed) = encrypted_creds else {
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: "缺少加密热点凭据".into(),
                    });
                };
                let creds = open_credentials(&peer.session_secret, &session_id, &boxed)?;
                Ok(DirectLinkAction::JoinPeerAp {
                    session_id: session_id.clone(),
                    peer_fingerprint: peer.peer_fingerprint,
                    peer_nickname: peer.display_name,
                    creds,
                    reply_packet: Some(DirectLinkPacket::TrustedDirectReply {
                        session_id,
                        accepted: true,
                        role_swap_creds: None,
                        error: None,
                    }),
                })
            }

            DirectLinkPacket::TrustedDirectReply {
                session_id,
                accepted,
                role_swap_creds,
                error,
            } => {
                if !accepted {
                    self.pending_role_swap.lock().unwrap().remove(&session_id);
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: error.unwrap_or_else(|| "对端拒绝了直连请求".into()),
                    });
                }
                if let Some(boxed) = role_swap_creds {
                    let swap = self
                        .pending_role_swap
                        .lock()
                        .unwrap()
                        .remove(&session_id)
                        .ok_or_else(|| {
                            CoreError::AuthInvalidOrExpired("unexpected role-swap reply".into())
                        })?;
                    let creds = open_credentials(&swap.session_secret, &session_id, &boxed)?;
                    let nick = self
                        .store
                        .get_paired_peer(&swap.peer_fingerprint)?
                        .map(|p| p.display_name)
                        .unwrap_or_else(|| "已信任设备".into());
                    return Ok(DirectLinkAction::JoinPeerAp {
                        session_id,
                        peer_fingerprint: swap.peer_fingerprint,
                        peer_nickname: nick,
                        creds,
                        reply_packet: None,
                    });
                }
                let tracked = self.pending_role_swap.lock().unwrap().remove(&session_id);
                let (peer_fp, peer_nick) = match tracked {
                    Some(info) => {
                        let nick = self
                            .store
                            .get_paired_peer(&info.peer_fingerprint)?
                            .map(|p| p.display_name)
                            .unwrap_or_else(|| "已信任设备".into());
                        (info.peer_fingerprint, nick)
                    }
                    None => (String::new(), "已信任设备".into()),
                };
                Ok(DirectLinkAction::WaitOnHostedAp {
                    session_id: session_id.clone(),
                    peer_fingerprint: peer_fp,
                    peer_nickname: peer_nick,
                    reply_packet: DirectLinkPacket::TrustedDirectReply {
                        session_id,
                        accepted: true,
                        role_swap_creds: None,
                        error: None,
                    },
                })
            }

            DirectLinkPacket::PinDirectStart {
                session_id,
                initiator_nickname,
                initiator_fingerprint,
                pake_msg_a_hex,
                preview,
                initiator_can_host_ap,
            } => {
                let pake_msg_a = hex::decode(&pake_msg_a_hex)
                    .map_err(|e| CoreError::BleProtocol(format!("invalid pake_msg_a hex: {e}")))?;
                let expires_at_unix = now_unix_secs() + PAIRING_PIN_TTL_SECS;
                let view = PendingPairingView {
                    session_id: session_id.clone(),
                    initiator_nickname: initiator_nickname.clone(),
                    initiator_fingerprint_short: initiator_fingerprint.chars().take(12).collect(),
                    preview: preview.clone(),
                    expires_at_unix,
                    attempts_remaining: PAIRING_MAX_ATTEMPTS,
                    state: PairSessionState::PendingUserPin,
                };
                self.inbound_pin.lock().unwrap().insert(
                    session_id.clone(),
                    InboundBlePinSession {
                        session_id,
                        initiator_nickname,
                        initiator_fingerprint,
                        pake_msg_a,
                        preview,
                        initiator_can_host_ap,
                        expires_at_unix,
                        attempts_remaining: PAIRING_MAX_ATTEMPTS,
                        derived_session_secret: None,
                        expected_confirm_a: None,
                        trust_long_term: false,
                    },
                );
                Ok(DirectLinkAction::AwaitUserPin {
                    pending: view,
                    initiator_can_host_ap,
                })
            }

            DirectLinkPacket::PinDirectRespond {
                session_id,
                receiver_nickname,
                receiver_fingerprint,
                pake_msg_b_hex,
                confirm_b_hex,
                trust_long_term,
                role_swap_creds,
            } => {
                let mut map = self.outbound_pin.lock().unwrap();
                let Some(sess) = map.get_mut(&session_id) else {
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: "配对会话不存在或已超时".into(),
                    });
                };
                if now_unix_secs() > sess.expires_at_unix || sess.attempts_remaining == 0 {
                    map.remove(&session_id);
                    return Ok(DirectLinkAction::SendPacket {
                        packet: DirectLinkPacket::Reject {
                            session_id,
                            reason: "6 位配对码已过期或尝试次数耗尽".into(),
                            retry_pake_msg_a_hex: None,
                        },
                    });
                }

                let pake = sess.pake.take().ok_or_else(|| {
                    CoreError::AuthInvalidOrExpired("BLE SPAKE2 state already consumed".into())
                })?;

                match pake.finish(
                    &receiver_fingerprint,
                    &receiver_fingerprint,
                    &pake_msg_b_hex,
                    &confirm_b_hex,
                ) {
                    Ok((session_secret, confirm_a_hex)) => {
                        let finished = map.remove(&session_id).unwrap();
                        let mutual_trust = finished.trust_long_term && trust_long_term;
                        self.store.upsert_paired_peer(&PairedPeer {
                            peer_fingerprint: receiver_fingerprint.clone(),
                            display_name: receiver_nickname.clone(),
                            session_id: session_id.clone(),
                            session_secret,
                            paired_at: now_unix_secs(),
                            trusted: mutual_trust,
                            auto_accept: false,
                            default_save_dir: None,
                        })?;

                        if let Some(boxed_swap) = role_swap_creds {
                            let creds =
                                open_credentials(&session_secret, &session_id, &boxed_swap)?;
                            let commit_pkt = DirectLinkPacket::PinDirectCommit {
                                session_id: session_id.clone(),
                                confirm_a_hex,
                                trust_long_term: mutual_trust,
                                encrypted_creds: None,
                            };
                            return Ok(DirectLinkAction::JoinPeerAp {
                                session_id,
                                peer_fingerprint: receiver_fingerprint,
                                peer_nickname: receiver_nickname,
                                creds,
                                reply_packet: Some(commit_pkt),
                            });
                        }

                        let Some(hosted) = finished.hosted_creds else {
                            return Ok(DirectLinkAction::Failed {
                                session_id,
                                reason: "双方均未能提供临时热点凭据".into(),
                            });
                        };
                        let sealed = seal_credentials(&session_secret, &session_id, &hosted)?;
                        let commit_pkt = DirectLinkPacket::PinDirectCommit {
                            session_id: session_id.clone(),
                            confirm_a_hex,
                            trust_long_term: mutual_trust,
                            encrypted_creds: Some(sealed),
                        };
                        Ok(DirectLinkAction::WaitOnHostedAp {
                            session_id,
                            peer_fingerprint: receiver_fingerprint,
                            peer_nickname: receiver_nickname,
                            reply_packet: commit_pkt,
                        })
                    }
                    Err(_) => {
                        sess.attempts_remaining = sess.attempts_remaining.saturating_sub(1);
                        let rem = sess.attempts_remaining;
                        if rem == 0 {
                            map.remove(&session_id);
                            return Ok(DirectLinkAction::SendPacket {
                                packet: DirectLinkPacket::Reject {
                                    session_id,
                                    reason: "配对码错误次数已达上限，会话已作废".into(),
                                    retry_pake_msg_a_hex: None,
                                },
                            });
                        }
                        // Issue fresh SPAKE2 scalar for next attempt so scalar is never reused.
                        let fresh = InitiatorPakeSession::start(
                            session_id.clone(),
                            sess.local_fingerprint.clone(),
                            Some(sess.pin.clone()),
                        )?;
                        let fresh_hex = fresh.msg_a_hex();
                        sess.pake = Some(fresh);
                        Ok(DirectLinkAction::SendPacket {
                            packet: DirectLinkPacket::Reject {
                                session_id,
                                reason: format!("6 位配对码不正确（剩余 {rem} 次机会）"),
                                retry_pake_msg_a_hex: Some(fresh_hex),
                            },
                        })
                    }
                }
            }

            DirectLinkPacket::PinDirectCommit {
                session_id,
                confirm_a_hex,
                trust_long_term,
                encrypted_creds,
            } => {
                let confirm_a = hex::decode(&confirm_a_hex)
                    .map_err(|e| CoreError::BleProtocol(format!("invalid confirm_a hex: {e}")))?;
                let mut map = self.inbound_pin.lock().unwrap();
                let Some(sess) = map.remove(&session_id) else {
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: "BLE 配对会话不存在".into(),
                    });
                };
                let (Some(secret), Some(expected_a)) =
                    (sess.derived_session_secret, sess.expected_confirm_a)
                else {
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: "尚未提交 6 位配对码".into(),
                    });
                };
                if confirm_a.len() != 32 || !bool::from(confirm_a.ct_eq(&expected_a)) {
                    return Ok(DirectLinkAction::Failed {
                        session_id,
                        reason: "发起端密钥确认校验失败（可能遭受中间人攻击）".into(),
                    });
                }

                let mutual_trust = sess.trust_long_term && trust_long_term;
                self.store.upsert_paired_peer(&PairedPeer {
                    peer_fingerprint: sess.initiator_fingerprint.clone(),
                    display_name: sess.initiator_nickname.clone(),
                    session_id: session_id.clone(),
                    session_secret: secret,
                    paired_at: now_unix_secs(),
                    trusted: mutual_trust,
                    auto_accept: false,
                    default_save_dir: None,
                })?;

                if let Some(boxed) = encrypted_creds {
                    let creds = open_credentials(&secret, &session_id, &boxed)?;
                    return Ok(DirectLinkAction::JoinPeerAp {
                        session_id,
                        peer_fingerprint: sess.initiator_fingerprint,
                        peer_nickname: sess.initiator_nickname,
                        creds,
                        reply_packet: None,
                    });
                }

                Ok(DirectLinkAction::WaitOnHostedAp {
                    session_id: session_id.clone(),
                    peer_fingerprint: sess.initiator_fingerprint,
                    peer_nickname: sess.initiator_nickname,
                    reply_packet: DirectLinkPacket::TrustedDirectReply {
                        session_id,
                        accepted: true,
                        role_swap_creds: None,
                        error: None,
                    },
                })
            }

            DirectLinkPacket::Reject {
                session_id,
                reason,
                retry_pake_msg_a_hex,
            } => {
                if let Some(sess) = self.inbound_pin.lock().unwrap().get_mut(&session_id) {
                    sess.derived_session_secret = None;
                    sess.expected_confirm_a = None;
                    sess.attempts_remaining = sess.attempts_remaining.saturating_sub(1);
                    if let Some(hex_a) = retry_pake_msg_a_hex {
                        if let Ok(raw_a) = hex::decode(&hex_a) {
                            sess.pake_msg_a = raw_a;
                        }
                    }
                }
                Ok(DirectLinkAction::Failed { session_id, reason })
            }
        }
    }

    pub fn build_temp_creds(
        &self,
        role: DirectApRole,
        ssid: String,
        passphrase: String,
        host_ip: String,
        https_port: u16,
        sender_fingerprint: String,
    ) -> DirectApCredentials {
        DirectApCredentials {
            role,
            ssid,
            passphrase,
            host_ip,
            https_port,
            sender_fingerprint,
            expires_at_unix: now_unix_secs() + TEMP_AP_TTL_SECS,
        }
    }
}

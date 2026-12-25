// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use crate::protocol::PROTOCOL_VERSION;
use rand::RngCore;
use serde::{Deserialize, Serialize};

/// Custom ZTransfer BLE GATT Service UUID (16-bit Bluetooth Base UUID `0xFE74` so Windows 11
/// `GattServiceProvider` fits both the connectable service UUID and 22-byte `ServiceData` beacon
/// cleanly inside a single 31-byte legacy BLE advertisement packet).
pub const ZTRANSFER_BLE_SERVICE_UUID: &str = "0000fe74-0000-1000-8000-00805f9b34fb";

/// GATT characteristic for authenticated pairing bootstrap & direct-link handshake exchange.
pub const ZTRANSFER_BLE_PAIRING_CHAR_UUID: &str = "7a540002-5a54-4652-8000-00805f9b34fb";

/// GATT characteristic (READ) for visibility-filtered BLE device info & rotating trust tags.
pub const ZTRANSFER_BLE_INFO_CHAR_UUID: &str = "7a540003-5a54-4652-8000-00805f9b34fb";

/// Exact length of privacy-preserving BLE advertisement service data.
pub const BLE_ADV_PAYLOAD_LEN: usize = 12;

/// Capability flags carried in BLE advertisements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BleCapabilities(pub u8);

impl BleCapabilities {
    pub const WIFI_DIRECT_CLIENT: u8 = 0x01;
    pub const WIFI_DIRECT_GO: u8 = 0x02;
    pub const MANUAL_HOTSPOT: u8 = 0x04;
    pub const READY_FOR_PAIRING: u8 = 0x08;

    pub fn new(bits: u8) -> Self {
        Self(bits)
    }

    pub fn has(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }
}

/// Strictly bounded 12-byte BLE advertisement payload.
/// Contains ONLY protocol version, capability bits, and rotating random IDs.
/// Never carries filenames, device names, IPs, long-term identities, or keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleAdvertisement {
    pub protocol_version: u8,
    pub capabilities: BleCapabilities,
    pub ephemeral_id: [u8; 8],
    pub session_salt: [u8; 2],
}

impl BleAdvertisement {
    pub fn generate(capabilities: BleCapabilities) -> Self {
        let mut rng = rand::thread_rng();
        let mut ephemeral_id = [0u8; 8];
        let mut session_salt = [0u8; 2];
        rng.fill_bytes(&mut ephemeral_id);
        rng.fill_bytes(&mut session_salt);
        Self {
            protocol_version: PROTOCOL_VERSION,
            capabilities,
            ephemeral_id,
            session_salt,
        }
    }

    pub fn encode(&self) -> [u8; BLE_ADV_PAYLOAD_LEN] {
        let mut out = [0u8; BLE_ADV_PAYLOAD_LEN];
        out[0] = self.protocol_version;
        out[1] = self.capabilities.0;
        out[2..10].copy_from_slice(&self.ephemeral_id);
        out[10..12].copy_from_slice(&self.session_salt);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != BLE_ADV_PAYLOAD_LEN {
            return Err(CoreError::BleProtocol(format!(
                "invalid BLE advertisement length: expected {BLE_ADV_PAYLOAD_LEN}, got {}",
                bytes.len()
            )));
        }
        let protocol_version = bytes[0];
        if protocol_version != PROTOCOL_VERSION {
            return Err(CoreError::BleProtocol(format!(
                "unsupported BLE protocol version: {protocol_version}"
            )));
        }
        let mut ephemeral_id = [0u8; 8];
        let mut session_salt = [0u8; 2];
        ephemeral_id.copy_from_slice(&bytes[2..10]);
        session_salt.copy_from_slice(&bytes[10..12]);
        Ok(Self {
            protocol_version,
            capabilities: BleCapabilities(bytes[1]),
            ephemeral_id,
            session_salt,
        })
    }

    pub fn ephemeral_id_hex(&self) -> String {
        hex::encode(self.ephemeral_id)
    }
}

/// Network endpoint hint exchanged ONLY after authenticated pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkHintKind {
    LanIpv4,
    LanIpv6,
    WifiDirectLegacyAp,
    ManualHotspot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkHint {
    pub kind: NetworkHintKind,
    pub host: String,
    pub port: u16,
    pub ssid: Option<String>,
    pub interface_name: Option<String>,
}

/// Authenticated pairing bootstrap payload exchanged over encrypted BLE GATT
/// or via user-scanned one-time QR/pairing code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingBootstrap {
    pub version: u8,
    pub session_id: String,
    pub peer_fingerprint: String,
    pub display_label: String,
    pub pairing_nonce: String,
    pub expires_at_unix: i64,
    pub network_hints: Vec<NetworkHint>,
}

impl PairingBootstrap {
    pub fn validate(&self, now_unix: i64) -> Result<()> {
        if self.version != PROTOCOL_VERSION {
            return Err(CoreError::BleProtocol(format!(
                "unsupported pairing bootstrap version {}",
                self.version
            )));
        }
        if self.peer_fingerprint.len() != 64
            || !self
                .peer_fingerprint
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(CoreError::AuthInvalidOrExpired(
                "peer_fingerprint must be 64 lowercase hex chars".into(),
            ));
        }
        if self.pairing_nonce.len() < 32 {
            return Err(CoreError::AuthInvalidOrExpired(
                "pairing_nonce too short".into(),
            ));
        }
        if now_unix > self.expires_at_unix {
            return Err(CoreError::AuthInvalidOrExpired(
                "pairing bootstrap expired".into(),
            ));
        }
        Ok(())
    }

    /// Encode as a compact one-time QR payload string (never logged in production).
    pub fn to_qr_uri(&self) -> Result<String> {
        let json = serde_json::to_string(self)?;
        Ok(format!("ztransfer://pair/v1?payload={}", hex::encode(json)))
    }

    pub fn from_qr_uri(uri: &str, now_unix: i64) -> Result<Self> {
        let prefix = "ztransfer://pair/v1?payload=";
        let encoded = uri
            .strip_prefix(prefix)
            .ok_or_else(|| CoreError::BleProtocol("invalid pairing QR URI prefix".into()))?;
        let raw = hex::decode(encoded)
            .map_err(|e| CoreError::BleProtocol(format!("invalid pairing QR hex: {e}")))?;
        let bootstrap: Self = serde_json::from_slice(&raw)?;
        bootstrap.validate(now_unix)?;
        Ok(bootstrap)
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
#![allow(dead_code)]

//! Modular Windows radio & direct-link subsystem:
//! - `radio/mod.rs`: Shared state, GATT framing, connected-peer registry, and debug logging.
//! - `radio/ble_gatt.rs`: WinRT BLE GATT server (`0xFE74` + ServiceData), scanner, and GATT client.
//! - `radio/wifi_direct.rs`: Win32 `wlanapi.dll` temporary Wi-Fi client & optional Legacy AP helper.
//! - `radio/send_queue.rs`: Sequential BLE multi-select send queue (Option A).

pub mod ble_gatt;
pub mod send_queue;
pub mod wifi_direct;

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ztransfer_core::engine::ZTransferEngine;
use ztransfer_core::network::NetworkSessionGuard;

/// 16-bit Bluetooth Base Service UUID `0xFE74` (`0000fe74-0000-1000-8000-00805f9b34fb`).
pub const SERVICE_UUID_U128: u128 = 0x0000fe74_0000_1000_8000_00805f9b34fb;
pub const PAIRING_CHAR_UUID_U128: u128 = 0x7a540002_5a54_4652_8000_00805f9b34fb;
pub const INFO_CHAR_UUID_U128: u128 = 0x7a540003_5a54_4652_8000_00805f9b34fb;
pub const SAFE_GATT_CHUNK_BYTES: usize = 20;

fn debug_log_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ZTransfer")
        .join("ztransfer-debug.log")
}

pub fn ble_debug_log(msg: &str) {
    let path = debug_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            let _ = std::fs::write(&path, b"");
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let ts = ztransfer_core::crypto::now_unix_secs();
        let _ = writeln!(f, "[{ts}] [BLE-WIN] {msg}");
    }
}

/// Active connected peer shown in the dedicated「已连接设备」list (hidden from LAN/BLE discovery).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedPeerInfo {
    pub peer_fingerprint: String,
    pub nickname: String,
    /// `"direct_wifi"` or `"lan"`.
    pub transport: String,
    pub host: String,
    pub port: u16,
    pub ssid: String,
    pub ble_address: Option<String>,
}

/// Target descriptor for BLE multi-select sequential queue (Option A).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BleQueueTarget {
    pub ble_address: String,
    pub nickname: String,
    pub trusted_fp: Option<String>,
}

/// Pending Windows-initiated BLE send waiting for the intended peer to reverse-connect & pull.
/// Bound strictly to `session_id` (and optional `expected_trusted_fp`) so another device's
/// concurrent handshake can NEVER claim this send payload.
/// Concurrency invariant: at most ONE outbound BLE direct-link send is active at a time.
#[derive(Debug)]
pub struct PendingOutboundBleSend {
    pub session_id: String,
    pub expected_trusted_fp: Option<String>,
    pub ble_address: String,
    pub target_nickname: String,
    pub paths: Vec<String>,
    pub trust_long_term: bool,
    pub deferred_pin: Option<(String, String)>,
    pub completed_tx: Option<Sender<Result<(), String>>>,
}

/// Active temporary direct network status surfaced to the Windows desktop UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirectLinkUiStatus {
    pub active: bool,
    pub role: String,
    pub ssid: String,
    pub peer_nickname: String,
    pub detail: String,
    pub ble_ready: bool,
    pub ble_error: Option<String>,
    pub ble_diag: String,
    pub connected_peers: Vec<ConnectedPeerInfo>,
    pub ble_queue_status: String,
}

/// Length-prefixed GATT frame helper matching HarmonyOS `GattFramer.ets`.
/// Rejects payloads larger than `u16::MAX` (65,535 bytes) to prevent 16-bit header overflow.
pub fn encode_gatt_frames(json_text: &str, max_chunk_bytes: usize) -> Result<Vec<Vec<u8>>, String> {
    let payload = json_text.as_bytes();
    let len = payload.len();
    if len > u16::MAX as usize {
        return Err(format!(
            "GATT payload length {len} exceeds 16-bit frame limit (65535)"
        ));
    }
    let mut full = Vec::with_capacity(4 + len);
    full.push(0x5A);
    full.push(0x54);
    full.push(((len >> 8) & 0xFF) as u8);
    full.push((len & 0xFF) as u8);
    full.extend_from_slice(payload);

    let step = max_chunk_bytes.max(20);
    Ok(full.chunks(step).map(|c| c.to_vec()).collect())
}

#[derive(Default)]
pub struct GattFrameReassembler {
    buf: Vec<u8>,
    expected_len: Option<usize>,
}

impl GattFrameReassembler {
    pub fn push(&mut self, chunk: &[u8]) -> Option<String> {
        if self.expected_len.is_none() {
            if chunk.len() < 4 || chunk[0] != 0x5A || chunk[1] != 0x54 {
                return String::from_utf8(chunk.to_vec()).ok();
            }
            let total = ((chunk[2] as usize) << 8) | (chunk[3] as usize);
            self.expected_len = Some(total);
            self.buf.clear();
            self.buf.extend_from_slice(&chunk[4..]);
        } else {
            self.buf.extend_from_slice(chunk);
        }

        if let Some(expected) = self.expected_len {
            if self.buf.len() >= expected {
                let text = String::from_utf8(self.buf[..expected].to_vec()).ok();
                self.buf.clear();
                self.expected_len = None;
                return text;
            }
        }
        None
    }
}

/// Wait until a peer's temporary AP HTTPS endpoint (`host:port`) accepts TCP connections
/// (polling cleanly instead of sleeping a hardcoded duration).
pub fn wait_tcp_reachable(host: &str, port: u16, max_wait: Duration) -> bool {
    let Ok(addr) = format!("{host}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(600)).is_ok() {
            ble_debug_log(&format!("TCP reachable at {addr}"));
            return true;
        }
        std::thread::sleep(Duration::from_millis(350));
    }
    ble_debug_log(&format!("TCP reachability timeout for {addr}"));
    false
}

/// Windows radio controller owning connectable GATT server (with 0xFE74 ServiceData beacon),
/// BLE scanner, temporary `wlanapi` client association, and connected-peer session state.
pub struct WindowsRadioController {
    pub guard: NetworkSessionGuard,
    pub ui_status: DirectLinkUiStatus,
    pub previous_wifi_profile: Option<String>,
    pub joined_temp_wifi: bool,
    pub ble_adv_active: bool,
    pub ble_wakeup_pending: bool,
    pub outbound_gatt_frames: VecDeque<Vec<u8>>,
    pub pending_outbound_send: Option<PendingOutboundBleSend>,
    pub total_ble_adv_seen: u64,
    pub zt_ble_adv_seen: u64,
    pub ble_queue_cancel: bool,
    #[cfg(windows)]
    pub(crate) gatt_provider:
        Option<windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProvider>,
    #[cfg(windows)]
    pub(crate) pairing_char:
        Option<windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalCharacteristic>,
    #[cfg(windows)]
    pub(crate) ble_watcher:
        Option<windows::Devices::Bluetooth::Advertisement::BluetoothLEAdvertisementWatcher>,
}

impl Default for WindowsRadioController {
    fn default() -> Self {
        Self {
            guard: NetworkSessionGuard::default(),
            ui_status: DirectLinkUiStatus {
                ble_diag: "蓝牙初始化中...".into(),
                ..Default::default()
            },
            previous_wifi_profile: None,
            joined_temp_wifi: false,
            ble_adv_active: false,
            ble_wakeup_pending: false,
            outbound_gatt_frames: VecDeque::new(),
            pending_outbound_send: None,
            total_ble_adv_seen: 0,
            zt_ble_adv_seen: 0,
            ble_queue_cancel: false,
            #[cfg(windows)]
            gatt_provider: None,
            #[cfg(windows)]
            pairing_char: None,
            #[cfg(windows)]
            ble_watcher: None,
        }
    }
}

impl WindowsRadioController {
    pub fn update_ble_diag_text(&mut self) {
        let adv = if self.ble_adv_active {
            "广播中(0xFE74)"
        } else {
            "未广播"
        };
        self.ui_status.ble_diag = format!(
            "{adv} · 扫描中(周围{}包/ZT:{})",
            self.total_ble_adv_seen, self.zt_ble_adv_seen
        );
    }

    pub fn upsert_connected_peer(&mut self, info: ConnectedPeerInfo) {
        if let Some(existing) = self.ui_status.connected_peers.iter_mut().find(|p| {
            (!info.peer_fingerprint.is_empty() && p.peer_fingerprint == info.peer_fingerprint)
                || (p.host == info.host && p.port == info.port)
        }) {
            *existing = info;
        } else {
            self.ui_status.connected_peers.push(info);
        }
    }

    pub fn remove_connected_peer(&mut self, peer_fingerprint: &str) {
        self.ui_status
            .connected_peers
            .retain(|p| p.peer_fingerprint != peer_fingerprint);
    }

    /// Start background connectable GATT server (0xFE74 + ServiceData) + BLE scanner.
    pub fn start_ble_services(
        radio: Arc<Mutex<WindowsRadioController>>,
        engine: Arc<ZTransferEngine>,
    ) {
        ble_gatt::start_ble_services(radio, engine);
    }

    /// Release app-created temporary Wi-Fi Direct AP or restore previous Wi-Fi profile,
    /// and clear direct-link connected peers.
    pub fn close_session_network(&mut self) -> bool {
        let mut changed = false;
        self.ble_queue_cancel = true;
        self.ble_wakeup_pending = false;
        self.outbound_gatt_frames.clear();
        if let Some(mut pend) = self.pending_outbound_send.take() {
            if let Some(tx) = pend.completed_tx.take() {
                let _ = tx.send(Err("已取消发送".into()));
            }
        }
        self.ui_status.ble_queue_status.clear();

        if self.guard.should_teardown_network_on_close() {
            self.guard.app_owns_temporary_network = false;
            self.guard.mode = None;
            changed = true;
        }
        if self.joined_temp_wifi {
            #[cfg(windows)]
            {
                let _ =
                    wifi_direct::wlan_disconnect_and_restore(self.previous_wifi_profile.as_deref());
            }
            self.joined_temp_wifi = false;
            self.previous_wifi_profile = None;
            changed = true;
        }

        self.ui_status
            .connected_peers
            .retain(|p| p.transport != "direct_wifi");

        if self.ui_status.active || changed {
            self.ui_status.active = false;
            self.ui_status.role = "none".into();
            self.ui_status.ssid.clear();
            self.ui_status.peer_nickname.clear();
            self.ui_status.detail.clear();
        }
        changed
    }
}

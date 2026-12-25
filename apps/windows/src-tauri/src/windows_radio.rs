// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows platform radio abstraction (v0.3.2):
//! - Single connectable `GattServiceProvider` advertising 16-bit Service UUID `0xFE74`
//!   (`0000fe74-0000-1000-8000-00805f9b34fb`) WITH `SetServiceData(&beacon_ibuf)` so the
//!   connectable GATT server and the 22-byte `ZT\x02...` discovery beacon travel in ONE
//!   31-byte legacy BLE packet (no conflict with non-connectable `BluetoothLEAdvertisementPublisher`!).
//! - `BluetoothLEAdvertisementWatcher` decodes BOTH `0x5A54` ManufacturerData (HarmonyOS)
//!   and `0x16` 16-bit ServiceData `0xFE74` (Windows peers) without GATT connections.
//! - Uses 20-byte ATT-minimum-safe GATT framing so writes/notifications never fail on 23-byte MTU.
//! - Logs detailed timestamped diagnostics to `%LOCALAPPDATA%\ZTransfer\ztransfer-debug.log`.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use ztransfer_core::direct_link::{
    DirectApCredentials, DirectApRole, DirectLinkAction, DirectLinkPacket,
    ZTRANSFER_BLE_MFR_COMPANY_ID,
};
use ztransfer_core::engine::ZTransferEngine;
use ztransfer_core::network::{
    select_transport_link, NetworkCapabilities, NetworkSessionGuard, TransportLinkMode,
};

/// 16-bit Bluetooth Base Service UUID `0xFE74` (`0000fe74-0000-1000-8000-00805f9b34fb`).
pub const SERVICE_UUID_U128: u128 = 0x0000fe74_0000_1000_8000_00805f9b34fb;
pub const PAIRING_CHAR_UUID_U128: u128 = 0x7a540002_5a54_4652_8000_00805f9b34fb;
pub const INFO_CHAR_UUID_U128: u128 = 0x7a540003_5a54_4652_8000_00805f9b34fb;
const SAFE_GATT_CHUNK_BYTES: usize = 20;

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
}

/// Active temporary Wi-Fi Direct Legacy AP credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemporaryApInfo {
    pub mode: TransportLinkMode,
    pub ssid: String,
    pub passphrase: Option<String>,
    pub listen_host: String,
    pub listen_port: u16,
    pub app_owned: bool,
}

/// Length-prefixed GATT frame helper matching HarmonyOS `DirectLinkManager.ets`.
pub fn encode_gatt_frames(json_text: &str, max_chunk_bytes: usize) -> Vec<Vec<u8>> {
    let payload = json_text.as_bytes();
    let len = payload.len();
    let mut full = Vec::with_capacity(4 + len);
    full.push(0x5A);
    full.push(0x54);
    full.push(((len >> 8) & 0xFF) as u8);
    full.push((len & 0xFF) as u8);
    full.extend_from_slice(payload);

    let step = max_chunk_bytes.max(20);
    full.chunks(step).map(|c| c.to_vec()).collect()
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

/// Windows radio controller owning connectable GATT server (with 0xFE74 ServiceData beacon),
/// BLE scanner, temporary Wi-Fi Direct Legacy AP, and temporary `wlanapi` client association.
pub struct WindowsRadioController {
    pub guard: NetworkSessionGuard,
    pub active_ap: Option<TemporaryApInfo>,
    pub ui_status: DirectLinkUiStatus,
    pub previous_wifi_profile: Option<String>,
    pub joined_temp_wifi: bool,
    pub pending_ble_send_paths: Vec<String>,
    pub pending_ble_peer_fp: Option<String>,
    pub pending_ble_peer_nick: Option<String>,
    pub pending_ble_trust_long_term: bool,
    pub ble_adv_active: bool,
    pub total_ble_adv_seen: u64,
    pub zt_ble_adv_seen: u64,
    #[cfg(windows)]
    ap_publisher: Option<windows::Devices::WiFiDirect::WiFiDirectAdvertisementPublisher>,
    #[cfg(windows)]
    gatt_provider:
        Option<windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProvider>,
    #[cfg(windows)]
    pairing_char:
        Option<windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalCharacteristic>,
    #[cfg(windows)]
    ble_watcher:
        Option<windows::Devices::Bluetooth::Advertisement::BluetoothLEAdvertisementWatcher>,
}

impl Default for WindowsRadioController {
    fn default() -> Self {
        Self {
            guard: NetworkSessionGuard::default(),
            active_ap: None,
            ui_status: DirectLinkUiStatus {
                ble_diag: "蓝牙初始化中...".into(),
                ..Default::default()
            },
            previous_wifi_profile: None,
            joined_temp_wifi: false,
            pending_ble_send_paths: Vec::new(),
            pending_ble_peer_fp: None,
            pending_ble_peer_nick: None,
            pending_ble_trust_long_term: true,
            ble_adv_active: false,
            total_ble_adv_seen: 0,
            zt_ble_adv_seen: 0,
            #[cfg(windows)]
            ap_publisher: None,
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
    fn update_ble_diag_text(&mut self) {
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

    /// Start background connectable GATT server (0xFE74 + ServiceData) + BLE scanner on Windows.
    #[cfg(windows)]
    pub fn start_ble_services(
        radio: Arc<Mutex<WindowsRadioController>>,
        engine: Arc<ZTransferEngine>,
    ) {
        std::thread::spawn(move || {
            ble_debug_log("starting Windows BLE GATT server (0xFE74 + ServiceData) & watcher");
            let server_res = init_windows_gatt_server(radio.clone(), engine.clone());
            let watch_res = init_windows_ble_watcher(radio.clone(), engine.clone());

            let mut r = radio.lock().unwrap();
            let mut errs = Vec::new();
            match server_res {
                Ok((provider, pair_char, adv_active)) => {
                    r.gatt_provider = Some(provider);
                    r.pairing_char = Some(pair_char);
                    r.ble_adv_active = adv_active;
                }
                Err(e) => {
                    ble_debug_log(&format!("GATT server init error: {e}"));
                    errs.push(format!("GATT:{e}"));
                }
            }
            match watch_res {
                Ok(watcher) => {
                    r.ble_watcher = Some(watcher);
                }
                Err(e) => {
                    ble_debug_log(&format!("BLE watcher init error: {e}"));
                    errs.push(format!("SCAN:{e}"));
                }
            }

            if errs.is_empty() {
                r.ui_status.ble_ready = true;
                r.ui_status.ble_error = None;
                r.update_ble_diag_text();
            } else {
                let joined = errs.join("; ");
                r.ui_status.ble_ready = r.ble_watcher.is_some() || r.gatt_provider.is_some();
                r.ui_status.ble_error = Some(joined.clone());
                r.ui_status.ble_diag = joined;
            }
        });
    }

    #[cfg(not(windows))]
    pub fn start_ble_services(
        radio: Arc<Mutex<WindowsRadioController>>,
        _engine: Arc<ZTransferEngine>,
    ) {
        let mut r = radio.lock().unwrap();
        r.ui_status.ble_ready = false;
        r.ui_status.ble_error = Some("BLE 临时直连需要 Windows 蓝牙运行时".into());
        r.ui_status.ble_diag = "非 Windows 运行环境".into();
    }

    /// Start Windows Wi-Fi Direct Legacy AP (`WiFiDirectAdvertisementPublisher` + `LegacySettings`)
    /// keeping the publisher alive inside `self.ap_publisher` until `close_session_network()`.
    #[cfg(windows)]
    pub fn start_wifi_direct_legacy_ap(
        &mut self,
        listen_port: u16,
        peer_nickname: &str,
        user_confirmed: bool,
        existing_hotspot_active: bool,
    ) -> Result<TemporaryApInfo, String> {
        let decision = select_transport_link(&NetworkCapabilities {
            lan_reachable: false,
            wifi_direct_legacy_supported: true,
            existing_mobile_hotspot_active: existing_hotspot_active,
            user_confirmed_network_switch: user_confirmed,
        });
        if decision.requires_user_confirmation {
            return Err(decision.guidance);
        }
        if decision.mode != Some(TransportLinkMode::WifiDirectLegacyAp) {
            return Err(decision.guidance);
        }

        if let Some(prev) = self.ap_publisher.take() {
            let _ = prev.Stop();
        }

        use windows::Devices::WiFiDirect::{
            WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
        };
        let publisher = WiFiDirectAdvertisementPublisher::new().map_err(|e| e.to_string())?;
        let adv = publisher.Advertisement().map_err(|e| e.to_string())?;
        adv.SetIsAutonomousGroupOwnerEnabled(true)
            .map_err(|e| e.to_string())?;
        adv.SetListenStateDiscoverability(
            WiFiDirectAdvertisementListenStateDiscoverability::Normal,
        )
        .map_err(|e| e.to_string())?;
        let legacy = adv.LegacySettings().map_err(|e| e.to_string())?;
        legacy.SetIsEnabled(true).map_err(|e| e.to_string())?;
        let ssid = legacy.Ssid().map_err(|e| e.to_string())?.to_string_lossy();
        let passphrase = legacy
            .Passphrase()
            .map_err(|e| e.to_string())?
            .Password()
            .map_err(|e| e.to_string())?
            .to_string_lossy();
        publisher.Start().map_err(|e| e.to_string())?;

        ble_debug_log(&format!("Wi-Fi Direct Legacy AP started ssid={ssid}"));

        self.ap_publisher = Some(publisher);
        self.guard.mode = Some(TransportLinkMode::WifiDirectLegacyAp);
        self.guard.app_owns_temporary_network = true;

        let info = TemporaryApInfo {
            mode: TransportLinkMode::WifiDirectLegacyAp,
            ssid: ssid.clone(),
            passphrase: Some(passphrase),
            listen_host: "192.168.137.1".into(),
            listen_port,
            app_owned: true,
        };
        self.active_ap = Some(info.clone());
        self.ui_status.active = true;
        self.ui_status.role = "hosting_ap".into();
        self.ui_status.ssid = ssid.clone();
        self.ui_status.peer_nickname = peer_nickname.to_string();
        self.ui_status.detail =
            format!("本机已开启临时直连热点 {ssid}，等待「{peer_nickname}」接入");
        Ok(info)
    }

    #[cfg(not(windows))]
    pub fn start_wifi_direct_legacy_ap(
        &mut self,
        _listen_port: u16,
        _peer_nickname: &str,
        _user_confirmed: bool,
        _existing_hotspot_active: bool,
    ) -> Result<TemporaryApInfo, String> {
        Err(
            "Wi-Fi Direct Legacy AP requires Windows WinRT runtime; use manual hotspot or LAN."
                .into(),
        )
    }

    /// Join a peer's temporary Wi-Fi Direct AP using Win32 `wlanapi` temporary profile mode.
    #[cfg(windows)]
    pub fn join_temporary_wifi(
        &mut self,
        ssid: &str,
        passphrase: &str,
        peer_nickname: &str,
    ) -> Result<(), String> {
        ble_debug_log(&format!("joining temporary Wi-Fi ssid={ssid}"));
        let prev = wlan_connect_temporary_wpa2(ssid, passphrase)?;
        if self.previous_wifi_profile.is_none() {
            self.previous_wifi_profile = prev;
        }
        self.joined_temp_wifi = true;
        self.ui_status.active = true;
        self.ui_status.role = "joined_ap".into();
        self.ui_status.ssid = ssid.to_string();
        self.ui_status.peer_nickname = peer_nickname.to_string();
        self.ui_status.detail = format!("已接入「{peer_nickname}」的临时直连热点 {ssid}");
        Ok(())
    }

    #[cfg(not(windows))]
    pub fn join_temporary_wifi(
        &mut self,
        _ssid: &str,
        _passphrase: &str,
        _peer_nickname: &str,
    ) -> Result<(), String> {
        Err("Temporary Wi-Fi client requires Windows wlanapi".into())
    }

    /// Release ONLY app-created temporary Wi-Fi Direct AP or restore previous Wi-Fi profile.
    pub fn close_session_network(&mut self) -> bool {
        let mut changed = false;
        if self.guard.should_teardown_network_on_close() {
            #[cfg(windows)]
            if let Some(pub_) = self.ap_publisher.take() {
                let _ = pub_.Stop();
            }
            self.active_ap = None;
            self.guard.app_owns_temporary_network = false;
            self.guard.mode = None;
            changed = true;
        }
        if self.joined_temp_wifi {
            #[cfg(windows)]
            {
                let _ = wlan_disconnect_and_restore(self.previous_wifi_profile.as_deref());
            }
            self.joined_temp_wifi = false;
            self.previous_wifi_profile = None;
            changed = true;
        }
        self.pending_ble_send_paths.clear();
        self.pending_ble_peer_fp = None;
        self.pending_ble_peer_nick = None;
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

#[cfg(windows)]
fn start_provider_advertising_with_beacon(
    provider: &windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProvider,
    engine: &Arc<ZTransferEngine>,
) -> Result<bool, String> {
    use windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProviderAdvertisingParameters;
    use windows::Storage::Streams::DataWriter;

    let Some(beacon_bytes) = engine.ble_mfr_beacon_bytes(true, true) else {
        return Ok(false);
    };

    let adv_params = GattServiceProviderAdvertisingParameters::new().map_err(|e| e.to_string())?;
    adv_params
        .SetIsDiscoverable(true)
        .map_err(|e| e.to_string())?;
    adv_params
        .SetIsConnectable(true)
        .map_err(|e| e.to_string())?;

    let writer = DataWriter::new().map_err(|e| e.to_string())?;
    writer
        .WriteBytes(&beacon_bytes)
        .map_err(|e| e.to_string())?;
    let ibuf = writer.DetachBuffer().map_err(|e| e.to_string())?;
    if let Err(err) = adv_params.SetServiceData(&ibuf) {
        ble_debug_log(&format!("SetServiceData warning: {err}"));
    }

    provider
        .StartAdvertisingWithParameters(&adv_params)
        .map_err(|e| format!("StartAdvertisingWithParameters failed: {e}"))?;
    let st = provider.AdvertisementStatus().ok();
    ble_debug_log(&format!(
        "GattServiceProvider advertising started (beacon_len={}, status={st:?})",
        beacon_bytes.len()
    ));
    Ok(true)
}

/// Restart Windows connectable GATT ServiceData `0xFE74` advertisement after visibility/nickname changes.
#[cfg(windows)]
pub fn refresh_windows_ble_beacon(
    radio: &Arc<Mutex<WindowsRadioController>>,
    engine: &Arc<ZTransferEngine>,
) {
    let mut r = radio.lock().unwrap();
    let Some(provider) = r.gatt_provider.clone() else {
        return;
    };
    let _ = provider.StopAdvertising();
    r.ble_adv_active = false;
    match start_provider_advertising_with_beacon(&provider, engine) {
        Ok(active) => {
            r.ble_adv_active = active;
            r.update_ble_diag_text();
        }
        Err(e) => {
            ble_debug_log(&format!("refresh beacon error: {e}"));
            r.ui_status.ble_error = Some(format!("ADV:{e}"));
            r.ui_status.ble_diag = format!("广播更新失败: {e}");
        }
    }
}

#[cfg(not(windows))]
pub fn refresh_windows_ble_beacon(
    _radio: &Arc<Mutex<WindowsRadioController>>,
    _engine: &Arc<ZTransferEngine>,
) {
}

#[cfg(windows)]
fn parse_ble_addr_and_type(ble_address: &str) -> Result<(u64, i32), String> {
    if let Some((addr_s, typ_s)) = ble_address.split_once(':') {
        let addr = addr_s
            .parse::<u64>()
            .map_err(|_| format!("无效蓝牙设备地址: {ble_address}"))?;
        let typ = typ_s.parse::<i32>().unwrap_or(1);
        Ok((addr, typ))
    } else {
        let addr = ble_address
            .parse::<u64>()
            .map_err(|_| format!("无效蓝牙设备地址: {ble_address}"))?;
        Ok((addr, 1)) // Default to Random (RPA) for HarmonyOS/Android phones
    }
}

/// Initiate an outbound BLE Direct-Link transfer from Windows to a discovered BLE peer.
/// Note: For new peers, the 6-digit PIN banner is ONLY shown after the BLE `PinDirectStart`
/// packet is actually written to the peer's GATT server (preventing ghost PIN banners).
#[cfg(windows)]
pub fn initiate_windows_ble_send(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    ble_address: String,
    target_nickname: String,
    trusted_fp: Option<String>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
    // Refresh to the latest observed RPA address if the peer rotated its BLE address recently.
    let latest_addr_str = engine
        .direct_link
        .list_ble_peers()
        .into_iter()
        .find(|p| {
            p.ble_address == ble_address
                || (trusted_fp.is_some() && p.trusted_fingerprint == trusted_fp)
                || p.nickname == target_nickname
        })
        .map(|p| p.ble_address)
        .unwrap_or(ble_address);

    let (addr_u64, addr_type_i32) = parse_ble_addr_and_type(&latest_addr_str)?;
    let listen_port = engine.listen_port();
    ble_debug_log(&format!(
        "initiate_windows_ble_send addr={addr_u64} addr_type={addr_type_i32} nick={target_nickname} trusted={}",
        trusted_fp.is_some()
    ));

    let hosted_creds: Option<DirectApCredentials> = {
        let mut r = radio.lock().unwrap();
        match r.start_wifi_direct_legacy_ap(listen_port, &target_nickname, true, false) {
            Ok(ap) => Some(engine.ble_build_temp_ap_credentials(
                DirectApRole::InitiatorHosts,
                ap.ssid,
                ap.passphrase.unwrap_or_default(),
                ap.listen_host,
            )),
            Err(e) => {
                ble_debug_log(&format!(
                    "Windows Legacy AP unavailable ({e}), requesting Role-Swap"
                ));
                None
            }
        }
    };

    let summary = if paths.len() == 1 {
        std::path::Path::new(&paths[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("文件")
            .to_string()
    } else {
        format!("{} 个项目", paths.len())
    };

    let (initial_pkt, deferred_pin) = if let Some(fp) = trusted_fp.as_deref() {
        let pkt = engine
            .ble_create_trusted_offer(fp, hosted_creds)
            .map_err(|e| e.to_string())?;
        (pkt, None)
    } else {
        let (sid, pin_disp, pkt) = engine
            .ble_prepare_pin_offer(
                summary,
                paths.len() as u64,
                0,
                hosted_creds,
                trust_long_term,
            )
            .map_err(|e| e.to_string())?;
        (pkt, Some((sid, pin_disp)))
    };

    {
        let mut r = radio.lock().unwrap();
        r.ui_status.ble_error = None;
        r.pending_ble_send_paths = paths.clone();
        r.pending_ble_peer_fp = trusted_fp.clone();
        r.pending_ble_peer_nick = Some(target_nickname.clone());
        r.pending_ble_trust_long_term = trust_long_term;
    }

    std::thread::spawn(move || {
        if let Err(err) = run_windows_ble_client_exchange(
            radio.clone(),
            engine.clone(),
            addr_u64,
            addr_type_i32,
            target_nickname,
            initial_pkt,
            deferred_pin,
            paths,
            trust_long_term,
        ) {
            ble_debug_log(&format!("BLE client exchange failed: {err}"));
            engine.cancel_outbound_pairing();
            let mut r = radio.lock().unwrap();
            r.close_session_network();
            r.ui_status.ble_error = Some(format!("蓝牙握手失败：{err}"));
            r.ui_status.ble_diag = format!("握手失败：{err}");
        }
    });

    Ok(())
}

#[cfg(not(windows))]
pub fn initiate_windows_ble_send(
    _radio: Arc<Mutex<WindowsRadioController>>,
    _engine: Arc<ZTransferEngine>,
    _ble_address: String,
    _target_nickname: String,
    _trusted_fp: Option<String>,
    _paths: Vec<String>,
    _trust_long_term: bool,
) -> Result<(), String> {
    Err("Windows BLE direct send requires Windows runtime".into())
}

/// Reject an incoming BLE pairing session on Windows and notify the initiator via BLE GATT.
#[cfg(windows)]
pub fn reject_windows_ble_pairing(
    radio: &Arc<Mutex<WindowsRadioController>>,
    engine: &Arc<ZTransferEngine>,
    session_id: &str,
) {
    engine.reject_pairing(session_id);
    let pkt = DirectLinkPacket::Reject {
        session_id: session_id.to_string(),
        reason: "接收方已拒绝此次配对请求".into(),
        retry_pake_msg_a_hex: None,
    };
    let _ = notify_windows_gatt_subscribers(radio, &pkt);
}

#[cfg(not(windows))]
pub fn reject_windows_ble_pairing(
    _radio: &Arc<Mutex<WindowsRadioController>>,
    engine: &Arc<ZTransferEngine>,
    session_id: &str,
) {
    engine.reject_pairing(session_id);
}

/// Submit receiver 6-digit PIN for an incoming BLE pairing session on Windows.
#[cfg(windows)]
pub fn submit_windows_ble_pin(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    session_id: &str,
    pin: &str,
    trust_long_term: bool,
) -> Result<(), String> {
    let role_swap_creds = if engine
        .direct_link
        .inbound_session_needs_role_swap(session_id)
    {
        let mut r = radio.lock().unwrap();
        let ap = r.start_wifi_direct_legacy_ap(engine.listen_port(), "发起端设备", true, false)?;
        Some(engine.ble_build_temp_ap_credentials(
            DirectApRole::ReceiverHosts,
            ap.ssid,
            ap.passphrase.unwrap_or_default(),
            ap.listen_host,
        ))
    } else {
        None
    };

    let reply_pkt = engine
        .ble_submit_receiver_pin(session_id, pin, trust_long_term, role_swap_creds)
        .map_err(|e| e.to_string())?;
    notify_windows_gatt_subscribers(&radio, &reply_pkt)
}

#[cfg(not(windows))]
pub fn submit_windows_ble_pin(
    _radio: Arc<Mutex<WindowsRadioController>>,
    _engine: Arc<ZTransferEngine>,
    _session_id: &str,
    _pin: &str,
    _trust_long_term: bool,
) -> Result<(), String> {
    Err("Windows BLE PIN requires Windows runtime".into())
}

#[cfg(windows)]
fn notify_windows_gatt_subscribers(
    radio: &Arc<Mutex<WindowsRadioController>>,
    packet: &DirectLinkPacket,
) -> Result<(), String> {
    use windows::Storage::Streams::DataWriter;
    let json = serde_json::to_string(packet).map_err(|e| e.to_string())?;
    let pair_char = {
        let r = radio.lock().unwrap();
        r.pairing_char.clone()
    }
    .ok_or_else(|| "Windows BLE GATT 服务未启动".to_string())?;

    let frames = encode_gatt_frames(&json, SAFE_GATT_CHUNK_BYTES);
    ble_debug_log(&format!(
        "notifying {} frames ({} bytes JSON) to GATT subscribers",
        frames.len(),
        json.len()
    ));
    for frame in frames {
        let writer = DataWriter::new().map_err(|e| e.to_string())?;
        writer.WriteBytes(&frame).map_err(|e| e.to_string())?;
        let ibuf = writer.DetachBuffer().map_err(|e| e.to_string())?;
        let _ = pair_char
            .NotifyValueAsync(&ibuf)
            .map_err(|e| e.to_string())?
            .get();
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    Ok(())
}

#[cfg(windows)]
fn init_windows_gatt_server(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
) -> Result<
    (
        windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProvider,
        windows::Devices::Bluetooth::GenericAttributeProfile::GattLocalCharacteristic,
        bool,
    ),
    String,
> {
    use windows::core::GUID;
    use windows::Devices::Bluetooth::GenericAttributeProfile::{
        GattCharacteristicProperties, GattLocalCharacteristic, GattLocalCharacteristicParameters,
        GattProtectionLevel, GattReadRequestedEventArgs, GattServiceProvider, GattWriteOption,
        GattWriteRequestedEventArgs,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::{DataReader, DataWriter};

    let svc_guid = GUID::from_u128(SERVICE_UUID_U128);
    let info_guid = GUID::from_u128(INFO_CHAR_UUID_U128);
    let pair_guid = GUID::from_u128(PAIRING_CHAR_UUID_U128);

    let prov_res = GattServiceProvider::CreateAsync(svc_guid)
        .map_err(|e| format!("创建 BLE GATT 服务失败: {e}"))?
        .get()
        .map_err(|e| format!("等待 BLE GATT 服务失败: {e}"))?;
    let provider = prov_res
        .ServiceProvider()
        .map_err(|e| format!("获取 ServiceProvider 失败: {e}"))?;
    let service = provider
        .Service()
        .map_err(|e| format!("获取 GattLocalService 失败: {e}"))?;

    // 1) INFO characteristic (READ)
    let info_params = GattLocalCharacteristicParameters::new().map_err(|e| e.to_string())?;
    info_params
        .SetCharacteristicProperties(GattCharacteristicProperties::Read)
        .map_err(|e| e.to_string())?;
    info_params
        .SetReadProtectionLevel(GattProtectionLevel::Plain)
        .map_err(|e| e.to_string())?;
    let info_char = service
        .CreateCharacteristicAsync(info_guid, &info_params)
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?
        .Characteristic()
        .map_err(|e| e.to_string())?;

    let eng_for_info = engine.clone();
    info_char
        .ReadRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattReadRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let deferral = args.GetDeferral()?;
                let req = args.GetRequestAsync()?.get()?;
                let body = eng_for_info
                    .ble_local_info(true, true)
                    .and_then(|v| serde_json::to_string(&v).ok())
                    .unwrap_or_else(|| "{}".to_string());
                let writer = DataWriter::new()?;
                writer.WriteBytes(body.as_bytes())?;
                let ibuf = writer.DetachBuffer()?;
                req.RespondWithValue(&ibuf)?;
                deferral.Complete()?;
            }
            Ok(())
        }))
        .map_err(|e| e.to_string())?;

    // 2) PAIRING characteristic (WRITE + NOTIFY)
    let pair_params = GattLocalCharacteristicParameters::new().map_err(|e| e.to_string())?;
    pair_params
        .SetCharacteristicProperties(
            GattCharacteristicProperties::Write
                | GattCharacteristicProperties::WriteWithoutResponse
                | GattCharacteristicProperties::Notify,
        )
        .map_err(|e| e.to_string())?;
    pair_params
        .SetWriteProtectionLevel(GattProtectionLevel::Plain)
        .map_err(|e| e.to_string())?;
    let pair_char = service
        .CreateCharacteristicAsync(pair_guid, &pair_params)
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?
        .Characteristic()
        .map_err(|e| e.to_string())?;

    let reassembler = Arc::new(Mutex::new(GattFrameReassembler::default()));
    let radio_for_write = radio.clone();
    let eng_for_write = engine.clone();
    pair_char
        .WriteRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattWriteRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let deferral = args.GetDeferral()?;
                let req = args.GetRequestAsync()?.get()?;
                let ibuf = req.Value()?;
                let len = ibuf.Length()? as usize;
                let mut bytes = vec![0u8; len];
                if len > 0 {
                    let reader = DataReader::FromBuffer(&ibuf)?;
                    reader.ReadBytes(&mut bytes)?;
                }
                if req.Option()? == GattWriteOption::WriteWithResponse {
                    let _ = req.Respond();
                }
                deferral.Complete()?;

                let complete = reassembler.lock().unwrap().push(&bytes);
                if let Some(json) = complete {
                    ble_debug_log(&format!(
                        "inbound GATT write assembled ({} bytes)",
                        json.len()
                    ));
                    let radio_bg = radio_for_write.clone();
                    let eng_bg = eng_for_write.clone();
                    std::thread::spawn(move || {
                        handle_windows_inbound_ble_json(radio_bg, eng_bg, &json);
                    });
                }
            }
            Ok(())
        }))
        .map_err(|e| e.to_string())?;

    let adv_active = start_provider_advertising_with_beacon(&provider, &engine)?;
    Ok((provider, pair_char, adv_active))
}

#[cfg(windows)]
fn handle_windows_inbound_ble_json(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    json: &str,
) {
    let Ok(pkt) = serde_json::from_str::<DirectLinkPacket>(json) else {
        ble_debug_log("failed to parse inbound BLE JSON packet");
        return;
    };
    let Ok(action) = engine.ble_handle_packet(pkt) else {
        ble_debug_log("engine.ble_handle_packet returned error");
        return;
    };
    match action {
        DirectLinkAction::SendPacket { packet } => {
            let _ = notify_windows_gatt_subscribers(&radio, &packet);
        }
        DirectLinkAction::HostTemporaryApForPeer {
            session_id,
            peer_nickname,
            ..
        } => {
            let ap_res = radio.lock().unwrap().start_wifi_direct_legacy_ap(
                engine.listen_port(),
                &peer_nickname,
                true,
                false,
            );
            if let Ok(ap) = ap_res {
                let creds = engine.ble_build_temp_ap_credentials(
                    DirectApRole::ReceiverHosts,
                    ap.ssid,
                    ap.passphrase.unwrap_or_default(),
                    ap.listen_host,
                );
                if let Ok(reply) = engine
                    .direct_link
                    .build_trusted_role_swap_reply(&session_id, creds)
                {
                    let _ = notify_windows_gatt_subscribers(&radio, &reply);
                }
            }
        }
        DirectLinkAction::JoinPeerAp {
            peer_nickname,
            creds,
            reply_packet,
            ..
        } => {
            if let Some(reply) = reply_packet {
                let _ = notify_windows_gatt_subscribers(&radio, &reply);
            }
            let _ = radio.lock().unwrap().join_temporary_wifi(
                &creds.ssid,
                &creds.passphrase,
                &peer_nickname,
            );
        }
        DirectLinkAction::WaitOnHostedAp { reply_packet, .. } => {
            let _ = notify_windows_gatt_subscribers(&radio, &reply_packet);
        }
        DirectLinkAction::AwaitUserPin { .. } | DirectLinkAction::Failed { .. } => {}
    }
}

#[cfg(windows)]
fn init_windows_ble_watcher(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
) -> Result<windows::Devices::Bluetooth::Advertisement::BluetoothLEAdvertisementWatcher, String> {
    use windows::Devices::Bluetooth::Advertisement::{
        BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
        BluetoothLEScanningMode,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::DataReader;

    let watcher = BluetoothLEAdvertisementWatcher::new().map_err(|e| e.to_string())?;
    watcher
        .SetScanningMode(BluetoothLEScanningMode::Active)
        .map_err(|e| e.to_string())?;

    watcher
        .Received(&TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let addr = args.BluetoothAddress()?;
                let addr_type = args.BluetoothAddressType().map(|t| t.0).unwrap_or(1);
                let ble_addr_str = format!("{addr}:{addr_type}");
                let rssi = args.RawSignalStrengthInDBm()?;
                let adv = args.Advertisement()?;
                let mut matched_zt = false;

                // 1) Check ManufacturerData (CompanyId 0x5A54 - HarmonyOS)
                let mfr_list = adv.ManufacturerData()?;
                for i in 0..mfr_list.Size()? {
                    let section = mfr_list.GetAt(i)?;
                    if section.CompanyId()? != ZTRANSFER_BLE_MFR_COMPANY_ID {
                        continue;
                    }
                    let ibuf = section.Data()?;
                    let len = ibuf.Length()? as usize;
                    if len == 0 {
                        continue;
                    }
                    let mut bytes = vec![0u8; len];
                    let reader = DataReader::FromBuffer(&ibuf)?;
                    reader.ReadBytes(&mut bytes)?;
                    if engine
                        .ble_ingest_mfr_beacon(&bytes, &ble_addr_str, rssi)
                        .is_some()
                    {
                        matched_zt = true;
                    }
                }

                // 2) Also check 16-bit ServiceData AD type 0x16 (UUID 0xFE74 - Windows peers)
                if !matched_zt {
                    let sections = adv.DataSections()?;
                    for i in 0..sections.Size()? {
                        let sec = sections.GetAt(i)?;
                        if sec.DataType()? != 0x16 {
                            continue;
                        }
                        let ibuf = sec.Data()?;
                        let len = ibuf.Length()? as usize;
                        if len < 4 {
                            continue;
                        }
                        let mut bytes = vec![0u8; len];
                        let reader = DataReader::FromBuffer(&ibuf)?;
                        reader.ReadBytes(&mut bytes)?;
                        if bytes[0] == 0x74
                            && bytes[1] == 0xFE
                            && engine
                                .ble_ingest_mfr_beacon(&bytes[2..], &ble_addr_str, rssi)
                                .is_some()
                        {
                            matched_zt = true;
                        }
                    }
                }

                let mut r = radio.lock().unwrap();
                r.total_ble_adv_seen = r.total_ble_adv_seen.wrapping_add(1);
                if matched_zt {
                    r.zt_ble_adv_seen = r.zt_ble_adv_seen.wrapping_add(1);
                }
                if matched_zt || r.total_ble_adv_seen <= 5 || r.total_ble_adv_seen % 25 == 0 {
                    r.update_ble_diag_text();
                }
            }
            Ok(())
        }))
        .map_err(|e| e.to_string())?;

    watcher
        .Start()
        .map_err(|e| format!("启动 Windows BLE 扫描失败: {e}"))?;
    Ok(watcher)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_windows_ble_client_exchange(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    addr: u64,
    addr_type_i32: i32,
    target_nickname: String,
    initial_pkt: DirectLinkPacket,
    deferred_pin: Option<(String, String)>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
    use windows::core::GUID;
    use windows::Devices::Bluetooth::GenericAttributeProfile::{
        GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue,
        GattCommunicationStatus, GattValueChangedEventArgs,
    };
    use windows::Devices::Bluetooth::{
        BluetoothAddressType, BluetoothCacheMode, BluetoothLEDevice,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::Streams::{DataReader, DataWriter};

    let primary_type = match addr_type_i32 {
        0 => BluetoothAddressType::Public,
        _ => BluetoothAddressType::Random,
    };
    ble_debug_log(&format!(
        "step=1 FromBluetoothAddressWithBluetoothAddressTypeAsync({addr}, {primary_type:?})"
    ));
    let dev =
        BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(addr, primary_type)
            .map_err(|e| format!("FromBluetoothAddressWithType: {e}"))?
            .get()
            .map_err(|e| format!("FromBluetoothAddressWithType.get: {e}"))?;

    ble_debug_log("step=2 GetGattServicesForUuidWithCacheModeAsync(0xFE74, Uncached)");
    let svcs = dev
        .GetGattServicesForUuidWithCacheModeAsync(
            GUID::from_u128(SERVICE_UUID_U128),
            BluetoothCacheMode::Uncached,
        )
        .map_err(|e| format!("GetGattServicesForUuidWithCacheModeAsync: {e}"))?
        .get()
        .map_err(|e| format!("GetGattServicesForUuidWithCacheModeAsync.get: {e}"))?;
    let svcs_status = svcs.Status().map_err(|e| e.to_string())?;
    let svc_list = svcs.Services().map_err(|e| e.to_string())?;
    if svcs_status != GattCommunicationStatus::Success || svc_list.Size().unwrap_or(0) == 0 {
        return Err(format!(
            "未在对端找到 ZTransfer GATT 服务 0xFE74 (status={svcs_status:?}, count={}, addr_type={primary_type:?})",
            svc_list.Size().unwrap_or(0)
        ));
    }
    let svc = svc_list.GetAt(0).map_err(|e| e.to_string())?;

    ble_debug_log("step=3 GetCharacteristicsForUuidWithCacheModeAsync(PAIRING, Uncached)");
    let chars = svc
        .GetCharacteristicsForUuidWithCacheModeAsync(
            GUID::from_u128(PAIRING_CHAR_UUID_U128),
            BluetoothCacheMode::Uncached,
        )
        .map_err(|e| format!("GetCharacteristicsForUuidWithCacheModeAsync: {e}"))?
        .get()
        .map_err(|e| format!("GetCharacteristicsForUuidWithCacheModeAsync.get: {e}"))?;
    let char_list = chars.Characteristics().map_err(|e| e.to_string())?;
    if char_list.Size().unwrap_or(0) == 0 {
        return Err("未找到对端 PAIRING 特征值".into());
    }
    let pair_char = char_list.GetAt(0).map_err(|e| e.to_string())?;

    let rx = Arc::new(Mutex::new(GattFrameReassembler::default()));
    let (tx_reply, rx_reply) = std::sync::mpsc::channel::<String>();
    let _tok = pair_char
        .ValueChanged(&TypedEventHandler::<
            GattCharacteristic,
            GattValueChangedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let ibuf = args.CharacteristicValue()?;
                let len = ibuf.Length()? as usize;
                let mut bytes = vec![0u8; len];
                if len > 0 {
                    let reader = DataReader::FromBuffer(&ibuf)?;
                    reader.ReadBytes(&mut bytes)?;
                }
                if let Some(json) = rx.lock().unwrap().push(&bytes) {
                    let _ = tx_reply.send(json);
                }
            }
            Ok(())
        }))
        .map_err(|e| format!("ValueChanged hook: {e}"))?;

    ble_debug_log("step=4 WriteCCCD(Notify)");
    let cccd_st = pair_char
        .WriteClientCharacteristicConfigurationDescriptorAsync(
            GattClientCharacteristicConfigurationDescriptorValue::Notify,
        )
        .map_err(|e| format!("WriteCCCD: {e}"))?
        .get()
        .map_err(|e| format!("WriteCCCD.get: {e}"))?;
    ble_debug_log(&format!("step=4 WriteCCCD result={cccd_st:?}"));

    let write_pkt = |pkt: &DirectLinkPacket| -> Result<(), String> {
        let json = serde_json::to_string(pkt).map_err(|e| e.to_string())?;
        let frames = encode_gatt_frames(&json, SAFE_GATT_CHUNK_BYTES);
        ble_debug_log(&format!(
            "writing {} frames ({} bytes JSON, 20B chunks)",
            frames.len(),
            json.len()
        ));
        for (idx, frame) in frames.iter().enumerate() {
            let writer = DataWriter::new().map_err(|e| e.to_string())?;
            writer.WriteBytes(frame).map_err(|e| e.to_string())?;
            let ibuf = writer.DetachBuffer().map_err(|e| e.to_string())?;
            let st = pair_char
                .WriteValueAsync(&ibuf)
                .map_err(|e| format!("WriteValueAsync frame {idx}: {e}"))?
                .get()
                .map_err(|e| format!("WriteValueAsync.get frame {idx}: {e}"))?;
            if st != GattCommunicationStatus::Success {
                return Err(format!("BLE GATT 第 {idx} 帧写入失败 (status={st:?})"));
            }
        }
        Ok(())
    };

    ble_debug_log("step=5 writing initial DirectLinkPacket");
    write_pkt(&initial_pkt)?;
    // Show the 6-digit PIN banner ONLY now that the peer has confirmed receiving PinDirectStart!
    if let Some((sid, pin_disp)) = deferred_pin {
        engine.ble_activate_outbound_pin(sid, pin_disp, target_nickname.clone());
    }
    ble_debug_log("step=6 initial packet sent! waiting for peer reply...");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(125);
    while std::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        match rx_reply.recv_timeout(rem) {
            Ok(reply_json) => {
                ble_debug_log(&format!("received peer reply ({} bytes)", reply_json.len()));
                let pkt: DirectLinkPacket =
                    serde_json::from_str(&reply_json).map_err(|e| e.to_string())?;
                let action = engine.ble_handle_packet(pkt).map_err(|e| e.to_string())?;
                match action {
                    DirectLinkAction::SendPacket { packet } => {
                        write_pkt(&packet)?;
                    }
                    DirectLinkAction::WaitOnHostedAp { reply_packet, .. } => {
                        write_pkt(&reply_packet)?;
                        return Ok(());
                    }
                    DirectLinkAction::JoinPeerAp {
                        peer_fingerprint,
                        creds,
                        reply_packet,
                        ..
                    } => {
                        if let Some(rp) = reply_packet {
                            write_pkt(&rp)?;
                        }
                        radio.lock().unwrap().join_temporary_wifi(
                            &creds.ssid,
                            &creds.passphrase,
                            &target_nickname,
                        )?;
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        let path_bufs: Vec<std::path::PathBuf> =
                            paths.iter().map(std::path::PathBuf::from).collect();
                        let _ = engine.start_send_paths(
                            creds.host_ip,
                            creds.https_port,
                            target_nickname,
                            Some(peer_fingerprint),
                            path_bufs,
                            trust_long_term,
                        );
                        return Ok(());
                    }
                    DirectLinkAction::Failed { reason, .. } => {
                        return Err(reason);
                    }
                    _ => {}
                }
            }
            Err(_) => return Err("等待对端蓝牙配对响应超时".into()),
        }
    }
    Ok(())
}

/// Connect Windows Wi-Fi adapter to a temporary WPA2-PSK hotspot using `wlanapi.dll`
/// (`wlan_connection_mode_temporary_profile`), returning the previously connected profile name.
#[cfg(windows)]
fn wlan_connect_temporary_wpa2(ssid: &str, passphrase: &str) -> Result<Option<String>, String> {
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::NetworkManagement::WiFi::{
        dot11_BSS_type_infrastructure, wlan_connection_mode_temporary_profile,
        wlan_intf_opcode_current_connection, WlanCloseHandle, WlanConnect, WlanEnumInterfaces,
        WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, DOT11_SSID, WLAN_CONNECTION_ATTRIBUTES,
        WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    };

    let mut negotiated = 0u32;
    let mut handle: HANDLE = std::ptr::null_mut();
    let rc = unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut handle) };
    if rc != ERROR_SUCCESS {
        return Err(format!("WlanOpenHandle failed: {rc}"));
    }

    let result = (|| {
        let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let rc = unsafe { WlanEnumInterfaces(handle, std::ptr::null(), &mut list_ptr) };
        if rc != ERROR_SUCCESS || list_ptr.is_null() {
            return Err(format!("未找到可用 Windows 无线网卡 (rc={rc})"));
        }
        let iface_guid = unsafe {
            let list = &*list_ptr;
            if list.dwNumberOfItems == 0 {
                WlanFreeMemory(list_ptr.cast());
                return Err("当前电脑没有无线网卡".into());
            }
            let guid = list.InterfaceInfo[0].InterfaceGuid;
            WlanFreeMemory(list_ptr.cast());
            guid
        };

        let mut prev_profile: Option<String> = None;
        let mut data_size = 0u32;
        let mut data_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut opcode_type = 0i32;
        let qrc = unsafe {
            WlanQueryInterface(
                handle,
                &iface_guid,
                wlan_intf_opcode_current_connection,
                std::ptr::null(),
                &mut data_size,
                &mut data_ptr,
                &mut opcode_type,
            )
        };
        if qrc == ERROR_SUCCESS && !data_ptr.is_null() {
            let attrs = unsafe { &*(data_ptr.cast::<WLAN_CONNECTION_ATTRIBUTES>()) };
            let end = attrs
                .strProfileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(attrs.strProfileName.len());
            let name = String::from_utf16_lossy(&attrs.strProfileName[..end]);
            if !name.is_empty() {
                prev_profile = Some(name);
            }
            unsafe { WlanFreeMemory(data_ptr) };
        }

        let xml = build_temp_wpa2_profile_xml(ssid, passphrase);
        let wide_xml: Vec<u16> = xml.encode_utf16().chain(std::iter::once(0)).collect();
        let ssid_bytes = ssid.as_bytes();
        if ssid_bytes.is_empty() || ssid_bytes.len() > 32 {
            return Err("临时热点 SSID 长度无效".into());
        }
        let mut dot11 = DOT11_SSID {
            uSSIDLength: ssid_bytes.len() as u32,
            ucSSID: [0u8; 32],
        };
        dot11.ucSSID[..ssid_bytes.len()].copy_from_slice(ssid_bytes);

        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_temporary_profile,
            strProfile: wide_xml.as_ptr(),
            pDot11Ssid: &mut dot11,
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: 0,
        };
        let crc = unsafe { WlanConnect(handle, &iface_guid, &params, std::ptr::null()) };
        if crc != ERROR_SUCCESS {
            return Err(format!("连接临时直连热点 {ssid} 失败 (WlanConnect={crc})"));
        }
        Ok(prev_profile)
    })();

    unsafe { WlanCloseHandle(handle, std::ptr::null()) };
    result
}

#[cfg(windows)]
fn wlan_disconnect_and_restore(previous_profile: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::NetworkManagement::WiFi::{
        dot11_BSS_type_infrastructure, wlan_connection_mode_profile, WlanCloseHandle, WlanConnect,
        WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
        WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    };

    let mut negotiated = 0u32;
    let mut handle: HANDLE = std::ptr::null_mut();
    let rc = unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut handle) };
    if rc != ERROR_SUCCESS {
        return Err(format!("WlanOpenHandle failed: {rc}"));
    }

    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(handle, std::ptr::null(), &mut list_ptr) };
    if rc == ERROR_SUCCESS && !list_ptr.is_null() {
        let iface_guid = unsafe {
            let list = &*list_ptr;
            let g = if list.dwNumberOfItems > 0 {
                Some(list.InterfaceInfo[0].InterfaceGuid)
            } else {
                None
            };
            WlanFreeMemory(list_ptr.cast());
            g
        };
        if let Some(guid) = iface_guid {
            unsafe {
                let _ = WlanDisconnect(handle, &guid, std::ptr::null());
            }
            if let Some(prev) = previous_profile {
                let wide: Vec<u16> = prev.encode_utf16().chain(std::iter::once(0)).collect();
                let params = WLAN_CONNECTION_PARAMETERS {
                    wlanConnectionMode: wlan_connection_mode_profile,
                    strProfile: wide.as_ptr(),
                    pDot11Ssid: std::ptr::null_mut(),
                    pDesiredBssidList: std::ptr::null_mut(),
                    dot11BssType: dot11_BSS_type_infrastructure,
                    dwFlags: 0,
                };
                unsafe {
                    let _ = WlanConnect(handle, &guid, &params, std::ptr::null());
                }
            }
        }
    }

    unsafe { WlanCloseHandle(handle, std::ptr::null()) };
    Ok(())
}

#[cfg(windows)]
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(windows)]
fn build_temp_wpa2_profile_xml(ssid: &str, passphrase: &str) -> String {
    let esc_ssid = escape_xml(ssid);
    let esc_pass = escape_xml(passphrase);
    let hex_ssid: String = ssid.as_bytes().iter().map(|b| format!("{b:02X}")).collect();
    format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{esc_ssid}</name>
  <SSIDConfig>
    <SSID>
      <hex>{hex_ssid}</hex>
      <name>{esc_ssid}</name>
    </SSID>
  </SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>manual</connectionMode>
  <MSM>
    <security>
      <authEncryption>
        <authentication>WPA2PSK</authentication>
        <encryption>AES</encryption>
        <useOneX>false</useOneX>
      </authEncryption>
      <sharedKey>
        <keyType>passPhrase</keyType>
        <protected>false</protected>
        <keyMaterial>{esc_pass}</keyMaterial>
      </sharedKey>
    </security>
  </MSM>
</WLANProfile>"#
    )
}

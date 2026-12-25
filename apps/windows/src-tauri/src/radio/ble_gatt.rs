// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows WinRT BLE GATT Server (`0xFE74` + ServiceData), BLE Watcher (`0x5A54` & `0xFE74`),
//! and BLE GATT Client handshake module.
//!
//! Architecture (v0.4 — Firewall-Proof Role-Swap):
//! - Windows advertises `can_host_ap = false, can_join_ap = true` so HarmonyOS peers act as the
//!   DHCP-backed Wi-Fi P2P Group Owner (`192.168.49.1`), avoiding Windows Legacy AP's missing DHCP.
//! - When Windows initiates BLE send -> Windows sends `hosted_creds = None` (Role-Swap) ->
//!   HarmonyOS creates `DIRECT-ZT-xxxx` after PIN/trust check -> Windows joins via `wlanapi` ->
//!   Windows pushes outbound to `192.168.49.1:<port>` AND starts the outbound Pull watcher!
//! - When HarmonyOS initiates BLE send -> Windows enters PIN -> HarmonyOS sends encrypted creds ->
//!   Windows joins via `wlanapi` -> Windows starts the outbound Pull watcher against
//!   `192.168.49.1:<port>`, completely bypassing Windows Defender Public Network Firewall!

use super::WindowsRadioController;
#[cfg(windows)]
use super::{
    ble_debug_log, encode_gatt_frames, wait_tcp_reachable, ConnectedPeerInfo, GattFrameReassembler,
    INFO_CHAR_UUID_U128, PAIRING_CHAR_UUID_U128, SAFE_GATT_CHUNK_BYTES, SERVICE_UUID_U128,
};
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use ztransfer_core::direct_link::{
    DirectLinkAction, DirectLinkPacket, ZTRANSFER_BLE_MFR_COMPANY_ID,
};
use ztransfer_core::engine::ZTransferEngine;

/// Start background connectable GATT server (0xFE74 + ServiceData) + BLE scanner on Windows.
#[cfg(windows)]
pub fn start_ble_services(radio: Arc<Mutex<WindowsRadioController>>, engine: Arc<ZTransferEngine>) {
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

#[cfg(windows)]
fn start_provider_advertising_with_beacon(
    provider: &windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProvider,
    engine: &Arc<ZTransferEngine>,
) -> Result<bool, String> {
    use windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProviderAdvertisingParameters;
    use windows::Storage::Streams::DataWriter;

    // Advertise `can_host_ap = false, can_join_ap = true` so HarmonyOS peers always host
    // the DHCP-backed Wi-Fi P2P group for Windows <-> HarmonyOS direct links.
    let Some(beacon_bytes) = engine.ble_mfr_beacon_bytes(false, true) else {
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
        Ok((addr, 1))
    }
}

/// Initiate an outbound BLE Direct-Link transfer from Windows to a discovered BLE peer.
/// Requests Role-Swap (`hosted_creds = None`) so HarmonyOS hosts the DHCP-backed P2P AP,
/// then Windows joins via `wlanapi` and connects outbound for transfer + Pull watcher.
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
    std::thread::spawn(move || {
        if let Err(err) = execute_windows_ble_send_blocking(
            radio.clone(),
            engine.clone(),
            ble_address,
            target_nickname,
            trusted_fp,
            paths,
            trust_long_term,
        ) {
            ble_debug_log(&format!("BLE client exchange failed: {err}"));
            engine.cancel_outbound_pairing();
            let mut r = radio.lock().unwrap();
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

/// Blocking BLE send flow (also reused by `send_queue.rs` for Option A sequential multi-select).
#[cfg(windows)]
pub fn execute_windows_ble_send_blocking(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    ble_address: String,
    target_nickname: String,
    trusted_fp: Option<String>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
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
        .unwrap_or_else(|| ble_address.clone());

    let (addr_u64, addr_type_i32) = parse_ble_addr_and_type(&latest_addr_str)?;
    ble_debug_log(&format!(
        "execute_windows_ble_send_blocking addr={addr_u64} addr_type={addr_type_i32} nick={target_nickname} trusted={} (role_swap=true)",
        trusted_fp.is_some()
    ));

    let summary = if paths.len() == 1 {
        std::path::Path::new(&paths[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("文件")
            .to_string()
    } else {
        format!("{} 个项目", paths.len())
    };

    // Always request Role-Swap (`hosted_creds = None`) for Windows -> HarmonyOS links
    // so HarmonyOS hosts the DHCP-backed Wi-Fi P2P group (`192.168.49.1`).
    let (initial_pkt, deferred_pin) = if let Some(fp) = trusted_fp.as_deref() {
        let pkt = engine
            .ble_create_trusted_offer(fp, None)
            .map_err(|e| e.to_string())?;
        (pkt, None)
    } else {
        let (sid, pin_disp, pkt) = engine
            .ble_prepare_pin_offer(summary, paths.len() as u64, 0, None, trust_long_term)
            .map_err(|e| e.to_string())?;
        (pkt, Some((sid, pin_disp)))
    };

    {
        let mut r = radio.lock().unwrap();
        r.ui_status.ble_error = None;
    }

    run_windows_ble_client_exchange(
        radio,
        engine,
        addr_u64,
        addr_type_i32,
        latest_addr_str,
        target_nickname,
        initial_pkt,
        deferred_pin,
        paths,
        trust_long_term,
    )
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
pub fn execute_windows_ble_send_blocking(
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
    let reply_pkt = engine
        .ble_submit_receiver_pin(session_id, pin, trust_long_term, None)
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
        std::thread::sleep(Duration::from_millis(15));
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
                    .ble_local_info(false, true)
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
        DirectLinkAction::JoinPeerAp {
            peer_fingerprint,
            peer_nickname,
            creds,
            reply_packet,
            ..
        } => {
            if let Some(reply) = reply_packet {
                let _ = notify_windows_gatt_subscribers(&radio, &reply);
            }
            let join_res = radio.lock().unwrap().join_temporary_wifi(
                &creds.ssid,
                &creds.passphrase,
                &peer_nickname,
            );
            if let Err(err) = join_res {
                ble_debug_log(&format!("join_temporary_wifi failed: {err}"));
                let mut r = radio.lock().unwrap();
                r.ui_status.ble_error = Some(err);
                return;
            }
            {
                let mut r = radio.lock().unwrap();
                r.upsert_connected_peer(ConnectedPeerInfo {
                    peer_fingerprint: peer_fingerprint.clone(),
                    nickname: peer_nickname.clone(),
                    transport: "direct_wifi".into(),
                    host: creds.host_ip.clone(),
                    port: creds.https_port,
                    ssid: creds.ssid.clone(),
                    ble_address: None,
                });
            }
            // Wait until HarmonyOS's temporary AP (`192.168.49.1:<port>`) is reachable,
            // then start our OUTBOUND Pull Watcher so Windows pulls files without hitting
            // Windows Defender Public Network inbound firewall rules!
            let host = creds.host_ip;
            let port = creds.https_port;
            let eng = engine.clone();
            std::thread::spawn(move || {
                let _ = wait_tcp_reachable(&host, port, Duration::from_secs(16));
                ble_debug_log(&format!(
                    "starting outbound pull watcher against {host}:{port} (peer={peer_nickname})"
                ));
                eng.start_direct_pull_watcher(host, port, peer_fingerprint, peer_nickname);
            });
        }
        DirectLinkAction::WaitOnHostedAp { reply_packet, .. } => {
            let _ = notify_windows_gatt_subscribers(&radio, &reply_packet);
        }
        DirectLinkAction::HostTemporaryApForPeer { .. }
        | DirectLinkAction::AwaitUserPin { .. }
        | DirectLinkAction::Failed { .. } => {}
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
    ble_address_str: String,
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

    ble_debug_log("step=5 writing initial DirectLinkPacket (Role-Swap requested)");
    write_pkt(&initial_pkt)?;
    if let Some((sid, pin_disp)) = deferred_pin {
        engine.ble_activate_outbound_pin(sid, pin_disp, target_nickname.clone());
    }
    ble_debug_log("step=6 initial packet sent! waiting for peer reply...");

    let deadline = std::time::Instant::now() + Duration::from_secs(125);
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
                        peer_nickname,
                        creds,
                        reply_packet,
                        ..
                    } => {
                        if let Some(rp) = reply_packet {
                            write_pkt(&rp)?;
                        }
                        let effective_nick = if peer_nickname.is_empty() {
                            target_nickname.clone()
                        } else {
                            peer_nickname
                        };
                        radio.lock().unwrap().join_temporary_wifi(
                            &creds.ssid,
                            &creds.passphrase,
                            &effective_nick,
                        )?;
                        {
                            let mut r = radio.lock().unwrap();
                            r.upsert_connected_peer(ConnectedPeerInfo {
                                peer_fingerprint: peer_fingerprint.clone(),
                                nickname: effective_nick.clone(),
                                transport: "direct_wifi".into(),
                                host: creds.host_ip.clone(),
                                port: creds.https_port,
                                ssid: creds.ssid.clone(),
                                ble_address: Some(ble_address_str),
                            });
                        }
                        ble_debug_log(&format!(
                            "waiting for peer AP TCP reachability at {}:{}",
                            creds.host_ip, creds.https_port
                        ));
                        let _ = wait_tcp_reachable(
                            &creds.host_ip,
                            creds.https_port,
                            Duration::from_secs(16),
                        );
                        // Also start outbound pull watcher so bidirectional transfers work
                        // seamlessly while connected to HarmonyOS's temporary P2P AP!
                        engine.start_direct_pull_watcher(
                            creds.host_ip.clone(),
                            creds.https_port,
                            peer_fingerprint.clone(),
                            effective_nick.clone(),
                        );

                        let path_bufs: Vec<std::path::PathBuf> =
                            paths.iter().map(std::path::PathBuf::from).collect();
                        let _ = engine.start_send_paths(
                            creds.host_ip,
                            creds.https_port,
                            effective_nick,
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

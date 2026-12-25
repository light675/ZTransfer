// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows WinRT BLE GATT Server (`0xFE74` + ServiceData) & BLE Watcher (`0x5A54` & `0xFE74`).
//!
//! Architecture (v0.5 — Reverse-GATT Beacon Wakeup + 20B GATT Pull-Read):
//! - Why Reverse-GATT? On observed Windows 11 + Huawei HarmonyOS hardware, Windows resolves
//!   the phone's BLE beacon to its Public Identity MAC (`addr_type=0`) and WinRT
//!   `FromBluetoothAddress` repeatedly returned `GattCommunicationStatus::Unreachable (1)`,
//!   whereas HarmonyOS GATT Client -> Windows `GattServiceProvider` connected consistently.
//! - When Windows initiates a BLE send, it queues a Role-Swap offer in `outbound_gatt_frames`
//!   (bound strictly to its `session_id`) and sets `FLAG_PENDING_OFFER (0x10)` in Windows'
//!   `0xFE74` ServiceData beacon so HarmonyOS reverse-connects and pulls the offer.
//! - Pull-Read: `PAIRING_CHAR` exposes `Read` returning 20-byte framed chunks (ATT-level
//!   read responses instead of unconfirmed 22-frame Notify bursts). On read/connection error,
//!   the active handshake fails and requires restarting the session cleanly.

use super::WindowsRadioController;
#[cfg(windows)]
use super::{
    ble_debug_log, encode_gatt_frames, wait_tcp_reachable, ConnectedPeerInfo, GattFrameReassembler,
    PendingOutboundBleSend, INFO_CHAR_UUID_U128, PAIRING_CHAR_UUID_U128, SAFE_GATT_CHUNK_BYTES,
    SERVICE_UUID_U128,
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
        ble_debug_log(
            "starting Windows BLE GATT server (0xFE74 + ServiceData + Pull-Read) & watcher",
        );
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
    has_pending_offer: bool,
) -> Result<bool, String> {
    use windows::Devices::Bluetooth::GenericAttributeProfile::GattServiceProviderAdvertisingParameters;
    use windows::Storage::Streams::DataWriter;

    // Advertise `can_host_ap = false, can_join_ap = true`, plus `has_pending_offer` (bit 4)
    // whenever Windows wants a nearby HarmonyOS device to reverse-connect & pull an offer.
    let Some(beacon_bytes) =
        engine.ble_mfr_beacon_bytes_with_wakeup(false, true, has_pending_offer)
    else {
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
        "GattServiceProvider advertising started (beacon_len={}, wakeup={}, status={st:?})",
        beacon_bytes.len(),
        has_pending_offer
    ));
    Ok(true)
}

/// Restart Windows connectable GATT ServiceData `0xFE74` advertisement after visibility/nickname/wakeup changes.
#[cfg(windows)]
pub fn refresh_windows_ble_beacon(
    radio: &Arc<Mutex<WindowsRadioController>>,
    engine: &Arc<ZTransferEngine>,
) {
    let (provider_opt, wakeup) = {
        let r = radio.lock().unwrap();
        (r.gatt_provider.clone(), r.ble_wakeup_pending)
    };
    let Some(provider) = provider_opt else {
        return;
    };
    let _ = provider.StopAdvertising();
    let res = start_provider_advertising_with_beacon(&provider, engine, wakeup);
    let mut r = radio.lock().unwrap();
    match res {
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

/// Enqueue a complete `DirectLinkPacket` into Windows' 20-byte Pull-Read queue
/// and emit a 1-byte BLE Notify hint (HarmonyOS also polls `readCharacteristicValue`).
#[cfg(windows)]
fn enqueue_windows_gatt_packet(
    radio: &Arc<Mutex<WindowsRadioController>>,
    packet: &DirectLinkPacket,
) -> Result<(), String> {
    use windows::Storage::Streams::DataWriter;
    let json = serde_json::to_string(packet).map_err(|e| e.to_string())?;
    let frames = encode_gatt_frames(&json, SAFE_GATT_CHUNK_BYTES)?;
    let frame_count = frames.len();
    let pair_char = {
        let mut r = radio.lock().unwrap();
        for f in frames {
            r.outbound_gatt_frames.push_back(f);
        }
        r.pairing_char.clone()
    }
    .ok_or_else(|| "Windows BLE GATT 服务未启动".to_string())?;

    ble_debug_log(&format!(
        "queued {frame_count} lossless pull-read frames ({} bytes JSON) + ringing doorbell",
        json.len()
    ));

    // Ring a single 1-byte Notify doorbell (even if missed, HarmonyOS polls readCharacteristicValue).
    if let Ok(writer) = DataWriter::new() {
        if writer.WriteBytes(&[0x01]).is_ok() {
            if let Ok(ibuf) = writer.DetachBuffer() {
                let _ = pair_char.NotifyValueAsync(&ibuf);
            }
        }
    }
    Ok(())
}

/// Initiate an outbound BLE Direct-Link transfer from Windows via Reverse-GATT Beacon Wakeup.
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
            ble_debug_log(&format!("Windows reverse-GATT send failed: {err}"));
            engine.cancel_outbound_pairing();
            {
                let mut r = radio.lock().unwrap();
                r.ble_wakeup_pending = false;
                r.outbound_gatt_frames.clear();
                r.pending_outbound_send = None;
                r.ui_status.ble_error = Some(format!("蓝牙直连失败：{err}"));
                r.ui_status.ble_diag = format!("直连失败：{err}");
            }
            refresh_windows_ble_beacon(&radio, &engine);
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

/// Blocking Reverse-GATT BLE send flow (also reused by `send_queue.rs` for Option A queue).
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
    ble_debug_log(&format!(
        "reverse-GATT initiate send nick={target_nickname} trusted={} (role_swap=true)",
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

    // Always request Role-Swap (`hosted_creds = None`) so HarmonyOS creates its DHCP-backed AP.
    let (session_id, initial_pkt, deferred_pin) = if let Some(fp) = trusted_fp.as_deref() {
        let pkt = engine
            .ble_create_trusted_offer(fp, None)
            .map_err(|e| e.to_string())?;
        let sid = match &pkt {
            DirectLinkPacket::TrustedDirectOffer { session_id, .. } => session_id.clone(),
            _ => String::new(),
        };
        (sid, pkt, None)
    } else {
        let (sid, pin_disp, pkt) = engine
            .ble_prepare_pin_offer(summary, paths.len() as u64, 0, None, trust_long_term)
            .map_err(|e| e.to_string())?;
        (sid.clone(), pkt, Some((sid, pin_disp)))
    };

    let json = serde_json::to_string(&initial_pkt).map_err(|e| e.to_string())?;
    let frames = encode_gatt_frames(&json, SAFE_GATT_CHUNK_BYTES)?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();

    {
        let mut r = radio.lock().unwrap();
        r.ui_status.ble_error = None;
        r.outbound_gatt_frames.clear();
        for f in frames {
            r.outbound_gatt_frames.push_back(f);
        }
        r.ble_wakeup_pending = true;
        r.pending_outbound_send = Some(PendingOutboundBleSend {
            session_id,
            expected_trusted_fp: trusted_fp,
            ble_address,
            target_nickname: target_nickname.clone(),
            paths,
            trust_long_term,
            deferred_pin,
            completed_tx: Some(tx),
        });
        r.ui_status.ble_diag = format!("正在蓝牙呼叫「{target_nickname}」拉取直连邀请...");
    }

    // Broadcast wakeup bit (0x10) in Windows' 0xFE74 ServiceData beacon!
    refresh_windows_ble_beacon(&radio, &engine);
    ble_debug_log(&format!(
        "wakeup beacon active; waiting for peer to reverse-connect & pull {} bytes offer",
        json.len()
    ));

    match rx.recv_timeout(Duration::from_secs(125)) {
        Ok(res) => res,
        Err(_) => Err("等待对端蓝牙响应超时（请确认手机 ZTransfer 处于前台且蓝牙已开启）".into()),
    }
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

/// Reject an incoming BLE pairing session on Windows and enqueue Reject packet for HarmonyOS.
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
    let _ = enqueue_windows_gatt_packet(radio, &pkt);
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
    enqueue_windows_gatt_packet(&radio, &reply_pkt)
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

    // 2) PAIRING characteristic (READ + WRITE + WRITE_NO_RESPONSE + NOTIFY)
    //    `READ` delivers lossless 20-byte framed chunks from `outbound_gatt_frames`!
    let pair_params = GattLocalCharacteristicParameters::new().map_err(|e| e.to_string())?;
    pair_params
        .SetCharacteristicProperties(
            GattCharacteristicProperties::Read
                | GattCharacteristicProperties::Write
                | GattCharacteristicProperties::WriteWithoutResponse
                | GattCharacteristicProperties::Notify,
        )
        .map_err(|e| e.to_string())?;
    pair_params
        .SetReadProtectionLevel(GattProtectionLevel::Plain)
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

    // Lossless Pull-Read handler: pops one 20-byte chunk per ATT Read from HarmonyOS!
    let radio_for_read = radio.clone();
    let eng_for_read = engine.clone();
    pair_char
        .ReadRequested(&TypedEventHandler::<
            GattLocalCharacteristic,
            GattReadRequestedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args {
                let deferral = args.GetDeferral()?;
                let req = args.GetRequestAsync()?.get()?;
                let (chunk, activate_pin, clear_wakeup) = {
                    let mut r = radio_for_read.lock().unwrap();
                    let next = r.outbound_gatt_frames.pop_front().unwrap_or_default();
                    let mut pin_to_show = None;
                    let mut should_clear_wakeup = false;
                    if !next.is_empty() {
                        if let Some(pend) = r.pending_outbound_send.as_mut() {
                            if let Some((sid, pin_disp)) = pend.deferred_pin.take() {
                                pin_to_show = Some((sid, pin_disp, pend.target_nickname.clone()));
                            }
                        }
                        if r.ble_wakeup_pending && r.outbound_gatt_frames.is_empty() {
                            r.ble_wakeup_pending = false;
                            should_clear_wakeup = true;
                        }
                    }
                    (next, pin_to_show, should_clear_wakeup)
                };

                let writer = DataWriter::new()?;
                if !chunk.is_empty() {
                    writer.WriteBytes(&chunk)?;
                }
                let ibuf = writer.DetachBuffer()?;
                req.RespondWithValue(&ibuf)?;
                deferral.Complete()?;

                if let Some((sid, pin_disp, nick)) = activate_pin {
                    ble_debug_log(&format!(
                        "peer pulled offer! activating 6-digit PIN banner for {nick}"
                    ));
                    eng_for_read.ble_activate_outbound_pin(sid, pin_disp, nick);
                }
                if clear_wakeup {
                    let r_bg = radio_for_read.clone();
                    let e_bg = eng_for_read.clone();
                    std::thread::spawn(move || {
                        refresh_windows_ble_beacon(&r_bg, &e_bg);
                    });
                }
            }
            Ok(())
        }))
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

    let adv_active = start_provider_advertising_with_beacon(&provider, &engine, false)?;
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
    let action = match engine.ble_handle_packet(pkt) {
        Ok(a) => a,
        Err(e) => {
            ble_debug_log(&format!("engine.ble_handle_packet error: {e}"));
            return;
        }
    };
    match action {
        DirectLinkAction::SendPacket { packet } => {
            let _ = enqueue_windows_gatt_packet(&radio, &packet);
        }
        DirectLinkAction::JoinPeerAp {
            session_id,
            peer_fingerprint,
            peer_nickname,
            creds,
            reply_packet,
        } => {
            if let Some(reply) = reply_packet {
                let _ = enqueue_windows_gatt_packet(&radio, &reply);
                // Give HarmonyOS a moment to pull `PinDirectCommit` over BLE before switching Wi-Fi!
                std::thread::sleep(Duration::from_millis(900));
            }
            // P0-01 session isolation: ONLY consume `pending_outbound_send` when `session_id`
            // (and expected trusted fingerprint, if any) strictly matches this handshake!
            let pending_send = {
                let mut r = radio.lock().unwrap();
                let matches_pending = r.pending_outbound_send.as_ref().is_some_and(|p| {
                    p.session_id == session_id
                        && p.expected_trusted_fp
                            .as_deref()
                            .map(|fp| fp == peer_fingerprint)
                            .unwrap_or(true)
                });
                if matches_pending {
                    r.ble_wakeup_pending = false;
                    r.pending_outbound_send.take()
                } else {
                    None
                }
            };
            refresh_windows_ble_beacon(&radio, &engine);

            let effective_nick = if peer_nickname.is_empty() {
                pending_send
                    .as_ref()
                    .map(|p| p.target_nickname.clone())
                    .unwrap_or_else(|| "对端设备".into())
            } else {
                peer_nickname
            };

            let join_res = radio.lock().unwrap().join_temporary_wifi(
                &creds.ssid,
                &creds.passphrase,
                &effective_nick,
            );
            if let Err(err) = join_res {
                ble_debug_log(&format!("join_temporary_wifi failed: {err}"));
                let mut r = radio.lock().unwrap();
                r.ui_status.ble_error = Some(err.clone());
                if let Some(mut pend) = pending_send {
                    if let Some(tx) = pend.completed_tx.take() {
                        let _ = tx.send(Err(err));
                    }
                }
                return;
            }
            {
                let mut r = radio.lock().unwrap();
                r.upsert_connected_peer(ConnectedPeerInfo {
                    peer_fingerprint: peer_fingerprint.clone(),
                    nickname: effective_nick.clone(),
                    transport: "direct_wifi".into(),
                    host: creds.host_ip.clone(),
                    port: creds.https_port,
                    ssid: creds.ssid.clone(),
                    ble_address: pending_send.as_ref().map(|p| p.ble_address.clone()),
                });
            }

            let host = creds.host_ip;
            let port = creds.https_port;
            let eng = engine.clone();
            std::thread::spawn(move || {
                ble_debug_log(&format!(
                    "waiting for peer AP TCP reachability at {host}:{port}"
                ));
                let reachable = wait_tcp_reachable(&host, port, Duration::from_secs(18));
                ble_debug_log(&format!(
                    "peer AP TCP reachable={reachable} ({host}:{port}); starting outbound pull watcher"
                ));
                eng.start_direct_pull_watcher(
                    host.clone(),
                    port,
                    peer_fingerprint.clone(),
                    effective_nick.clone(),
                );

                if let Some(mut pend) = pending_send {
                    let path_bufs: Vec<std::path::PathBuf> =
                        pend.paths.iter().map(std::path::PathBuf::from).collect();
                    ble_debug_log(&format!(
                        "starting outbound mTLS upload to {host}:{port} ({} items)",
                        path_bufs.len()
                    ));
                    let send_res = eng
                        .start_send_paths(
                            host,
                            port,
                            effective_nick,
                            Some(peer_fingerprint),
                            path_bufs,
                            pend.trust_long_term,
                        )
                        .map(|_| ())
                        .map_err(|e| e.to_string());
                    if let Some(tx) = pend.completed_tx.take() {
                        let _ = tx.send(send_res);
                    }
                }
            });
        }
        DirectLinkAction::WaitOnHostedAp { reply_packet, .. } => {
            let _ = enqueue_windows_gatt_packet(&radio, &reply_packet);
        }
        DirectLinkAction::Failed {
            session_id, reason, ..
        } => {
            ble_debug_log(&format!(
                "BLE handshake failed (sid={session_id}): {reason}"
            ));
            let pending_send = {
                let mut r = radio.lock().unwrap();
                r.ui_status.ble_error = Some(reason.clone());
                let matches_pending = r
                    .pending_outbound_send
                    .as_ref()
                    .is_some_and(|p| p.session_id == session_id);
                if matches_pending {
                    r.ble_wakeup_pending = false;
                    r.pending_outbound_send.take()
                } else {
                    None
                }
            };
            refresh_windows_ble_beacon(&radio, &engine);
            if let Some(mut pend) = pending_send {
                if let Some(tx) = pend.completed_tx.take() {
                    let _ = tx.send(Err(reason));
                }
            }
        }
        DirectLinkAction::HostTemporaryApForPeer { .. } | DirectLinkAction::AwaitUserPin { .. } => {
        }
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

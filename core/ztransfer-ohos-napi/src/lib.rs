// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! OpenHarmony N-API bridge (`libztransfer_napi.so`) exposing `ZTransferEngine` to ArkTS.
//! Compiles to both `arm64-v8a` (physical HarmonyOS phones) and `x86_64` (Windows DevEco
//! Local Emulator) with zero third-party macro dependencies, using the official
//! OpenHarmony `libace_napi.z.so` C ABI directly.

use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use ztransfer_core::direct_link::{
    generate_temp_ap_identity, BleDeviceInfo, DirectApCredentials, DirectApRole, DirectLinkPacket,
};
use ztransfer_core::discovery::{VisibilityMode, DEFAULT_DISCOVERY_PORT};
use ztransfer_core::engine::ZTransferEngine;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static ENGINE: OnceLock<Mutex<Option<Arc<ZTransferEngine>>>> = OnceLock::new();

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("failed to initialize ZTransfer Tokio runtime")
    })
}

fn engine_slot() -> &'static Mutex<Option<Arc<ZTransferEngine>>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

fn get_engine_arc() -> Result<Arc<ZTransferEngine>, String> {
    engine_slot()
        .lock()
        .unwrap()
        .as_ref()
        .cloned()
        .ok_or_else(|| "ZTransfer engine not initialized".to_string())
}

#[derive(Deserialize)]
struct InitArgs {
    data_dir: String,
    receive_dir: String,
    nickname: String,
    #[serde(default = "default_disc_port")]
    discovery_port: u16,
    #[serde(default)]
    compact: bool,
}

fn default_disc_port() -> u16 {
    DEFAULT_DISCOVERY_PORT
}

#[derive(Deserialize)]
struct SubmitPinArgs {
    session_id: String,
    pin: String,
    trust_long_term: bool,
}

#[derive(Deserialize)]
struct SendPathsArgs {
    host: String,
    port: u16,
    target_nickname: String,
    trusted_fp: Option<String>,
    paths: Vec<String>,
    trust_long_term: bool,
}

#[derive(Deserialize)]
struct HotspotAddressArgs {
    owner: std::net::Ipv4Addr,
    key: String,
    port: u16,
}

#[derive(Deserialize)]
struct GenerateQrArgs {
    ttl_secs: Option<i64>,
    #[serde(default)]
    trust_long_term: bool,
}

#[derive(Deserialize)]
struct ConnectViaQrArgs {
    qr_uri: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    trust_long_term: bool,
}

#[derive(Deserialize)]
struct AutoAcceptArgs {
    fingerprint: String,
    auto_accept: bool,
    default_save_dir: Option<String>,
}

#[derive(Deserialize)]
struct DiscardArgs {
    transfer_id: String,
    is_folder: bool,
}

#[derive(Deserialize)]
struct DecideTransferArgs {
    request_id: String,
    accept: bool,
    save_dir: Option<String>,
}

#[derive(Deserialize)]
struct PublishPullOffersArgs {
    receiver_fp: String,
    paths: Vec<String>,
}

#[derive(Deserialize)]
struct StartDirectPullArgs {
    host: String,
    port: u16,
    peer_fp: String,
    peer_nickname: String,
}

#[derive(Deserialize)]
struct BleLocalInfoArgs {
    can_host_ap: bool,
    can_join_ap: bool,
}

#[derive(Deserialize)]
struct BleEvalPeerArgs {
    info: BleDeviceInfo,
    ble_address: String,
    rssi_dbm: i16,
}

#[derive(Deserialize)]
struct BleIngestMfrArgs {
    mfr_hex: String,
    ble_address: String,
    rssi_dbm: i16,
}

#[derive(Deserialize)]
struct BleTrustedOfferArgs {
    trusted_peer_fp: String,
    hosted_creds: Option<DirectApCredentials>,
}

#[derive(Deserialize)]
struct BleStartPinOfferArgs {
    target_nickname: String,
    summary: String,
    file_count: u64,
    total_bytes: u64,
    hosted_creds: Option<DirectApCredentials>,
    trust_long_term: bool,
}

#[derive(Deserialize)]
struct BleSubmitPinArgs {
    session_id: String,
    pin: String,
    trust_long_term: bool,
    role_swap_creds: Option<DirectApCredentials>,
}

#[derive(Deserialize)]
struct BleBuildCredsArgs {
    role: DirectApRole,
    ssid: String,
    passphrase: String,
    host_ip: String,
}

#[derive(Deserialize)]
struct BleRoleSwapReplyArgs {
    session_id: String,
    hosted_creds: DirectApCredentials,
}

/// Used only by the Windows stdio test example. Not an N-API command.
/// Exercise the production QR renderer and single-use session, never the radio.
#[cfg(windows)]
#[doc(hidden)]
pub fn emulator_hotspot(host: &str) -> Result<Value, String> {
    use ztransfer_core::qr_pair::hotspot::{Host, Network};
    let engine = get_engine_arc()?;
    if !engine.is_loopback_only() {
        return Err("test pairing requires a loopback-only listener".into());
    }
    let role = match host {
        "pc" => Host::Pc,
        "phone" => Host::Phone,
        _ => return Err("bad role".into()),
    };
    let offer = engine
        .generate_hotspot_pairing(&Network::fresh(), role, false)
        .map_err(|e| e.to_string())?;
    Ok(json!({"qr_svg":offer.qr_svg,"session_id":offer.session_id,
              "fingerprint_short":&engine.identity.fingerprint[..12]}))
}

/// Platform-independent JSON command dispatcher (callable from N-API on OHOS and unit-tested on Linux).
pub fn invoke_json(cmd: &str, payload_json: &str) -> String {
    match dispatch(cmd, payload_json) {
        Ok(val) => json!({ "ok": true, "data": val }).to_string(),
        Err(msg) => json!({ "ok": false, "error": msg }).to_string(),
    }
}

// Return the native component's own release on boot, so a partial DevEco
// update can be diagnosed without adding work to the polling path.
const NATIVE_BUILD: &str = concat!("ZTBridge/", env!("CARGO_PKG_VERSION"), "/v1");

fn dispatch(cmd: &str, payload_json: &str) -> Result<Value, String> {
    match cmd {
        "init_node" => {
            let args: InitArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad init args: {e}"))?;
            let mut guard = engine_slot().lock().unwrap();
            if guard.is_none() {
                let eng = runtime()
                    .block_on(ZTransferEngine::start(
                        PathBuf::from(args.data_dir),
                        PathBuf::from(args.receive_dir),
                        args.nickname,
                        args.discovery_port,
                    ))
                    .map_err(|e| e.to_string())?;
                *guard = Some(Arc::new(eng));
            }
            let eng = guard.as_ref().unwrap().clone();
            drop(guard);
            let snapshot = if args.compact {
                eng.home_snapshot()
            } else {
                eng.state_snapshot()
            };
            let mut data = serde_json::to_value(snapshot).map_err(|e| e.to_string())?;
            data["native_build"] = Value::String(NATIVE_BUILD.to_owned());
            Ok(data)
        }
        "get_state" | "get_home_state" => {
            // Do not hold the singleton slot while querying or serializing a
            // long history. Consent and cancel actions need the same handle.
            let eng = get_engine_arc()?;
            let snapshot = if cmd == "get_home_state" {
                eng.home_snapshot()
            } else {
                eng.state_snapshot()
            };
            serde_json::to_value(snapshot).map_err(|e| e.to_string())
        }
        "set_visibility" => {
            let mode_str = payload_json.trim().trim_matches('"');
            let mode = VisibilityMode::parse(mode_str)
                .ok_or_else(|| format!("unknown visibility mode: {mode_str}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.set_visibility(mode);
            Ok(json!({ "visibility": mode.as_str() }))
        }
        "set_nickname" => {
            let name = payload_json.trim().trim_matches('"').to_string();
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.set_nickname(name.clone());
            Ok(json!({ "nickname": name }))
        }
        "set_receive_dir" => {
            let path = payload_json.trim().trim_matches('"').to_string();
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let free = eng
                .set_receive_dir(PathBuf::from(&path))
                .map_err(|e| e.to_string())?;
            Ok(json!({ "receive_dir": path, "free_space_bytes": free }))
        }
        "ble_local_info" => {
            let args: BleLocalInfoArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble info args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let info = eng.ble_local_info(args.can_host_ap, args.can_join_ap);
            serde_json::to_value(info).map_err(|e| e.to_string())
        }
        "ble_evaluate_peer" => {
            let args: BleEvalPeerArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble eval args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let peer =
                eng.ble_evaluate_and_record_peer(&args.info, &args.ble_address, args.rssi_dbm);
            serde_json::to_value(peer).map_err(|e| e.to_string())
        }
        "ble_mfr_beacon_hex" => {
            let args: BleLocalInfoArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble beacon args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let hex_opt = eng
                .ble_mfr_beacon_bytes(args.can_host_ap, args.can_join_ap)
                .map(hex::encode);
            Ok(json!({ "mfr_hex": hex_opt }))
        }
        "ble_ingest_mfr_beacon" => {
            let args: BleIngestMfrArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble ingest args: {e}"))?;
            let raw = hex::decode(&args.mfr_hex).map_err(|e| format!("bad mfr_hex: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let peer = eng.ble_ingest_mfr_beacon(&raw, &args.ble_address, args.rssi_dbm);
            serde_json::to_value(peer).map_err(|e| e.to_string())
        }
        "ble_generate_ap_identity" => {
            let (ssid, passphrase) = generate_temp_ap_identity();
            Ok(json!({ "ssid": ssid, "passphrase": passphrase }))
        }
        "ble_build_temp_creds" => {
            let args: BleBuildCredsArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble creds args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let creds = eng.ble_build_temp_ap_credentials(
                args.role,
                args.ssid,
                args.passphrase,
                args.host_ip,
            );
            serde_json::to_value(creds).map_err(|e| e.to_string())
        }
        "ble_create_trusted_offer" => {
            let args: BleTrustedOfferArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble trusted offer args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let pkt = eng
                .ble_create_trusted_offer(&args.trusted_peer_fp, args.hosted_creds)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(pkt).map_err(|e| e.to_string())
        }
        "ble_start_pin_offer" => {
            let args: BleStartPinOfferArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble pin offer args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let (sid, pin_display, pkt) = eng
                .ble_start_pin_offer(
                    args.target_nickname,
                    args.summary,
                    args.file_count,
                    args.total_bytes,
                    args.hosted_creds,
                    args.trust_long_term,
                )
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "session_id": sid,
                "pin_display": pin_display,
                "packet": pkt,
            }))
        }
        "ble_submit_receiver_pin" => {
            let args: BleSubmitPinArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble submit pin args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let pkt = eng
                .ble_submit_receiver_pin(
                    &args.session_id,
                    &args.pin,
                    args.trust_long_term,
                    args.role_swap_creds,
                )
                .map_err(|e| e.to_string())?;
            serde_json::to_value(pkt).map_err(|e| e.to_string())
        }
        "ble_build_role_swap_reply" => {
            let args: BleRoleSwapReplyArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble swap reply args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let pkt = eng
                .direct_link
                .build_trusted_role_swap_reply(&args.session_id, args.hosted_creds)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(pkt).map_err(|e| e.to_string())
        }
        "ble_handle_packet" => {
            let pkt: DirectLinkPacket = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad ble direct packet: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let action = eng.ble_handle_packet(pkt).map_err(|e| e.to_string())?;
            serde_json::to_value(action).map_err(|e| e.to_string())
        }
        "ble_needs_role_swap" => {
            let sid = payload_json.trim().trim_matches('"');
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            Ok(json!({ "needs_role_swap": eng.direct_link.inbound_session_needs_role_swap(sid) }))
        }
        "submit_pairing_pin" => {
            let args: SubmitPinArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad pin args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.submit_pairing_pin(&args.session_id, &args.pin, args.trust_long_term)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "submitted": true }))
        }
        "reject_pairing" => {
            let sid = payload_json.trim().trim_matches('"');
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.reject_pairing(sid);
            Ok(json!({ "rejected": true }))
        }
        "cancel_outbound_pairing" => {
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.cancel_outbound_pairing();
            Ok(json!({ "cancelled": true }))
        }
        "decide_incoming_transfer" => {
            let args: DecideTransferArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad decide args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let _rt = runtime().enter();
            eng.decide_incoming_transfer_with_dir(
                &args.request_id,
                args.accept,
                args.save_dir.map(PathBuf::from),
            );
            Ok(json!({ "decided": true }))
        }
        "publish_pull_offers" => {
            let args: PublishPullOffersArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad publish_pull_offers args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let _rt = runtime().enter();
            let paths: Vec<PathBuf> = args.paths.into_iter().map(PathBuf::from).collect();
            let batch_id = eng
                .publish_pull_offers(args.receiver_fp, paths)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "batch_id": batch_id }))
        }
        "start_direct_pull_watcher" => {
            let args: StartDirectPullArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad start_direct_pull_watcher args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let _rt = runtime().enter();
            eng.start_direct_pull_watcher(args.host, args.port, args.peer_fp, args.peer_nickname);
            Ok(json!({ "watching": true }))
        }
        "stop_direct_pull_watcher" => {
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.stop_direct_pull_watcher();
            Ok(json!({ "stopped": true }))
        }
        "set_peer_auto_accept" => {
            let args: AutoAcceptArgs = serde_json::from_str(payload_json)
                .map_err(|e| format!("bad auto_accept args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.set_peer_auto_accept(
                &args.fingerprint,
                args.auto_accept,
                args.default_save_dir.as_deref(),
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({ "updated": true }))
        }
        "disconnect_peer" => {
            get_engine_arc()?.disconnect_peer(payload_json.trim().trim_matches('"'));
            Ok(json!(true))
        }
        "revoke_peer" => {
            let fp = payload_json.trim().trim_matches('"');
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let removed = eng.revoke_peer(fp).map_err(|e| e.to_string())?;
            Ok(json!({ "removed": removed }))
        }
        "start_send_paths" => {
            let args: SendPathsArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad send args: {e}"))?;
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            let _rt = runtime().enter();
            let paths: Vec<PathBuf> = args.paths.into_iter().map(PathBuf::from).collect();
            let batch_id = eng
                .start_send_paths(
                    args.host,
                    args.port,
                    args.target_nickname,
                    args.trusted_fp,
                    paths,
                    args.trust_long_term,
                )
                .map_err(|e| e.to_string())?;
            Ok(json!({ "batch_id": batch_id }))
        }
        "pause_transfer" | "resume_transfer" => {
            let tid = payload_json.trim().trim_matches('"');
            let eng = get_engine_arc()?;
            if cmd == "pause_transfer" {
                eng.pause_transfer(tid)
            } else {
                eng.resume_transfer(tid)
            }
            .map_err(|e| e.to_string())?;
            Ok(json!({"ok":true}))
        }
        "retained_send_sources" => {
            let paths = get_engine_arc()?
                .retained_send_sources()
                .map_err(|e| e.to_string())?;
            serde_json::to_value(paths).map_err(|e| e.to_string())
        }
        "discard_transfer" => {
            let args: DiscardArgs =
                serde_json::from_str(payload_json).map_err(|_| "接收任务信息无效".to_string())?;
            let engine = get_engine_arc()?;
            runtime()
                .block_on(engine.discard_received(&args.transfer_id, args.is_folder))
                .map_err(|e| e.to_string())?;
            Ok(json!({"discarded": true}))
        }
        "clear_history" => {
            get_engine_arc()?
                .clear_history()
                .map_err(|e| e.to_string())?;
            Ok(json!({"ok":true}))
        }
        "cancel_transfer" => {
            let tid = payload_json.trim().trim_matches('"');
            let guard = engine_slot().lock().unwrap();
            let eng = guard
                .as_ref()
                .ok_or_else(|| "ZTransfer engine not initialized".to_string())?;
            eng.cancel_transfer(tid);
            Ok(json!({ "cancelled": true }))
        }
        "revoke_qr_pairing" => {
            get_engine_arc()?.revoke_qr_pairing();
            Ok(json!({"ok":true}))
        }
        "hotspot_address" => {
            let args: HotspotAddressArgs =
                serde_json::from_str(payload_json).map_err(|_| "热点参数无效")?;
            let result = get_engine_arc()?.hotspot_address(&args.key, args.port, args.owner);
            Ok(json!(result.map(|v| v.to_string()).unwrap_or_default()))
        }
        "generate_qr_pairing" => {
            let args: GenerateQrArgs =
                serde_json::from_str(payload_json).map_err(|_| "二维码参数不正确".to_string())?;
            let eng = get_engine_arc()?;
            let offer = eng.generate_qr_pairing(args.ttl_secs, args.trust_long_term);
            serde_json::to_value(offer).map_err(|e| e.to_string())
        }
        "connect_via_qr" => {
            let args: ConnectViaQrArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad qr args: {e}"))?;
            // Release engine_slot mutex BEFORE blocking on network mTLS handshake!
            let eng = get_engine_arc()?;
            let paths: Vec<PathBuf> = args.paths.into_iter().map(PathBuf::from).collect();
            let res = runtime()
                .block_on(eng.connect_via_qr(&args.qr_uri, paths, args.trust_long_term))
                .map_err(|e| e.to_string())?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "start_connect_via_qr" => {
            let args: ConnectViaQrArgs =
                serde_json::from_str(payload_json).map_err(|e| format!("bad qr args: {e}"))?;
            let eng = get_engine_arc()?;
            let _rt = runtime().enter();
            let paths: Vec<PathBuf> = args.paths.into_iter().map(PathBuf::from).collect();
            let attempt_id = eng
                .start_connect_via_qr(args.qr_uri, paths, args.trust_long_term)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "attempt_id": attempt_id }))
        }
        other => Err(format!("unknown native command: {other}")),
    }
}

#[cfg(target_env = "ohos")]
mod ohos_napi_binding {
    use super::invoke_json;
    use std::ffi::{c_char, c_int, c_uint, c_void};
    use std::ptr;

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    pub struct NapiEnv(*mut c_void);

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    pub struct NapiValue(*mut c_void);

    #[repr(transparent)]
    #[derive(Clone, Copy)]
    pub struct NapiCallbackInfo(*mut c_void);

    type NapiCallback = extern "C" fn(NapiEnv, NapiCallbackInfo) -> NapiValue;

    #[repr(C)]
    struct NapiModule {
        nm_version: c_int,
        nm_flags: c_uint,
        nm_filename: *const c_char,
        nm_register_func: Option<extern "C" fn(NapiEnv, NapiValue) -> NapiValue>,
        nm_modname: *const c_char,
        nm_priv: *mut c_void,
        reserved: [*mut c_void; 4],
    }

    // SAFETY: NapiModule holds only static pointers registered once with OHOS N-API loader.
    unsafe impl Sync for NapiModule {}

    #[repr(C)]
    struct NapiPropertyDescriptor {
        utf8name: *const c_char,
        name: NapiValue,
        method: Option<NapiCallback>,
        getter: Option<NapiCallback>,
        setter: Option<NapiCallback>,
        value: NapiValue,
        attributes: c_uint,
        data: *mut c_void,
    }

    #[link(name = "ace_napi.z")]
    extern "C" {
        fn napi_module_register(module: *mut NapiModule);
        fn napi_define_properties(
            env: NapiEnv,
            object: NapiValue,
            property_count: usize,
            properties: *const NapiPropertyDescriptor,
        ) -> c_int;
        fn napi_get_cb_info(
            env: NapiEnv,
            cbinfo: NapiCallbackInfo,
            argc: *mut usize,
            argv: *mut NapiValue,
            this_arg: *mut NapiValue,
            data: *mut *mut c_void,
        ) -> c_int;
        fn napi_get_value_string_utf8(
            env: NapiEnv,
            value: NapiValue,
            buf: *mut c_char,
            bufsize: usize,
            result: *mut usize,
        ) -> c_int;
        fn napi_create_string_utf8(
            env: NapiEnv,
            str_ptr: *const c_char,
            length: usize,
            result: *mut NapiValue,
        ) -> c_int;
    }

    unsafe fn read_js_string(env: NapiEnv, val: NapiValue) -> String {
        let mut len: usize = 0;
        let rc = napi_get_value_string_utf8(env, val, ptr::null_mut(), 0, &mut len);
        if rc != 0 || len == 0 {
            return String::new();
        }
        let mut buf = vec![0u8; len + 1];
        let mut copied: usize = 0;
        let _ = napi_get_value_string_utf8(
            env,
            val,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut copied,
        );
        String::from_utf8_lossy(&buf[..copied]).into_owned()
    }

    unsafe fn make_js_string(env: NapiEnv, s: &str) -> NapiValue {
        let mut out = NapiValue(ptr::null_mut());
        let _ = napi_create_string_utf8(env, s.as_ptr().cast::<c_char>(), s.len(), &mut out);
        out
    }

    extern "C" fn js_invoke(env: NapiEnv, info: NapiCallbackInfo) -> NapiValue {
        unsafe {
            let mut argc: usize = 2;
            let mut argv = [NapiValue(ptr::null_mut()), NapiValue(ptr::null_mut())];
            let _ = napi_get_cb_info(
                env,
                info,
                &mut argc,
                argv.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let cmd = if argc >= 1 {
                read_js_string(env, argv[0])
            } else {
                String::new()
            };
            let payload = if argc >= 2 {
                read_js_string(env, argv[1])
            } else {
                "{}".to_string()
            };
            let resp = invoke_json(&cmd, &payload);
            make_js_string(env, &resp)
        }
    }

    extern "C" fn init_exports(env: NapiEnv, exports: NapiValue) -> NapiValue {
        let props = [NapiPropertyDescriptor {
            utf8name: c"invoke".as_ptr(),
            name: NapiValue(ptr::null_mut()),
            method: Some(js_invoke),
            getter: None,
            setter: None,
            value: NapiValue(ptr::null_mut()),
            attributes: 0,
            data: ptr::null_mut(),
        }];
        unsafe {
            let _ = napi_define_properties(env, exports, props.len(), props.as_ptr());
        }
        exports
    }

    static mut ZTRANSFER_NAPI_MODULE: NapiModule = NapiModule {
        nm_version: 1,
        nm_flags: 0,
        nm_filename: ptr::null(),
        nm_register_func: Some(init_exports),
        nm_modname: c"ztransfer_napi".as_ptr(),
        nm_priv: ptr::null_mut(),
        reserved: [ptr::null_mut(); 4],
    };

    #[used]
    #[link_section = ".init_array"]
    static REGISTER_CONSTRUCTOR: extern "C" fn() = register_ztransfer_napi;

    extern "C" fn register_ztransfer_napi() {
        unsafe {
            napi_module_register(ptr::addr_of_mut!(ZTRANSFER_NAPI_MODULE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::invoke_json;

    #[test]
    fn test_unknown_command_returns_structured_json_error() {
        let out = invoke_json("nonexistent_cmd", "{}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("unknown"));
    }
}

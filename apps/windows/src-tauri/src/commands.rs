// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! IPC surface for the production LAN and QR workflow. The webview supplies
//! a device key. Its address, trust and identity come from a fresh snapshot.
use crate::{selection::pick_destination, DesktopState};
use tauri::{AppHandle, State};
use ztransfer_core::{
    discovery::VisibilityMode,
    engine::EngineStateSnapshot,
    qr_pair::{QrConnectResult, QrPairingOffer},
};

#[tauri::command]
pub(crate) async fn get_state(
    state: State<'_, DesktopState>,
    compact: Option<bool>,
) -> Result<EngineStateSnapshot, String> {
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        if compact.unwrap_or(false) {
            engine.home_snapshot()
        } else {
            engine.state_snapshot()
        }
    })
    .await
    .map_err(|_| "读取状态失败".into())
}

#[tauri::command]
pub(crate) fn set_visibility(state: State<'_, DesktopState>, mode: String) -> Result<(), String> {
    let value = VisibilityMode::parse(&mode).ok_or("未知的可见范围")?;
    state.engine()?.set_visibility(value);
    Ok(())
}

#[tauri::command]
pub(crate) fn set_nickname(state: State<'_, DesktopState>, nickname: String) -> Result<(), String> {
    let name = nickname.trim();
    if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
        return Err("请输入 1 到 32 个字符的设备名称".into());
    }
    state.engine()?.set_nickname(name.to_owned());
    Ok(())
}

#[tauri::command]
pub(crate) fn revoke_peer(
    state: State<'_, DesktopState>,
    fingerprint: String,
) -> Result<bool, String> {
    state
        .engine()?
        .revoke_peer(&fingerprint)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn disconnect_peer(
    state: State<'_, DesktopState>,
    fingerprint: String,
) -> Result<(), String> {
    state.engine()?.disconnect_peer(&fingerprint);
    Ok(())
}

#[tauri::command]
pub(crate) fn set_peer_auto_accept(
    state: State<'_, DesktopState>,
    fingerprint: String,
    auto_accept: bool,
) -> Result<(), String> {
    let snap = state.engine()?.home_snapshot();
    let peer = snap
        .trusted_peers
        .iter()
        .find(|p| p.fingerprint == fingerprint)
        .ok_or("请先建立长期信任")?;
    state
        .engine()?
        .set_peer_auto_accept(&fingerprint, auto_accept, peer.default_save_dir.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn generate_qr_pairing(
    state: State<'_, DesktopState>,
    trust_long_term: bool,
) -> Result<QrPairingOffer, String> {
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || engine.generate_qr_pairing(Some(120), trust_long_term))
        .await
        .map_err(|_| "二维码生成失败，请重试".to_owned())
}

#[tauri::command]
pub(crate) fn revoke_qr_pairing(state: State<'_, DesktopState>) -> Result<(), String> {
    state.engine()?.revoke_qr_pairing();
    Ok(())
}

#[tauri::command]
pub(crate) async fn connect_via_qr(
    state: State<'_, DesktopState>,
    qr_uri: String,
    trust_long_term: bool,
) -> Result<QrConnectResult, String> {
    state
        .engine()?
        .connect_via_qr(&qr_uri, Vec::new(), trust_long_term)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn submit_pairing_pin(
    state: State<'_, DesktopState>,
    session_id: String,
    pin: String,
    trust_long_term: bool,
) -> Result<(), String> {
    if pin.len() != 6 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err("请输入 6 位数字".into());
    }
    state
        .engine()?
        .submit_pairing_pin(&session_id, &pin, trust_long_term)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn reject_pairing(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<(), String> {
    state.engine()?.reject_pairing(&session_id);
    Ok(())
}

#[tauri::command]
pub(crate) fn cancel_outbound_pairing(state: State<'_, DesktopState>) -> Result<(), String> {
    state.engine()?.cancel_outbound_pairing();
    Ok(())
}

#[tauri::command]
pub(crate) async fn decide_incoming_transfer(
    app: AppHandle,
    state: State<'_, DesktopState>,
    request_id: String,
    accept: bool,
    save_as: bool,
) -> Result<bool, String> {
    let location = if accept && save_as {
        let Some(dir) = pick_destination(app, "本次另存到").await? else {
            return Ok(false);
        };
        Some(dir)
    } else {
        None
    };
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        if !engine
            .home_snapshot()
            .pending_incoming_transfers
            .iter()
            .any(|r| r.request_id == request_id)
        {
            return Err("该请求已过期或被取消".to_string());
        }
        engine.decide_incoming_transfer_with_dir(&request_id, accept, location);
        Ok(true)
    })
    .await
    .map_err(|_| "无法处理接收请求")?
}

struct Target {
    host: String,
    port: u16,
    nickname: String,
    fingerprint: Option<String>,
}
fn resolve_device(snapshot: EngineStateSnapshot, key: &str) -> Result<Target, String> {
    if let Some(peer) = snapshot
        .connected_peers
        .into_iter()
        .find(|p| key == format!("peer:{}", p.peer_fingerprint))
    {
        return Ok(Target {
            host: peer.host,
            port: peer.port,
            nickname: peer.nickname,
            fingerprint: Some(peer.peer_fingerprint),
        });
    }
    for d in snapshot.nearby_devices {
        let fp = d.trusted_fingerprint.filter(|_| d.trusted);
        let expected = fp
            .as_ref()
            .map(|p| format!("peer:{p}"))
            .unwrap_or_else(|| format!("near:{}", d.id));
        if key == expected {
            return Ok(Target {
                host: d.host,
                port: d.port,
                nickname: d.nickname,
                fingerprint: fp,
            });
        }
    }
    Err("设备已离线，请重新连接".into())
}

#[tauri::command]
pub(crate) async fn send_paths_to_device(
    state: State<'_, DesktopState>,
    device_key: String,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<String, String> {
    let inputs = state.selection.lock().unwrap().checked(paths)?;
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        let target = resolve_device(engine.home_snapshot(), &device_key)?;
        engine
            .start_send_paths(
                target.host,
                target.port,
                target.nickname,
                target.fingerprint,
                inputs,
                trust_long_term,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "无法加入发送队列")?
}

#[tauri::command]
pub(crate) fn pause_transfer(
    state: State<'_, DesktopState>,
    transfer_id: String,
) -> Result<(), String> {
    state
        .engine()?
        .pause_transfer(&transfer_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn resume_transfer(
    state: State<'_, DesktopState>,
    transfer_id: String,
) -> Result<(), String> {
    state
        .engine()?
        .resume_transfer(&transfer_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn cancel_transfer(
    state: State<'_, DesktopState>,
    transfer_id: String,
) -> Result<(), String> {
    state.engine()?.cancel_transfer(&transfer_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn discard_transfer(
    state: State<'_, DesktopState>,
    transfer_id: String,
    is_folder: bool,
) -> Result<(), String> {
    state
        .engine()?
        .discard_received(&transfer_id, is_folder)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn clear_history(state: State<'_, DesktopState>) -> Result<(), String> {
    state.engine()?.clear_history().map_err(|e| e.to_string())
}

/// The UI acknowledges its first successful native snapshot and render.
/// Normal sessions have no diagnostic sender and cannot exit via IPC.
#[tauri::command]
pub(crate) fn client_ready(state: State<'_, DesktopState>) {
    if let Some(ready) = &state.ready {
        let _ = ready.try_send(());
    }
}

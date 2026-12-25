// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! ZTransfer Windows Tauri v2 backend.
//! Zero-config local LAN discovery, BLE + Wi-Fi Direct router-less temporary networking,
//! 3-tier visibility, 6-digit PIN SPAKE2+mTLS pairing, native file/folder pickers and
//! OS-level drag-and-drop with 3-tier adaptive Zstd compression.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod radio;

use radio::ble_gatt::{
    initiate_windows_ble_send, refresh_windows_ble_beacon, reject_windows_ble_pairing,
    submit_windows_ble_pin,
};
use radio::send_queue::enqueue_ble_sequential_send;
use radio::{BleQueueTarget, ConnectedPeerInfo, DirectLinkUiStatus, WindowsRadioController};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{DragDropEvent, Emitter, Manager, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use ztransfer_core::discovery::{VisibilityMode, DEFAULT_DISCOVERY_PORT};
use ztransfer_core::engine::{EngineStateSnapshot, ZTransferEngine};

struct DesktopState {
    engine: Arc<ZTransferEngine>,
    radio: Arc<Mutex<WindowsRadioController>>,
    dropped_paths: Mutex<Vec<String>>,
    drag_hover: Mutex<bool>,
}

#[derive(Debug, Clone, Serialize)]
struct DragStateDelta {
    dropped_paths: Vec<String>,
    drag_hover: bool,
}

#[tauri::command]
fn get_state(state: State<'_, DesktopState>) -> EngineStateSnapshot {
    state.engine.state_snapshot()
}

#[tauri::command]
fn get_direct_link_status(state: State<'_, DesktopState>) -> DirectLinkUiStatus {
    state.radio.lock().unwrap().ui_status.clone()
}

#[tauri::command]
fn close_direct_link(state: State<'_, DesktopState>) -> bool {
    state.engine.stop_direct_pull_watcher();
    state.radio.lock().unwrap().close_session_network()
}

#[tauri::command]
fn disconnect_connected_peer(
    state: State<'_, DesktopState>,
    peer_fingerprint: String,
    transport: String,
) {
    if transport == "direct_wifi" {
        state.engine.stop_direct_pull_watcher();
        state.radio.lock().unwrap().close_session_network();
    } else {
        state
            .radio
            .lock()
            .unwrap()
            .remove_connected_peer(&peer_fingerprint);
    }
}

#[tauri::command]
fn send_paths_via_ble(
    state: State<'_, DesktopState>,
    ble_address: String,
    target_nickname: String,
    trusted_fp: Option<String>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("请先拖入或选择要发送的文件 / 文件夹".into());
    }
    initiate_windows_ble_send(
        state.radio.clone(),
        state.engine.clone(),
        ble_address,
        target_nickname,
        trusted_fp,
        paths,
        trust_long_term,
    )
}

#[tauri::command]
fn send_paths_via_ble_queue(
    state: State<'_, DesktopState>,
    targets: Vec<BleQueueTarget>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
    enqueue_ble_sequential_send(
        state.radio.clone(),
        state.engine.clone(),
        targets,
        paths,
        trust_long_term,
    )
}

#[tauri::command]
fn drain_drag_state(state: State<'_, DesktopState>) -> DragStateDelta {
    let dropped_paths = {
        let mut queue = state.dropped_paths.lock().unwrap();
        std::mem::take(&mut *queue)
    };
    let drag_hover = *state.drag_hover.lock().unwrap();
    DragStateDelta {
        dropped_paths,
        drag_hover,
    }
}

#[tauri::command]
async fn pick_files(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title("选择要发送的文件")
            .blocking_pick_files();
        let Some(items) = picked else {
            return Vec::new();
        };
        items
            .into_iter()
            .filter_map(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    })
    .await
    .map_err(|e| format!("打开文件选择器失败: {e}"))
}

#[tauri::command]
async fn pick_folders(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title("选择要发送的文件夹")
            .blocking_pick_folders();
        let Some(items) = picked else {
            return Vec::new();
        };
        items
            .into_iter()
            .filter_map(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    })
    .await
    .map_err(|e| format!("打开文件夹选择器失败: {e}"))
}

#[tauri::command]
async fn pick_receive_dir(
    app: tauri::AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择接收保存目录")
            .blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("打开目录选择器失败: {e}"))?;

    let Some(fp) = picked else {
        return Ok(None);
    };
    let dir = fp
        .into_path()
        .map_err(|e| format!("无效的保存目录路径: {e}"))?;
    let dir_str = dir.to_string_lossy().to_string();
    state
        .engine
        .set_receive_dir(dir)
        .map_err(|e| e.to_string())?;
    Ok(Some(dir_str))
}

#[tauri::command]
async fn pick_save_as_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择本次文件另存为目录")
            .blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("打开另存为目录选择器失败: {e}"))?;

    let Some(fp) = picked else {
        return Ok(None);
    };
    let dir = fp.into_path().map_err(|e| format!("无效的目录路径: {e}"))?;
    Ok(Some(dir.to_string_lossy().to_string()))
}

#[tauri::command]
fn set_visibility(state: State<'_, DesktopState>, mode: String) -> Result<(), String> {
    let parsed = VisibilityMode::parse(&mode).ok_or_else(|| format!("无效可见性模式: {mode}"))?;
    state.engine.set_visibility(parsed);
    refresh_windows_ble_beacon(&state.radio, &state.engine);
    Ok(())
}

#[tauri::command]
fn set_nickname(state: State<'_, DesktopState>, nickname: String) {
    state.engine.set_nickname(nickname);
    refresh_windows_ble_beacon(&state.radio, &state.engine);
}

#[tauri::command]
fn set_receive_dir(state: State<'_, DesktopState>, path: String) -> Result<u64, String> {
    state
        .engine
        .set_receive_dir(PathBuf::from(path))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn submit_pairing_pin(
    state: State<'_, DesktopState>,
    session_id: String,
    pin: String,
    trust_long_term: bool,
) -> Result<(), String> {
    if session_id.starts_with("ble-") {
        return submit_windows_ble_pin(
            state.radio.clone(),
            state.engine.clone(),
            &session_id,
            &pin,
            trust_long_term,
        );
    }
    state
        .engine
        .submit_pairing_pin(&session_id, &pin, trust_long_term)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn reject_pairing(state: State<'_, DesktopState>, session_id: String) {
    if session_id.starts_with("ble-") {
        reject_windows_ble_pairing(&state.radio, &state.engine, &session_id);
    } else {
        state.engine.reject_pairing(&session_id);
    }
}

#[tauri::command]
fn cancel_outbound_pairing(state: State<'_, DesktopState>) {
    state.engine.cancel_outbound_pairing();
    state.engine.stop_direct_pull_watcher();
    state.radio.lock().unwrap().close_session_network();
    refresh_windows_ble_beacon(&state.radio, &state.engine);
}

#[tauri::command]
fn decide_incoming_transfer(
    state: State<'_, DesktopState>,
    request_id: String,
    accept: bool,
    save_dir: Option<String>,
) {
    state.engine.decide_incoming_transfer_with_dir(
        &request_id,
        accept,
        save_dir.filter(|s| !s.trim().is_empty()).map(PathBuf::from),
    );
}

#[tauri::command]
fn set_peer_auto_accept(
    state: State<'_, DesktopState>,
    fingerprint: String,
    auto_accept: bool,
    default_save_dir: Option<String>,
) -> Result<(), String> {
    state
        .engine
        .set_peer_auto_accept(&fingerprint, auto_accept, default_save_dir.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn revoke_peer(state: State<'_, DesktopState>, fingerprint: String) -> Result<bool, String> {
    state
        .engine
        .revoke_peer(&fingerprint)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn send_paths_to_device(
    state: State<'_, DesktopState>,
    host: String,
    port: u16,
    target_nickname: String,
    trusted_fp: Option<String>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<String, String> {
    let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let res = state
        .engine
        .start_send_paths(
            host.clone(),
            port,
            target_nickname.clone(),
            trusted_fp.clone(),
            path_bufs,
            trust_long_term,
        )
        .map_err(|e| e.to_string())?;
    // Move LAN peer into「已连接设备」list once a transfer is established so it is deduplicated cleanly.
    {
        let mut r = state.radio.lock().unwrap();
        let already_direct = r
            .ui_status
            .connected_peers
            .iter()
            .any(|p| p.transport == "direct_wifi" && p.host == host && p.port == port);
        if !already_direct {
            r.upsert_connected_peer(ConnectedPeerInfo {
                peer_fingerprint: trusted_fp.unwrap_or_else(|| format!("lan:{host}:{port}")),
                nickname: target_nickname,
                transport: "lan".into(),
                host,
                port,
                ssid: String::new(),
                ble_address: None,
            });
        }
    }
    Ok(res)
}

#[tauri::command]
fn cancel_transfer(state: State<'_, DesktopState>, transfer_id: String) {
    state.engine.cancel_transfer(&transfer_id);
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ZTransfer")
}

fn default_downloads_dir(data_dir: &std::path::Path) -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join("Downloads").join("ZTransfer"))
        .unwrap_or_else(|| data_dir.join("Downloads"))
}

fn default_device_nickname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "我的 Windows 电脑".to_string())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let data_dir = default_data_dir();
    let receive_dir = default_downloads_dir(&data_dir);
    let nickname = default_device_nickname();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build Tokio runtime");

    let engine = Arc::new(
        rt.block_on(ZTransferEngine::start(
            data_dir,
            receive_dir,
            nickname,
            DEFAULT_DISCOVERY_PORT,
        ))
        .expect("failed to start ZTransferEngine"),
    );

    let radio = Arc::new(Mutex::new(WindowsRadioController::default()));
    WindowsRadioController::start_ble_services(radio.clone(), engine.clone());

    // Keep runtime alive for background server, discovery, and transfer tasks.
    let _rt_guard = rt.enter();
    std::mem::forget(rt);

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(DesktopState {
            engine,
            radio,
            dropped_paths: Mutex::new(Vec::new()),
            drag_hover: Mutex::new(false),
        })
        .on_window_event(|window, event| match event {
            WindowEvent::DragDrop(drag_event) => {
                let state = window.state::<DesktopState>();
                match drag_event {
                    DragDropEvent::Enter { .. } => {
                        *state.drag_hover.lock().unwrap() = true;
                        let _ = window.emit("ztransfer-drag-hover", true);
                    }
                    DragDropEvent::Leave => {
                        *state.drag_hover.lock().unwrap() = false;
                        let _ = window.emit("ztransfer-drag-hover", false);
                    }
                    DragDropEvent::Drop { paths, .. } => {
                        *state.drag_hover.lock().unwrap() = false;
                        let str_paths: Vec<String> = paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                        if !str_paths.is_empty() {
                            state
                                .dropped_paths
                                .lock()
                                .unwrap()
                                .extend(str_paths.iter().cloned());
                            let _ = window.emit("ztransfer-drag-drop", &str_paths);
                        }
                        let _ = window.emit("ztransfer-drag-hover", false);
                    }
                    _ => {}
                }
            }
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed => {
                let state = window.state::<DesktopState>();
                state.engine.stop_direct_pull_watcher();
                state.radio.lock().unwrap().close_session_network();
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            get_direct_link_status,
            close_direct_link,
            disconnect_connected_peer,
            send_paths_via_ble,
            send_paths_via_ble_queue,
            drain_drag_state,
            pick_files,
            pick_folders,
            pick_receive_dir,
            pick_save_as_dir,
            set_visibility,
            set_nickname,
            set_receive_dir,
            submit_pairing_pin,
            reject_pairing,
            cancel_outbound_pairing,
            decide_incoming_transfer,
            set_peer_auto_accept,
            revoke_peer,
            send_paths_to_device,
            cancel_transfer,
        ])
        .run(tauri::generate_context!())
        .expect("error running ZTransfer Windows application");
}

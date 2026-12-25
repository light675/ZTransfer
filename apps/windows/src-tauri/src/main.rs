// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! ZTransfer v0.2 Windows Tauri v2 backend.
//! Zero-config local LAN discovery, 3-tier visibility, 6-digit PIN SPAKE2+mTLS pairing,
//! drag-and-drop file/folder transfers with 3-tier adaptive Zstd compression.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod windows_radio;

use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;
use ztransfer_core::discovery::{VisibilityMode, DEFAULT_DISCOVERY_PORT};
use ztransfer_core::engine::{EngineStateSnapshot, ZTransferEngine};

struct DesktopState {
    engine: Arc<ZTransferEngine>,
}

#[tauri::command]
fn get_state(state: State<'_, DesktopState>) -> EngineStateSnapshot {
    state.engine.state_snapshot()
}

#[tauri::command]
fn set_visibility(state: State<'_, DesktopState>, mode: String) -> Result<(), String> {
    let parsed = VisibilityMode::parse(&mode)
        .ok_or_else(|| format!("无效可见性模式: {mode}"))?;
    state.engine.set_visibility(parsed);
    Ok(())
}

#[tauri::command]
fn set_nickname(state: State<'_, DesktopState>, nickname: String) {
    state.engine.set_nickname(nickname);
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
    state
        .engine
        .submit_pairing_pin(&session_id, &pin, trust_long_term)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn reject_pairing(state: State<'_, DesktopState>, session_id: String) {
    state.engine.reject_pairing(&session_id);
}

#[tauri::command]
fn decide_incoming_transfer(state: State<'_, DesktopState>, request_id: String, accept: bool) {
    state.engine.decide_incoming_transfer(&request_id, accept);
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
    state
        .engine
        .start_send_paths(
            host,
            port,
            target_nickname,
            trusted_fp,
            path_bufs,
            trust_long_term,
        )
        .map_err(|e| e.to_string())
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

    let engine = rt
        .block_on(ZTransferEngine::start(
            data_dir,
            receive_dir,
            nickname,
            DEFAULT_DISCOVERY_PORT,
        ))
        .expect("failed to start ZTransferEngine");

    // Keep runtime alive for background server, discovery, and transfer tasks.
    let _rt_guard = rt.enter();
    std::mem::forget(rt);

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(DesktopState {
            engine: Arc::new(engine),
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            set_visibility,
            set_nickname,
            set_receive_dir,
            submit_pairing_pin,
            reject_pairing,
            decide_incoming_transfer,
            set_peer_auto_accept,
            revoke_peer,
            send_paths_to_device,
            cancel_transfer,
        ])
        .run(tauri::generate_context!())
        .expect("error running ZTransfer Windows application");
}

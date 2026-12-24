// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! ZTransfer Windows Tauri v2 backend.
//! Delegates all crypto, mTLS, chunked storage, SQLite WAL persistence, and
//! path safety directly to `ztransfer-core`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod windows_radio;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::State;
use uuid::Uuid;
use windows_radio::{TemporaryApInfo, WindowsRadioController};
use ztransfer_core::ble::{NetworkHint, NetworkHintKind, PairingBootstrap};
use ztransfer_core::crypto::{derive_session_secret, now_unix_secs, DeviceIdentity};
use ztransfer_core::fault::FaultInjector;
use ztransfer_core::network::{LinkDecision, NetworkCapabilities};
use ztransfer_core::protocol::{
    FileManifest, TransferStatus, DEFAULT_CHUNK_SIZE, PROTOCOL_VERSION,
};
use ztransfer_core::server::{start_server, AcceptPolicy, RunningServer, ServerConfig};
use ztransfer_core::storage::{available_disk_space, build_file_manifest, compute_file_sha256};
use ztransfer_core::store::{PairedPeer, PullOfferRecord, StateStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdentityInfo {
    fingerprint: String,
    display_name: String,
    receive_dir: String,
    free_space_bytes: u64,
    listening_addr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingIncomingRequest {
    request_id: String,
    peer_fingerprint: String,
    relative_path: String,
    size_bytes: u64,
    chunk_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TransferView {
    transfer_id: String,
    direction: String,
    peer_fingerprint: String,
    relative_path: String,
    size_bytes: u64,
    committed_bytes: u64,
    status: TransferStatus,
    final_path: Option<String>,
    last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairingQrOutput {
    session_id: String,
    pairing_nonce: String,
    expires_at_unix: i64,
    qr_uri: String,
    fingerprint: String,
}

struct AppState {
    identity: DeviceIdentity,
    store: StateStore,
    receive_dir: Mutex<PathBuf>,
    running_server: tokio::sync::Mutex<Option<RunningServer>>,
    listening_addr: Mutex<Option<String>>,
    radio: Mutex<WindowsRadioController>,
    /// Pre-approved incoming transfer keys (`peer_fp:file_version_hash`) confirmed by user in UI.
    approved_manifests: Arc<Mutex<HashMap<String, bool>>>,
    pending_requests: Arc<Mutex<Vec<PendingIncomingRequest>>>,
}

#[tauri::command]
fn get_identity_info(state: State<'_, AppState>) -> Result<IdentityInfo, String> {
    let recv = state.receive_dir.lock().unwrap().clone();
    let free_space_bytes = available_disk_space(&recv).unwrap_or(0);
    let listening_addr = state.listening_addr.lock().unwrap().clone();
    Ok(IdentityInfo {
        fingerprint: state.identity.fingerprint.clone(),
        display_name: state.identity.display_name.clone(),
        receive_dir: recv.to_string_lossy().to_string(),
        free_space_bytes,
        listening_addr,
    })
}

#[tauri::command]
fn set_receive_dir(state: State<'_, AppState>, path: String) -> Result<u64, String> {
    let p = PathBuf::from(&path);
    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    let free = available_disk_space(&p).map_err(|e| e.to_string())?;
    *state.receive_dir.lock().unwrap() = p;
    Ok(free)
}

#[tauri::command]
fn generate_pairing_qr(
    state: State<'_, AppState>,
    listen_host: String,
    listen_port: u16,
    ttl_secs: i64,
) -> Result<PairingQrOutput, String> {
    let mut nonce_bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let pairing_nonce = hex::encode(nonce_bytes);
    let session_id = Uuid::new_v4().to_string();
    let expires_at_unix = now_unix_secs() + ttl_secs.clamp(30, 600);

    let bootstrap = PairingBootstrap {
        version: PROTOCOL_VERSION,
        session_id: session_id.clone(),
        peer_fingerprint: state.identity.fingerprint.clone(),
        display_label: state.identity.display_name.clone(),
        pairing_nonce: pairing_nonce.clone(),
        expires_at_unix,
        network_hints: vec![NetworkHint {
            kind: NetworkHintKind::LanIpv4,
            host: listen_host,
            port: listen_port,
            ssid: None,
            interface_name: None,
        }],
    };
    let qr_uri = bootstrap.to_qr_uri().map_err(|e| e.to_string())?;
    Ok(PairingQrOutput {
        session_id,
        pairing_nonce,
        expires_at_unix,
        qr_uri,
        fingerprint: state.identity.fingerprint.clone(),
    })
}

#[tauri::command]
fn confirm_pair_peer(
    state: State<'_, AppState>,
    peer_fingerprint: String,
    peer_name: String,
    session_id: String,
    pairing_nonce: String,
) -> Result<(), String> {
    let secret = derive_session_secret(
        &pairing_nonce,
        &session_id,
        &state.identity.fingerprint,
        &peer_fingerprint,
    );
    state
        .store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint,
            display_name: peer_name,
            session_id,
            session_secret: secret,
            paired_at: now_unix_secs(),
        })
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn plan_network_link(
    state: State<'_, AppState>,
    cap: NetworkCapabilities,
) -> Result<LinkDecision, String> {
    Ok(state.radio.lock().unwrap().plan_link(&cap))
}

#[tauri::command]
fn start_temporary_ap(
    state: State<'_, AppState>,
    listen_port: u16,
    user_confirmed: bool,
    existing_hotspot_active: bool,
) -> Result<TemporaryApInfo, String> {
    state.radio.lock().unwrap().start_wifi_direct_legacy_ap(
        listen_port,
        user_confirmed,
        existing_hotspot_active,
    )
}

#[tauri::command]
async fn start_listener(state: State<'_, AppState>, bind_addr: String) -> Result<String, String> {
    let addr: SocketAddr = bind_addr
        .parse()
        .map_err(|e| format!("invalid bind address '{bind_addr}': {e}"))?;
    let recv_dir = state.receive_dir.lock().unwrap().clone();

    let approved = state.approved_manifests.clone();
    let pending = state.pending_requests.clone();
    let policy = AcceptPolicy::Callback(Arc::new(move |manifest: &FileManifest, peer_fp: &str| {
        let key = format!("{peer_fp}:{}", manifest.file_version_hash);
        if let Some(&allowed) = approved.lock().unwrap().get(&key) {
            return if allowed {
                Ok(())
            } else {
                Err("receiver declined transfer".into())
            };
        }
        let mut q = pending.lock().unwrap();
        if !q.iter().any(|r| r.request_id == key) {
            q.push(PendingIncomingRequest {
                request_id: key,
                peer_fingerprint: peer_fp.to_string(),
                relative_path: manifest.relative_path.clone(),
                size_bytes: manifest.size_bytes,
                chunk_size: manifest.chunk_size,
            });
        }
        Err("awaiting receiver confirmation in desktop UI".into())
    }));

    let mut guard = state.running_server.lock().await;
    if let Some(old) = guard.take() {
        old.shutdown().await;
    }

    let running = start_server(ServerConfig {
        bind_addr: addr,
        receive_dir: recv_dir,
        identity: state.identity.clone(),
        store: state.store.clone(),
        accept_policy: policy,
        fault_injector: FaultInjector::none(),
    })
    .await
    .map_err(|e| e.to_string())?;

    let bound_str = running.local_addr.to_string();
    *guard = Some(running);
    *state.listening_addr.lock().unwrap() = Some(bound_str.clone());
    Ok(bound_str)
}

#[tauri::command]
fn list_pending_requests(state: State<'_, AppState>) -> Vec<PendingIncomingRequest> {
    state.pending_requests.lock().unwrap().clone()
}

#[tauri::command]
fn decide_incoming_request(state: State<'_, AppState>, request_id: String, accept: bool) {
    state
        .approved_manifests
        .lock()
        .unwrap()
        .insert(request_id.clone(), accept);
    state
        .pending_requests
        .lock()
        .unwrap()
        .retain(|r| r.request_id != request_id);
}

#[tauri::command]
fn offer_file_for_pull(
    state: State<'_, AppState>,
    peer_fingerprint: String,
    source_path: String,
    relative_path: String,
) -> Result<String, String> {
    let src = PathBuf::from(&source_path);
    let manifest =
        build_file_manifest(&src, &relative_path, DEFAULT_CHUNK_SIZE).map_err(|e| e.to_string())?;
    let (_, full_sha) = compute_file_sha256(&src).map_err(|e| e.to_string())?;
    let transfer_id = Uuid::new_v4().to_string();
    state
        .store
        .create_pull_offer(&PullOfferRecord {
            transfer_id: transfer_id.clone(),
            sender_fingerprint: state.identity.fingerprint.clone(),
            receiver_fingerprint: peer_fingerprint,
            source_path: src,
            manifest,
            expected_file_sha256: full_sha,
            status: TransferStatus::Proposed,
        })
        .map_err(|e| e.to_string())?;
    Ok(transfer_id)
}

#[tauri::command]
fn list_transfers(state: State<'_, AppState>) -> Result<Vec<TransferView>, String> {
    let recs = state.store.list_transfers().map_err(|e| e.to_string())?;
    Ok(recs
        .into_iter()
        .map(|r| TransferView {
            transfer_id: r.transfer_id,
            direction: r.direction.as_str().to_string(),
            peer_fingerprint: r.peer_fingerprint,
            relative_path: r.manifest.relative_path,
            size_bytes: r.manifest.size_bytes,
            committed_bytes: r.committed_bytes,
            status: r.status,
            final_path: r.final_path,
            last_error: r.last_error,
        })
        .collect())
}

#[tauri::command]
fn close_temporary_network(state: State<'_, AppState>) -> bool {
    state.radio.lock().unwrap().close_session_network()
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ZTransfer")
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let data_dir = default_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let identity = DeviceIdentity::load_or_generate(
        &data_dir.join("identity.json"),
        "ZTransfer Windows PC",
    )
    .expect("failed to initialize ZTransfer Windows identity");
    let store = StateStore::open(&data_dir.join("state.db"))
        .expect("failed to open ZTransfer SQLite state store");
    let receive_dir = data_dir.join("Downloads");
    let _ = std::fs::create_dir_all(&receive_dir);

    let app_state = AppState {
        identity,
        store,
        receive_dir: Mutex::new(receive_dir),
        running_server: tokio::sync::Mutex::new(None),
        listening_addr: Mutex::new(None),
        radio: Mutex::new(WindowsRadioController::default()),
        approved_manifests: Arc::new(Mutex::new(HashMap::new())),
        pending_requests: Arc::new(Mutex::new(Vec::new())),
    };

    tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            get_identity_info,
            set_receive_dir,
            generate_pairing_qr,
            confirm_pair_peer,
            plan_network_link,
            start_temporary_ap,
            start_listener,
            list_pending_requests,
            decide_incoming_request,
            offer_file_for_pull,
            list_transfers,
            close_temporary_network,
        ])
        .run(tauri::generate_context!())
        .expect("error running ZTransfer Windows application");
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Unified high-level `ZTransferEngine` facade shared by BOTH Windows (Tauri) and
//! HarmonyOS (Rust N-API `.so`). Zero duplicated protocol or UI-state logic.

use crate::client::{
    complete_pin_pairing, initiate_pin_pairing, PullOptions, TransferProgress, ZTransferClient,
};
use crate::compression::scan_transfer_inputs;
use crate::crypto::{now_unix_secs, DeviceIdentity};
use crate::direct_link::{
    build_ble_device_info, decode_ble_mfr_beacon, encode_ble_mfr_beacon_with_wakeup,
    evaluate_ble_peer, generate_temp_ap_identity, BleDeviceInfo, BleDiscoveredPeer,
    DirectApCredentials, DirectApRole, DirectLinkAction, DirectLinkCoordinator, DirectLinkPacket,
};
use crate::discovery::{
    DiscoveredDevice, LanDiscoveryService, VisibilityMode, DEFAULT_DISCOVERY_MCAST_ADDR,
};
use crate::error::{CoreError, Result};
use crate::fault::FaultInjector;
use crate::pake::{
    format_pin, generate_6_digit_pin, PendingPairingView, TransferPreview, PAIRING_PIN_TTL_SECS,
};
use crate::protocol::{ConflictPolicy, FileManifest, TransferStatus, DEFAULT_CHUNK_SIZE};
use crate::server::{start_server, AcceptPolicy, RunningServer, ServerConfig};
use crate::storage::{available_disk_space, build_file_manifest, compute_file_sha256};
use crate::store::{PullOfferRecord, StateStore};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone)]
enum IncomingDecision {
    Accept(Option<PathBuf>),
    Reject,
}

#[derive(Debug, Clone)]
struct PendingPullOffer {
    transfer_id: String,
    host: String,
    port: u16,
    peer_fp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedPeerView {
    pub fingerprint: String,
    pub fingerprint_short: String,
    pub nickname: String,
    pub trusted: bool,
    pub auto_accept: bool,
    pub default_save_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingIncomingTransferView {
    pub request_id: String,
    pub peer_fingerprint: String,
    pub peer_nickname: String,
    pub relative_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveOutboundPin {
    pub session_id: String,
    pub pin_display: String,
    pub target_nickname: String,
    pub expires_at_unix: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveTransferView {
    pub transfer_id: String,
    pub direction: String,
    pub title: String,
    pub committed_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: f64,
    pub compression_saved_bytes: u64,
    pub status: String,
    pub final_path: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStateSnapshot {
    pub nickname: String,
    pub visibility: VisibilityMode,
    pub listen_port: u16,
    pub receive_dir: String,
    pub free_space_bytes: u64,
    #[serde(default)]
    pub discovery_warning: Option<String>,
    pub nearby_devices: Vec<DiscoveredDevice>,
    #[serde(default)]
    pub ble_peers: Vec<BleDiscoveredPeer>,
    pub trusted_peers: Vec<TrustedPeerView>,
    pub pending_pairings: Vec<PendingPairingView>,
    pub pending_incoming_transfers: Vec<PendingIncomingTransferView>,
    pub active_outbound_pin: Option<ActiveOutboundPin>,
    pub transfers: Vec<LiveTransferView>,
}

pub struct ZTransferEngine {
    pub identity: DeviceIdentity,
    pub store: StateStore,
    rt_handle: tokio::runtime::Handle,
    receive_dir: Arc<RwLock<PathBuf>>,
    nickname: Arc<RwLock<String>>,
    server: RunningServer,
    discovery: LanDiscoveryService,
    pub direct_link: DirectLinkCoordinator,
    approved_manifests: Arc<Mutex<HashMap<String, IncomingDecision>>>,
    pending_incoming: Arc<Mutex<Vec<PendingIncomingTransferView>>>,
    pending_pull_offers: Arc<Mutex<HashMap<String, PendingPullOffer>>>,
    seen_pull_offers: Arc<Mutex<HashSet<String>>>,
    direct_pull_stop: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    active_outbound_pin: Arc<Mutex<Option<ActiveOutboundPin>>>,
    outbound_transfers: Arc<Mutex<HashMap<String, LiveTransferView>>>,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl ZTransferEngine {
    /// Boot a complete local ZTransfer node (identity + SQLite WAL + mTLS 1.3 server + LAN discovery).
    pub async fn start(
        data_dir: PathBuf,
        receive_dir: PathBuf,
        initial_nickname: String,
        discovery_port: u16,
    ) -> Result<Self> {
        std::fs::create_dir_all(&data_dir).map_err(|e| {
            CoreError::Transport(format!("[step=mkdir_data] {}: {e}", data_dir.display()))
        })?;
        let store = StateStore::open(&data_dir.join("state.db"))
            .map_err(|e| CoreError::Transport(format!("[step=sqlite] {e}")))?;

        // Restore user-persisted default receive directory (if explicitly configured earlier).
        let effective_receive_dir = match store.get_setting("receive_dir").ok().flatten() {
            Some(saved) if !saved.trim().is_empty() => {
                let p = PathBuf::from(&saved);
                if std::fs::create_dir_all(&p).is_ok() {
                    p
                } else {
                    receive_dir
                }
            }
            _ => receive_dir,
        };
        std::fs::create_dir_all(&effective_receive_dir).map_err(|e| {
            CoreError::Transport(format!(
                "[step=mkdir_recv] {}: {e}",
                effective_receive_dir.display()
            ))
        })?;

        let effective_nickname = match store.get_setting("nickname").ok().flatten() {
            Some(saved) if !saved.trim().is_empty() => saved,
            _ => initial_nickname,
        };
        let initial_visibility = match store.get_setting("visibility").ok().flatten().as_deref() {
            Some("trusted_only") => VisibilityMode::TrustedOnly,
            Some("invisible") => VisibilityMode::Invisible,
            _ => VisibilityMode::Everyone,
        };

        let mut identity =
            DeviceIdentity::load_or_generate(&data_dir.join("identity.json"), &effective_nickname)
                .map_err(|e| CoreError::Transport(format!("[step=identity] {e}")))?;
        identity.display_name = effective_nickname.clone();

        let receive_dir_arc = Arc::new(RwLock::new(effective_receive_dir.clone()));
        let nickname_arc = Arc::new(RwLock::new(effective_nickname.clone()));

        let approved_manifests = Arc::new(Mutex::new(HashMap::<String, IncomingDecision>::new()));
        let pending_incoming = Arc::new(Mutex::new(Vec::<PendingIncomingTransferView>::new()));
        let pending_pull_offers = Arc::new(Mutex::new(HashMap::<String, PendingPullOffer>::new()));
        let seen_pull_offers = Arc::new(Mutex::new(HashSet::<String>::new()));

        let app_clone = approved_manifests.clone();
        let pend_clone = pending_incoming.clone();
        let store_for_cb = store.clone();
        let policy = AcceptPolicy::CallbackWithDir(Arc::new(
            move |manifest: &FileManifest, peer_fp: &str| {
                let key = format!("{peer_fp}:{}", manifest.file_version_hash);
                if let Some(decision) = app_clone.lock().unwrap().get(&key).cloned() {
                    return match decision {
                        IncomingDecision::Accept(dir) => Ok(dir),
                        IncomingDecision::Reject => Err("接收方已拒绝此次传输".into()),
                    };
                }
                let peer_nick = store_for_cb
                    .get_paired_peer(peer_fp)
                    .ok()
                    .flatten()
                    .map(|p| p.display_name)
                    .unwrap_or_else(|| "附近设备".to_string());
                let mut q = pend_clone.lock().unwrap();
                if !q.iter().any(|r| r.request_id == key) {
                    q.push(PendingIncomingTransferView {
                        request_id: key,
                        peer_fingerprint: peer_fp.to_string(),
                        peer_nickname: peer_nick,
                        relative_path: manifest.relative_path.clone(),
                        size_bytes: manifest.size_bytes,
                    });
                }
                Err("等待接收方在界面确认接收".into())
            },
        ));

        let server = start_server(ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            receive_dir: effective_receive_dir,
            identity: identity.clone(),
            store: store.clone(),
            accept_policy: policy,
            fault_injector: FaultInjector::none(),
        })
        .await
        .map_err(|e| CoreError::Transport(format!("[step=mtls_server] {e}")))?;

        let listen_port = server.local_addr.port();
        let discovery = match LanDiscoveryService::start(
            discovery_port,
            DEFAULT_DISCOVERY_MCAST_ADDR,
            initial_visibility,
            effective_nickname.clone(),
            listen_port,
            store.clone(),
        )
        .await
        {
            Ok(svc) => svc,
            Err(err) => {
                tracing::warn!("LAN discovery UDP bind failed (degraded mode): {err}");
                LanDiscoveryService::inactive(
                    initial_visibility,
                    effective_nickname,
                    listen_port,
                    format!("UDP {discovery_port} 发现服务未启动: {err}"),
                )
            }
        };

        let direct_link = DirectLinkCoordinator::new(store.clone());

        Ok(Self {
            identity,
            store,
            rt_handle: tokio::runtime::Handle::current(),
            receive_dir: receive_dir_arc,
            nickname: nickname_arc,
            server,
            discovery,
            direct_link,
            approved_manifests,
            pending_incoming,
            pending_pull_offers,
            seen_pull_offers,
            direct_pull_stop: Arc::new(Mutex::new(None)),
            active_outbound_pin: Arc::new(Mutex::new(None)),
            outbound_transfers: Arc::new(Mutex::new(HashMap::new())),
            cancel_flags: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn listen_port(&self) -> u16 {
        self.server.local_addr.port()
    }

    pub fn set_visibility(&self, mode: VisibilityMode) {
        self.discovery.set_visibility(mode);
        let raw = match mode {
            VisibilityMode::Everyone => "everyone",
            VisibilityMode::TrustedOnly => "trusted_only",
            VisibilityMode::Invisible => "invisible",
        };
        let _ = self.store.set_setting("visibility", raw);
    }

    pub fn set_nickname(&self, name: String) {
        let trimmed = name.trim().to_string();
        if !trimmed.is_empty() {
            *self.nickname.write().unwrap() = trimmed.clone();
            self.discovery.set_nickname(trimmed.clone());
            self.server.set_nickname(trimmed.clone());
            let _ = self.store.set_setting("nickname", &trimmed);
        }
    }

    pub fn set_receive_dir(&self, dir: PathBuf) -> Result<u64> {
        std::fs::create_dir_all(&dir)?;
        let free = available_disk_space(&dir)?;
        let dir_str = dir.to_string_lossy().to_string();
        *self.receive_dir.write().unwrap() = dir.clone();
        self.server.set_receive_dir(dir);
        let _ = self.store.set_setting("receive_dir", &dir_str);
        Ok(free)
    }

    pub fn submit_pairing_pin(
        &self,
        session_id: &str,
        pin: &str,
        trust_long_term: bool,
    ) -> Result<()> {
        self.server.pairing.submit_user_pin(
            session_id,
            pin,
            &self.identity.fingerprint,
            trust_long_term,
        )
    }

    pub fn reject_pairing(&self, session_id: &str) {
        self.server.pairing.reject_pairing(session_id);
        self.direct_link.reject_inbound_ble_pairing(session_id);
    }

    pub fn cancel_outbound_pairing(&self) {
        let sid = self
            .active_outbound_pin
            .lock()
            .unwrap()
            .take()
            .map(|p| p.session_id);
        if let Some(session_id) = sid {
            self.direct_link.cancel_outbound_ble_pairing(&session_id);
        }
    }

    pub fn decide_incoming_transfer(&self, request_id: &str, accept: bool) {
        self.decide_incoming_transfer_with_dir(request_id, accept, None);
    }

    pub fn decide_incoming_transfer_with_dir(
        &self,
        request_id: &str,
        accept: bool,
        save_dir: Option<PathBuf>,
    ) {
        self.pending_incoming
            .lock()
            .unwrap()
            .retain(|r| r.request_id != request_id);

        if let Some(pull) = self.pending_pull_offers.lock().unwrap().remove(request_id) {
            let target_dir = save_dir.unwrap_or_else(|| self.receive_dir.read().unwrap().clone());
            self.spawn_pull_decision(pull, accept, target_dir);
            return;
        }

        let decision = if accept {
            IncomingDecision::Accept(save_dir)
        } else {
            IncomingDecision::Reject
        };
        self.approved_manifests
            .lock()
            .unwrap()
            .insert(request_id.to_string(), decision);
    }

    /// Publish local files/folders as mTLS-authenticated Pull Offers for `receiver_fp`.
    /// Used when the P2P AP host (e.g. HarmonyOS `192.168.49.1`) sends to a peer behind a
    /// strict inbound firewall (e.g. Windows Public Network Firewall): the peer connects
    /// outbound and pulls every file with full SHA-256 verification.
    pub fn publish_pull_offers(&self, receiver_fp: String, paths: Vec<PathBuf>) -> Result<String> {
        if paths.is_empty() {
            return Err(CoreError::InvalidPath("请至少选择一个文件或文件夹".into()));
        }
        let prep_id = format!("prep-{}", Uuid::new_v4());
        let title = if paths.len() == 1 {
            paths[0]
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("待发送文件")
                .to_string()
        } else {
            format!("{} 个项目", paths.len())
        };
        self.outbound_transfers.lock().unwrap().insert(
            prep_id.clone(),
            LiveTransferView {
                transfer_id: prep_id.clone(),
                direction: "upload".into(),
                title,
                committed_bytes: 0,
                total_bytes: 0,
                bytes_per_sec: 0.0,
                compression_saved_bytes: 0,
                status: "preparing".into(),
                final_path: None,
                last_error: None,
            },
        );

        let sender_fp = self.identity.fingerprint.clone();
        let store = self.store.clone();
        let out_map = self.outbound_transfers.clone();
        let pid = prep_id.clone();

        self.rt_handle.spawn(async move {
            let res = tokio::task::spawn_blocking(move || -> Result<()> {
                let scanned = scan_transfer_inputs(&paths)?;
                let all_files = scanned
                    .large_files
                    .into_iter()
                    .chain(scanned.small_file_bundles.into_iter().flatten());
                for file in all_files {
                    let manifest = build_file_manifest(
                        &file.source_path,
                        &file.relative_path,
                        DEFAULT_CHUNK_SIZE,
                    )?;
                    let (_, expected_sha) = compute_file_sha256(&file.source_path)?;
                    let offer = PullOfferRecord {
                        transfer_id: Uuid::new_v4().to_string(),
                        sender_fingerprint: sender_fp.clone(),
                        receiver_fingerprint: receiver_fp.clone(),
                        source_path: file.source_path,
                        manifest,
                        expected_file_sha256: expected_sha,
                        status: TransferStatus::Proposed,
                    };
                    store.create_pull_offer(&offer)?;
                }
                Ok(())
            })
            .await;

            match res {
                Ok(Ok(())) => {
                    out_map.lock().unwrap().remove(&pid);
                }
                Ok(Err(e)) => {
                    if let Some(v) = out_map.lock().unwrap().get_mut(&pid) {
                        v.status = "failed".into();
                        v.last_error = Some(e.to_string());
                    }
                }
                Err(e) => {
                    if let Some(v) = out_map.lock().unwrap().get_mut(&pid) {
                        v.status = "failed".into();
                        v.last_error = Some(format!("准备发送任务失败: {e}"));
                    }
                }
            }
        });

        Ok(prep_id)
    }

    /// Start an outbound background poller against a connected direct-link peer (`host:port`)
    /// so files offered by the peer are pulled outbound (bypassing Windows Public Firewall).
    pub fn start_direct_pull_watcher(
        &self,
        host: String,
        port: u16,
        peer_fp: String,
        peer_nickname: String,
    ) {
        self.stop_direct_pull_watcher();
        let stop = Arc::new(AtomicBool::new(false));
        *self.direct_pull_stop.lock().unwrap() = Some(stop.clone());

        let identity = self.identity.clone();
        let store = self.store.clone();
        let discovery_devices = self.discovery.devices_handle();
        let receive_dir = self.receive_dir.clone();
        let pending_incoming = self.pending_incoming.clone();
        let pending_pull_offers = self.pending_pull_offers.clone();
        let seen_pull_offers = self.seen_pull_offers.clone();
        let cancel_flags = self.cancel_flags.clone();

        self.rt_handle.spawn(async move {
            let mut last_err_log = String::new();
            while !stop.load(Ordering::SeqCst) {
                // Build candidate addresses: primary AP gateway IP + any LAN-discovered IP for this peer.
                let mut candidates: Vec<SocketAddr> = Vec::new();
                if let Ok(a) = format!("{host}:{port}").parse::<SocketAddr>() {
                    candidates.push(a);
                }
                let lan_devs: Vec<DiscoveredDevice> = discovery_devices
                    .lock()
                    .unwrap()
                    .values()
                    .cloned()
                    .collect();
                for dev in lan_devs {
                    if dev.trusted_fingerprint.as_deref() == Some(peer_fp.as_str())
                        || dev.port == port
                    {
                        if let Ok(a) = format!("{}:{}", dev.host, dev.port).parse::<SocketAddr>() {
                            if !candidates.contains(&a) {
                                candidates.push(a);
                            }
                        }
                    }
                }

                if let Ok(Some(peer)) = store.get_paired_peer(&peer_fp) {
                    for addr in candidates {
                        let Ok(client) = ZTransferClient::new(
                            addr,
                            identity.clone(),
                            peer.peer_fingerprint.clone(),
                            peer.session_secret,
                        ) else {
                            continue;
                        };
                        match client.list_offers().await {
                            Ok(offers) => {
                                if !last_err_log.is_empty() {
                                    last_err_log.clear();
                                    tracing::info!(%addr, count = offers.len(), "direct pull watcher connected");
                                }
                                for offer in offers {
                                    if offer.status != TransferStatus::Proposed {
                                        continue;
                                    }
                                    let req_id = format!("pull:{}", offer.transfer_id);
                                    {
                                        let mut seen = seen_pull_offers.lock().unwrap();
                                        if seen.contains(&req_id) {
                                            continue;
                                        }
                                        seen.insert(req_id.clone());
                                    }
                                    if peer.trusted && peer.auto_accept {
                                        let target_dir = peer
                                            .default_save_dir
                                            .as_deref()
                                            .filter(|s| !s.trim().is_empty())
                                            .map(PathBuf::from)
                                            .unwrap_or_else(|| receive_dir.read().unwrap().clone());
                                        spawn_pull_execution(
                                            client.clone(),
                                            store.clone(),
                                            cancel_flags.clone(),
                                            offer.transfer_id.clone(),
                                            target_dir,
                                        );
                                    } else {
                                        pending_pull_offers.lock().unwrap().insert(
                                            req_id.clone(),
                                            PendingPullOffer {
                                                transfer_id: offer.transfer_id.clone(),
                                                host: addr.ip().to_string(),
                                                port: addr.port(),
                                                peer_fp: peer_fp.clone(),
                                            },
                                        );
                                        let mut q = pending_incoming.lock().unwrap();
                                        if !q.iter().any(|r| r.request_id == req_id) {
                                            q.push(PendingIncomingTransferView {
                                                request_id: req_id,
                                                peer_fingerprint: peer_fp.clone(),
                                                peer_nickname: peer_nickname.clone(),
                                                relative_path: offer.manifest.relative_path.clone(),
                                                size_bytes: offer.manifest.size_bytes,
                                            });
                                        }
                                    }
                                }
                                break;
                            }
                            Err(err) => {
                                let msg = format!("{addr}: {err}");
                                if msg != last_err_log {
                                    last_err_log = msg;
                                    tracing::debug!(%addr, %err, "direct pull watcher retry");
                                }
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(1200)).await;
            }
        });
    }

    pub fn stop_direct_pull_watcher(&self) {
        if let Some(prev) = self.direct_pull_stop.lock().unwrap().take() {
            prev.store(true, Ordering::SeqCst);
        }
    }

    fn spawn_pull_decision(&self, pull: PendingPullOffer, accept: bool, target_dir: PathBuf) {
        let identity = self.identity.clone();
        let store = self.store.clone();
        let cancel_flags = self.cancel_flags.clone();
        self.rt_handle.spawn(async move {
            let addr: SocketAddr = match format!("{}:{}", pull.host, pull.port).parse() {
                Ok(a) => a,
                Err(_) => return,
            };
            let peer = match store.get_paired_peer(&pull.peer_fp).ok().flatten() {
                Some(p) => p,
                None => return,
            };
            let client = match ZTransferClient::new(
                addr,
                identity,
                peer.peer_fingerprint,
                peer.session_secret,
            ) {
                Ok(c) => c,
                Err(_) => return,
            };
            if !accept {
                let _ = client
                    .respond_offer(&pull.transfer_id, false, Some("接收方已拒绝".into()))
                    .await;
                return;
            }
            spawn_pull_execution(client, store, cancel_flags, pull.transfer_id, target_dir);
        });
    }

    pub fn set_peer_auto_accept(
        &self,
        fingerprint: &str,
        auto_accept: bool,
        default_save_dir: Option<&str>,
    ) -> Result<()> {
        self.store
            .set_peer_auto_accept(fingerprint, auto_accept, default_save_dir)
    }

    pub fn revoke_peer(&self, fingerprint: &str) -> Result<bool> {
        self.store.revoke_peer(fingerprint)
    }

    pub fn ble_local_info(&self, can_host_ap: bool, can_join_ap: bool) -> Option<BleDeviceInfo> {
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let nick = self.nickname.read().unwrap().clone();
        build_ble_device_info(
            self.discovery.visibility(),
            self.discovery.ephemeral_id(),
            &nick,
            can_host_ap,
            can_join_ap,
            self.listen_port(),
            &peers,
            now_unix_secs(),
        )
    }

    pub fn ble_evaluate_and_record_peer(
        &self,
        info: &BleDeviceInfo,
        ble_address: &str,
        rssi_dbm: i16,
    ) -> Option<BleDiscoveredPeer> {
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let evaluated = evaluate_ble_peer(
            info,
            ble_address,
            rssi_dbm,
            self.discovery.ephemeral_id(),
            &peers,
            now_unix_secs(),
        )?;
        self.direct_link.upsert_ble_peer(evaluated.clone());
        Some(evaluated)
    }

    pub fn ble_mfr_beacon_bytes(&self, can_host_ap: bool, can_join_ap: bool) -> Option<Vec<u8>> {
        self.ble_mfr_beacon_bytes_with_wakeup(can_host_ap, can_join_ap, false)
    }

    pub fn ble_mfr_beacon_bytes_with_wakeup(
        &self,
        can_host_ap: bool,
        can_join_ap: bool,
        has_pending_offer: bool,
    ) -> Option<Vec<u8>> {
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let nick = self.nickname.read().unwrap().clone();
        encode_ble_mfr_beacon_with_wakeup(
            self.discovery.visibility(),
            self.discovery.ephemeral_id(),
            &nick,
            can_host_ap,
            can_join_ap,
            has_pending_offer,
            self.listen_port(),
            &peers,
            now_unix_secs(),
        )
    }

    pub fn ble_ingest_mfr_beacon(
        &self,
        mfr_bytes: &[u8],
        ble_address: &str,
        rssi_dbm: i16,
    ) -> Option<BleDiscoveredPeer> {
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let evaluated = decode_ble_mfr_beacon(
            mfr_bytes,
            ble_address,
            rssi_dbm,
            self.discovery.ephemeral_id(),
            &peers,
            now_unix_secs(),
        )?;
        self.direct_link.upsert_ble_peer(evaluated.clone());
        Some(evaluated)
    }

    pub fn ble_generate_temp_ap_credentials(
        &self,
        role: DirectApRole,
        host_ip: String,
    ) -> DirectApCredentials {
        let (ssid, passphrase) = generate_temp_ap_identity();
        self.direct_link.build_temp_creds(
            role,
            ssid,
            passphrase,
            host_ip,
            self.listen_port(),
            self.identity.fingerprint.clone(),
        )
    }

    pub fn ble_build_temp_ap_credentials(
        &self,
        role: DirectApRole,
        ssid: String,
        passphrase: String,
        host_ip: String,
    ) -> DirectApCredentials {
        self.direct_link.build_temp_creds(
            role,
            ssid,
            passphrase,
            host_ip,
            self.listen_port(),
            self.identity.fingerprint.clone(),
        )
    }

    pub fn ble_create_trusted_offer(
        &self,
        trusted_peer_fp: &str,
        hosted_creds: Option<DirectApCredentials>,
    ) -> Result<DirectLinkPacket> {
        self.direct_link
            .create_trusted_offer(trusted_peer_fp, hosted_creds)
    }

    /// Prepare a BLE 6-digit PIN offer WITHOUT showing the PIN banner yet; call
    /// `ble_activate_outbound_pin` only after the BLE GATT write succeeds so failed
    /// connects never leave a ghost PIN banner on screen.
    pub fn ble_prepare_pin_offer(
        &self,
        summary: String,
        file_count: u64,
        total_bytes: u64,
        hosted_creds: Option<DirectApCredentials>,
        trust_long_term: bool,
    ) -> Result<(String, String, DirectLinkPacket)> {
        let nick = self.nickname.read().unwrap().clone();
        let preview = TransferPreview {
            summary,
            file_count,
            total_bytes,
        };
        self.direct_link.start_pin_offer(
            &nick,
            &self.identity.fingerprint,
            preview,
            hosted_creds,
            trust_long_term,
            None,
        )
    }

    pub fn ble_activate_outbound_pin(
        &self,
        session_id: String,
        pin_display: String,
        target_nickname: String,
    ) {
        *self.active_outbound_pin.lock().unwrap() = Some(ActiveOutboundPin {
            session_id,
            pin_display,
            target_nickname,
            expires_at_unix: now_unix_secs() + PAIRING_PIN_TTL_SECS,
            status: "已送达对端，请在接收设备输入此 6 位配对码".into(),
        });
    }

    pub fn ble_start_pin_offer(
        &self,
        target_nickname: String,
        summary: String,
        file_count: u64,
        total_bytes: u64,
        hosted_creds: Option<DirectApCredentials>,
        trust_long_term: bool,
    ) -> Result<(String, String, DirectLinkPacket)> {
        let (sid, pin_disp, pkt) = self.ble_prepare_pin_offer(
            summary,
            file_count,
            total_bytes,
            hosted_creds,
            trust_long_term,
        )?;
        self.ble_activate_outbound_pin(sid.clone(), pin_disp.clone(), target_nickname);
        Ok((sid, pin_disp, pkt))
    }

    pub fn ble_clear_outbound_pin(&self) {
        *self.active_outbound_pin.lock().unwrap() = None;
    }

    pub fn ble_submit_receiver_pin(
        &self,
        session_id: &str,
        pin: &str,
        trust_long_term: bool,
        role_swap_creds: Option<DirectApCredentials>,
    ) -> Result<DirectLinkPacket> {
        let nick = self.nickname.read().unwrap().clone();
        self.direct_link.submit_receiver_ble_pin(
            session_id,
            pin,
            &nick,
            &self.identity.fingerprint,
            trust_long_term,
            role_swap_creds,
        )
    }

    pub fn ble_handle_packet(&self, packet: DirectLinkPacket) -> Result<DirectLinkAction> {
        let action = self.direct_link.handle_incoming_packet(packet)?;
        if matches!(
            action,
            DirectLinkAction::WaitOnHostedAp { .. }
                | DirectLinkAction::JoinPeerAp { .. }
                | DirectLinkAction::Failed { .. }
        ) {
            *self.active_outbound_pin.lock().unwrap() = None;
        }
        Ok(action)
    }

    pub fn cancel_transfer(&self, transfer_id: &str) {
        if let Some(flag) = self.cancel_flags.lock().unwrap().get(transfer_id) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Initiate sending files/folders to a discovered LAN device.
    /// - If `trusted_fp` is already paired in SQLite: sends directly over pinned mTLS (no PIN).
    /// - Otherwise: generates a 6-digit PIN, displays it in `active_outbound_pin`, waits for the
    ///   receiver to type the 6 digits (SPAKE2 + TLS 1.3 cert binding), and then streams the batch.
    pub fn start_send_paths(
        &self,
        host: String,
        port: u16,
        target_nickname: String,
        trusted_fp: Option<String>,
        paths: Vec<PathBuf>,
        trust_long_term: bool,
    ) -> Result<String> {
        if paths.is_empty() {
            return Err(CoreError::InvalidPath("请至少选择一个文件或文件夹".into()));
        }
        let addr: SocketAddr = format!("{host}:{port}")
            .parse()
            .map_err(|e| CoreError::Transport(format!("无效设备地址 {host}:{port}: {e}")))?;

        let batch_id = Uuid::new_v4().to_string();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_flags
            .lock()
            .unwrap()
            .insert(batch_id.clone(), cancel_flag.clone());

        let title = if paths.len() == 1 {
            paths[0]
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("传输任务")
                .to_string()
        } else {
            format!("{} 个项目", paths.len())
        };

        self.outbound_transfers.lock().unwrap().insert(
            batch_id.clone(),
            LiveTransferView {
                transfer_id: batch_id.clone(),
                direction: "upload".into(),
                title: title.clone(),
                committed_bytes: 0,
                total_bytes: 0,
                bytes_per_sec: 0.0,
                compression_saved_bytes: 0,
                status: "preparing".into(),
                final_path: None,
                last_error: None,
            },
        );

        let identity = self.identity.clone();
        let nickname = self.nickname.read().unwrap().clone();
        let store = self.store.clone();
        let pin_slot = self.active_outbound_pin.clone();
        let out_map = self.outbound_transfers.clone();
        let bid = batch_id.clone();

        self.rt_handle.spawn(async move {
            let run_res = async {
                let paths_for_scan = paths.clone();
                let scanned =
                    tokio::task::spawn_blocking(move || scan_transfer_inputs(&paths_for_scan))
                        .await
                        .map_err(|e| CoreError::Transport(format!("扫描失败: {e}")))??;

                if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                    v.total_bytes = scanned.total_bytes;
                }

                // Step 1: Resolve paired/trusted client OR run 6-digit PIN SPAKE2 pairing!
                let existing_peer = match &trusted_fp {
                    Some(fp) => store.get_paired_peer(fp)?,
                    None => None,
                };

                let client = if let Some(peer) = existing_peer {
                    ZTransferClient::new(
                        addr,
                        identity.clone(),
                        peer.peer_fingerprint,
                        peer.session_secret,
                    )?
                } else {
                    let pin = generate_6_digit_pin();
                    let pin_disp = format_pin(&pin);
                    let preview = TransferPreview {
                        summary: title.clone(),
                        file_count: scanned.total_files,
                        total_bytes: scanned.total_bytes,
                    };
                    let (pake, start_resp, observed_fp) =
                        initiate_pin_pairing(addr, &identity, &nickname, preview, Some(pin))
                            .await?;

                    *pin_slot.lock().unwrap() = Some(ActiveOutboundPin {
                        session_id: start_resp.session_id.clone(),
                        pin_display: pin_disp,
                        target_nickname: target_nickname.clone(),
                        expires_at_unix: now_unix_secs() + PAIRING_PIN_TTL_SECS,
                        status: "请在接收设备输入此 6 位配对码".into(),
                    });

                    if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                        v.status = "awaiting_pin".into();
                    }

                    let pair_res = complete_pin_pairing(
                        addr,
                        &identity,
                        pake,
                        &observed_fp,
                        Duration::from_secs(PAIRING_PIN_TTL_SECS as u64),
                        &store,
                        trust_long_term,
                    )
                    .await;
                    *pin_slot.lock().unwrap() = None;
                    let (cli, _) = pair_res?;
                    cli
                };

                if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                    v.status = "in_progress".into();
                }

                // Step 2: Upload files/folders with 3-tier adaptive compression & empty dir preservation.
                // If receiver requires manual confirmation, retry propose politely for up to 90s!
                let out_for_prog = out_map.clone();
                let bid_for_prog = bid.clone();
                let prog_cb = Arc::new(move |p: TransferProgress| {
                    if let Some(v) = out_for_prog.lock().unwrap().get_mut(&bid_for_prog) {
                        v.committed_bytes = p.committed_bytes.min(v.total_bytes.max(p.total_bytes));
                        v.bytes_per_sec = p.bytes_per_sec;
                    }
                });

                let mut wait_attempts = 0u32;
                let summary = loop {
                    match client
                        .upload_paths(
                            bid.clone(),
                            &paths,
                            DEFAULT_CHUNK_SIZE,
                            ConflictPolicy::Rename,
                            cancel_flag.clone(),
                            Some(prog_cb.clone()),
                        )
                        .await
                    {
                        Ok(s) => break s,
                        Err(CoreError::TransferRejected(msg))
                            if msg.contains("等待接收方") && wait_attempts < 90 =>
                        {
                            wait_attempts += 1;
                            if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                                v.status = "awaiting_accept".into();
                            }
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                        Err(e) => return Err(e),
                    }
                };

                if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                    v.committed_bytes = summary.total_bytes;
                    v.total_bytes = summary.total_bytes;
                    v.compression_saved_bytes = summary.compression_saved_bytes;
                    v.status = "completed".into();
                    v.final_path = summary.resolved_root_folder;
                }
                Ok::<(), CoreError>(())
            }
            .await;

            if let Err(err) = run_res {
                *pin_slot.lock().unwrap() = None;
                if let Some(v) = out_map.lock().unwrap().get_mut(&bid) {
                    v.status = "failed".into();
                    v.last_error = Some(err.to_string());
                }
            }
        });

        Ok(batch_id)
    }

    pub fn state_snapshot(&self) -> EngineStateSnapshot {
        let recv = self.receive_dir.read().unwrap().clone();
        let free = available_disk_space(&recv).unwrap_or(0);
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let trusted_peers = peers
            .into_iter()
            .filter(|p| p.trusted)
            .map(|p| TrustedPeerView {
                fingerprint_short: p.peer_fingerprint.chars().take(12).collect(),
                fingerprint: p.peer_fingerprint,
                nickname: p.display_name,
                trusted: p.trusted,
                auto_accept: p.auto_accept,
                default_save_dir: p.default_save_dir,
            })
            .collect();

        let mut transfers: Vec<LiveTransferView> = self
            .outbound_transfers
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();

        for offer in self.store.list_all_pull_offers().unwrap_or_default() {
            let committed = if offer.status == TransferStatus::Completed {
                offer.manifest.size_bytes
            } else {
                0
            };
            transfers.push(LiveTransferView {
                transfer_id: offer.transfer_id,
                direction: "upload".into(),
                title: offer.manifest.relative_path,
                committed_bytes: committed,
                total_bytes: offer.manifest.size_bytes,
                bytes_per_sec: 0.0,
                compression_saved_bytes: 0,
                status: offer.status.as_str().to_string(),
                final_path: None,
                last_error: None,
            });
        }

        for rec in self.store.list_transfers().unwrap_or_default() {
            transfers.push(LiveTransferView {
                transfer_id: rec.transfer_id,
                direction: "receive".into(),
                title: rec.manifest.relative_path,
                committed_bytes: rec.committed_bytes,
                total_bytes: rec.manifest.size_bytes,
                bytes_per_sec: 0.0,
                compression_saved_bytes: 0,
                status: rec.status.as_str().to_string(),
                final_path: rec.final_path,
                last_error: rec.last_error,
            });
        }

        let mut pending_pairings = self.server.pairing.list_pending();
        pending_pairings.extend(self.direct_link.list_pending_ble_pairings());

        EngineStateSnapshot {
            nickname: self.nickname.read().unwrap().clone(),
            visibility: self.discovery.visibility(),
            listen_port: self.listen_port(),
            receive_dir: recv.to_string_lossy().to_string(),
            free_space_bytes: free,
            discovery_warning: self.discovery.warning(),
            nearby_devices: self.discovery.list_devices(),
            ble_peers: self.direct_link.list_ble_peers(),
            trusted_peers,
            pending_pairings,
            pending_incoming_transfers: self.pending_incoming.lock().unwrap().clone(),
            active_outbound_pin: self.active_outbound_pin.lock().unwrap().clone(),
            transfers,
        }
    }

    pub async fn shutdown(self) {
        self.stop_direct_pull_watcher();
        self.discovery.shutdown().await;
        self.server.shutdown().await;
    }
}

fn spawn_pull_execution(
    client: ZTransferClient,
    store: StateStore,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    transfer_id: String,
    target_dir: PathBuf,
) {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    cancel_flags
        .lock()
        .unwrap()
        .insert(transfer_id.clone(), cancel_flag.clone());
    tokio::spawn(async move {
        let _ = std::fs::create_dir_all(&target_dir);
        let opts = PullOptions {
            transfer_id: transfer_id.clone(),
            receive_dir: target_dir,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 5,
            cancel_flag,
            fault_injector: FaultInjector::none(),
            progress_cb: None,
        };
        if let Err(err) = client.pull_file(&store, opts).await {
            tracing::warn!(%transfer_id, %err, "pull_file failed");
            let _ = store.update_status(
                &transfer_id,
                TransferStatus::PausedCancelled,
                Some(&err.to_string()),
            );
        }
    });
}

pub fn format_transfer_status(s: TransferStatus) -> &'static str {
    s.as_str()
}

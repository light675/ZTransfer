// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::compression::{
    decode_payload, unpack_small_file_bundle, CompressionAlgo, HDR_COMPRESSION, HDR_RAW_LENGTH,
    MAX_BUNDLE_RAW_BYTES,
};
use crate::crypto::{
    build_dynamic_mtls_server_config, cert_fingerprint_sha256, now_unix_secs,
    verify_transfer_token, DeviceIdentity,
};
use crate::error::{ApiError, CoreError, Result};
use crate::fault::{FaultInjector, FaultPoint};
use crate::pake::{
    PairFinishRequest, PairFinishResponse, PairSessionState, PairStartRequest, PairStartResponse,
    PairingManager,
};
use crate::path_safety::{
    create_safe_empty_dir, resolve_safe_destination, resolve_safe_folder_root,
    validate_relative_path,
};
use crate::protocol::{
    BundleAckResponse, CancelRequest, CancelResponse, ChunkAckResponse, CompletePullRequest,
    CompletePullResponse, ConflictPolicy, FileManifest, FinalizeRequest, FinalizeResponse,
    HealthResponse, OffersListResponse, ProposeBatchRequest, ProposeBatchResponse,
    ProposeTransferRequest, ProposeTransferResponse, RespondOfferRequest, RespondOfferResponse,
    TransferDirection, TransferStatus, TransferStatusResponse, HDR_AUTH, HDR_CHUNK_SHA256,
    HDR_FILE_VERSION, HDR_LENGTH, HDR_OFFSET, PROTOCOL_VERSION,
};
use crate::storage::{
    atomic_commit_file, build_file_manifest, check_disk_space, compute_file_sha256,
    open_staging_file, read_chunk_at, sha256_bytes, staging_temp_path, write_all_at,
};
use crate::store::{BatchRecord, PairedPeer, StateStore, TransferRecord};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

pub type AcceptDecisionCallback =
    Arc<dyn Fn(&FileManifest, &str) -> std::result::Result<(), String> + Send + Sync>;

pub type AcceptDecisionWithDirCallback =
    Arc<dyn Fn(&FileManifest, &str) -> std::result::Result<Option<PathBuf>, String> + Send + Sync>;

/// Receiver decision policy for incoming upload proposals.
#[derive(Clone)]
pub enum AcceptPolicy {
    AutoAccept,
    RejectAll(String),
    Callback(AcceptDecisionCallback),
    CallbackWithDir(AcceptDecisionWithDirCallback),
}

impl AcceptPolicy {
    fn decide(
        &self,
        manifest: &FileManifest,
        peer_fp: &str,
    ) -> std::result::Result<Option<PathBuf>, String> {
        match self {
            Self::AutoAccept => Ok(None),
            Self::RejectAll(reason) => Err(reason.clone()),
            Self::Callback(cb) => cb(manifest, peer_fp).map(|()| None),
            Self::CallbackWithDir(cb) => cb(manifest, peer_fp),
        }
    }
}

/// Configuration for running a ZTransfer mTLS server.
#[derive(Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub receive_dir: PathBuf,
    pub identity: DeviceIdentity,
    pub store: StateStore,
    pub accept_policy: AcceptPolicy,
    pub fault_injector: FaultInjector,
}

#[derive(Clone)]
struct ServerState {
    receive_dir: Arc<RwLock<PathBuf>>,
    transfer_save_dirs: Arc<Mutex<HashMap<String, PathBuf>>>,
    identity: DeviceIdentity,
    nickname: Arc<RwLock<String>>,
    store: StateStore,
    accept_policy: AcceptPolicy,
    fault_injector: FaultInjector,
    pairing: PairingManager,
}

/// Handle to a running background ZTransfer server.
pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub pairing: PairingManager,
    receive_dir: Arc<RwLock<PathBuf>>,
    nickname: Arc<RwLock<String>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub fn set_receive_dir(&self, dir: PathBuf) {
        *self.receive_dir.write().unwrap() = dir;
    }

    pub fn set_nickname(&self, name: String) {
        *self.nickname.write().unwrap() = name;
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join_handle.await;
    }
}

/// Start an HTTPS/mTLS ZTransfer server on `config.bind_addr`.
/// Uses TLS 1.3 with mandatory client certificates; unpaired peers may ONLY reach
/// `/api/v1/pair/*` (SPAKE2 6-digit PIN), while all transfer/batch/offer/health endpoints
/// strictly require the verified client certificate fingerprint to exist in `StateStore`.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer> {
    std::fs::create_dir_all(&config.receive_dir)?;
    let tls_cfg = build_dynamic_mtls_server_config(&config.identity)?;
    let acceptor = TlsAcceptor::from(tls_cfg);

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let pairing = PairingManager::new();
    let receive_dir = Arc::new(RwLock::new(config.receive_dir));
    let nickname = Arc::new(RwLock::new(config.identity.display_name.clone()));

    let state = Arc::new(ServerState {
        receive_dir: receive_dir.clone(),
        transfer_save_dirs: Arc::new(Mutex::new(HashMap::new())),
        identity: config.identity,
        nickname: nickname.clone(),
        store: config.store,
        accept_policy: config.accept_policy,
        fault_injector: config.fault_injector,
        pairing: pairing.clone(),
    });

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let join_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    tracing::info!("ZTransfer server shutting down");
                    break;
                }
                accept_res = listener.accept() => {
                    let (tcp_stream, remote_addr) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            tracing::warn!(%err, "TCP accept error");
                            continue;
                        }
                    };
                    let acceptor = acceptor.clone();
                    let state = state.clone();
                    tokio::spawn(async move {
                        let tls_stream = match acceptor.accept(tcp_stream).await {
                            Ok(s) => s,
                            Err(err) => {
                                tracing::warn!(%remote_addr, %err, "mTLS handshake rejected");
                                return;
                            }
                        };
                        let peer_fp = {
                            let (_, conn) = tls_stream.get_ref();
                            match conn.peer_certificates().and_then(|c| c.first()) {
                                Some(cert) => cert_fingerprint_sha256(cert.as_ref()),
                                None => {
                                    tracing::warn!(%remote_addr, "missing mTLS client certificate");
                                    return;
                                }
                            }
                        };
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let state = state.clone();
                            let peer_fp = peer_fp.clone();
                            async move {
                                Ok::<_, std::convert::Infallible>(handle_request(state, peer_fp, req).await)
                            }
                        });
                        if let Err(err) = http1::Builder::new().serve_connection(io, svc).await {
                            tracing::debug!(%remote_addr, %err, "HTTP connection closed");
                        }
                    });
                }
            }
        }
    });

    Ok(RunningServer {
        local_addr,
        pairing,
        receive_dir,
        nickname,
        shutdown_tx: Some(shutdown_tx),
        join_handle,
    })
}

async fn handle_request(
    state: Arc<ServerState>,
    peer_fp: String,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let result = dispatch_request(state, &peer_fp, method, &path, req).await;
    match result {
        Ok(resp) => resp,
        Err(err) => error_response(&err),
    }
}

async fn dispatch_request(
    state: Arc<ServerState>,
    peer_fp: &str,
    method: Method,
    path: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();

    // SPAKE2 6-digit PIN pairing routes (accessible to any TLS 1.3 client presenting a valid cert;
    // security is enforced by SPAKE2 key confirmation bound to both cert fingerprints).
    match (&method, segments.as_slice()) {
        (&Method::POST, ["api", "v1", "pair", "start"]) => {
            return handle_pair_start(state, peer_fp, req).await;
        }
        (&Method::POST, ["api", "v1", "pair", session_id, "poll"]) => {
            return handle_pair_poll(state, peer_fp, session_id).await;
        }
        (&Method::POST, ["api", "v1", "pair", session_id, "finish"]) => {
            return handle_pair_finish(state, peer_fp, session_id, req).await;
        }
        _ => {}
    }

    // ALL non-pairing routes STRICTLY require the client's verified TLS certificate fingerprint
    // to be present in `StateStore` (paired / trusted).
    let paired_peer = state
        .store
        .get_paired_peer(peer_fp)?
        .ok_or_else(|| CoreError::AuthInvalidOrExpired("peer certificate is not paired".into()))?;

    match (method, segments.as_slice()) {
        (Method::GET, ["api", "v1", "health"]) => {
            let body = HealthResponse {
                protocol_version: PROTOCOL_VERSION,
                device_fingerprint: state.identity.fingerprint.clone(),
                status: "ready".into(),
            };
            json_response(StatusCode::OK, &body)
        }
        (Method::POST, ["api", "v1", "transfers", "propose"]) => {
            handle_propose(state, &paired_peer, req).await
        }
        (Method::GET, ["api", "v1", "transfers", transfer_id, "status"]) => {
            handle_status(state, &paired_peer.peer_fingerprint, transfer_id).await
        }
        (Method::PUT, ["api", "v1", "transfers", transfer_id, "chunks", chunk_idx_str]) => {
            let chunk_index: u64 = chunk_idx_str
                .parse()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid chunk index".into()))?;
            handle_put_chunk(state, &paired_peer, transfer_id, chunk_index, req).await
        }
        (Method::POST, ["api", "v1", "transfers", transfer_id, "finalize"]) => {
            handle_finalize(state, &paired_peer, transfer_id, req).await
        }
        (Method::POST, ["api", "v1", "transfers", transfer_id, "cancel"]) => {
            handle_cancel(state, &paired_peer, transfer_id, req).await
        }
        (Method::POST, ["api", "v1", "batches", "propose"]) => {
            handle_propose_batch(state, &paired_peer, req).await
        }
        (Method::PUT, ["api", "v1", "batches", batch_id, "bundles", bundle_idx_str]) => {
            let bundle_index: u64 = bundle_idx_str
                .parse()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid bundle index".into()))?;
            handle_put_bundle(state, &paired_peer, batch_id, bundle_index, req).await
        }
        (Method::GET, ["api", "v1", "offers"]) => {
            handle_list_offers(state, &paired_peer.peer_fingerprint).await
        }
        (Method::POST, ["api", "v1", "offers", transfer_id, "respond"]) => {
            handle_respond_offer(state, &paired_peer, transfer_id, req).await
        }
        (Method::GET, ["api", "v1", "offers", transfer_id, "chunks", chunk_idx_str]) => {
            let chunk_index: u64 = chunk_idx_str
                .parse()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid chunk index".into()))?;
            handle_get_offer_chunk(state, &paired_peer, transfer_id, chunk_index, req.headers())
                .await
        }
        (Method::POST, ["api", "v1", "offers", transfer_id, "complete"]) => {
            handle_complete_offer(state, &paired_peer, transfer_id, req).await
        }
        _ => Err(CoreError::TransferNotFound(format!(
            "unknown route: {path}"
        ))),
    }
}

async fn handle_pair_start(
    state: Arc<ServerState>,
    peer_fp: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let body = read_body_bytes(req, 64 * 1024).await?;
    let start_req: PairStartRequest = serde_json::from_slice(&body)?;
    let session_id = start_req.session_id.clone();
    let pair_state = state
        .pairing
        .register_incoming(start_req, peer_fp.to_string())?;
    let resp = PairStartResponse {
        session_id,
        state: pair_state,
        responder_nickname: state.nickname.read().unwrap().clone(),
        responder_fingerprint: state.identity.fingerprint.clone(),
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_pair_poll(
    state: Arc<ServerState>,
    peer_fp: &str,
    session_id: &str,
) -> Result<Response<Full<Bytes>>> {
    let nick = state.nickname.read().unwrap().clone();
    let resp = state
        .pairing
        .poll(session_id, peer_fp, &state.identity.fingerprint, &nick)?;
    json_response(StatusCode::OK, &resp)
}

async fn handle_pair_finish(
    state: Arc<ServerState>,
    peer_fp: &str,
    session_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let body = read_body_bytes(req, 16 * 1024).await?;
    let fin_req: PairFinishRequest = serde_json::from_slice(&body)?;
    let completed = state
        .pairing
        .finish(session_id, peer_fp, &fin_req.confirm_a_hex)?;

    state.store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: completed.peer_fingerprint,
        display_name: completed.peer_nickname,
        session_id: completed.session_id.clone(),
        session_secret: completed.session_secret,
        paired_at: now_unix_secs(),
        trusted: completed.trust_long_term,
        auto_accept: false,
        default_save_dir: None,
    })?;

    json_response(
        StatusCode::OK,
        &PairFinishResponse {
            session_id: completed.session_id,
            state: PairSessionState::Completed,
            trusted_by_responder: completed.trust_long_term,
        },
    )
}

fn require_auth(
    peer: &PairedPeer,
    headers: &HeaderMap,
    transfer_id: &str,
    sender_fp: &str,
    receiver_fp: &str,
    direction: TransferDirection,
) -> Result<()> {
    let token = headers
        .get(HDR_AUTH)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| CoreError::AuthInvalidOrExpired("missing X-ZTransfer-Auth header".into()))?;
    verify_transfer_token(
        &peer.session_secret,
        token,
        transfer_id,
        sender_fp,
        receiver_fp,
        direction,
        now_unix_secs(),
    )
}

fn effective_receive_dir(
    state: &ServerState,
    peer: &PairedPeer,
    transfer_or_batch_id: Option<&str>,
) -> PathBuf {
    if let Some(id) = transfer_or_batch_id {
        if let Some(dir) = state.transfer_save_dirs.lock().unwrap().get(id) {
            return dir.clone();
        }
    }
    if peer.trusted && peer.auto_accept {
        if let Some(custom) = &peer.default_save_dir {
            if !custom.trim().is_empty() {
                return PathBuf::from(custom);
            }
        }
    }
    state.receive_dir.read().unwrap().clone()
}

async fn read_body_bytes(req: Request<Incoming>, max_bytes: usize) -> Result<Bytes> {
    let collected = req
        .into_body()
        .collect()
        .await
        .map_err(|e| CoreError::Transport(format!("failed reading HTTP body: {e}")))?;
    let bytes = collected.to_bytes();
    if bytes.len() > max_bytes {
        return Err(CoreError::InvalidChunkBounds(format!(
            "request body {} exceeds max {} bytes",
            bytes.len(),
            max_bytes
        )));
    }
    Ok(bytes)
}

async fn handle_propose(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    let body = read_body_bytes(req, 1024 * 1024).await?;
    let propose: ProposeTransferRequest = serde_json::from_slice(&body)?;

    if propose.protocol_version != PROTOCOL_VERSION {
        return Err(CoreError::InvalidState(format!(
            "unsupported protocol version {}",
            propose.protocol_version
        )));
    }
    if propose.direction != TransferDirection::Upload {
        return Err(CoreError::InvalidState(
            "propose endpoint accepts upload direction; use /offers for pull".into(),
        ));
    }

    require_auth(
        peer,
        &headers,
        &propose.transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    propose.manifest.validate()?;
    let _ = validate_relative_path(&propose.manifest.relative_path)?;

    if let Some(existing) = state.store.get_transfer(&propose.transfer_id)? {
        if existing.peer_fingerprint != peer_fp {
            return Err(CoreError::AuthInvalidOrExpired(
                "transfer belongs to a different peer".into(),
            ));
        }
        if existing.manifest.file_version_hash != propose.manifest.file_version_hash {
            state.store.update_status(
                &propose.transfer_id,
                TransferStatus::SourceChanged,
                Some("source file version mismatch on resume"),
            )?;
            return Err(CoreError::SourceFileChanged(
                "incoming file version does not match existing transfer".into(),
            ));
        }
        let committed_chunks = state.store.get_committed_chunks(&propose.transfer_id)?;
        let sample_hashes = state
            .store
            .get_sample_committed_hashes(&propose.transfer_id)?;
        let resp = ProposeTransferResponse {
            accepted: existing.status != TransferStatus::Rejected,
            transfer_id: existing.transfer_id,
            status: existing.status,
            negotiated_chunk_size: existing.manifest.chunk_size,
            committed_chunks,
            committed_bytes: existing.committed_bytes,
            committed_sample_hashes: sample_hashes,
            final_sha256: existing.final_sha256,
            final_path: existing.final_path,
            reason: existing.last_error,
        };
        return json_response(StatusCode::OK, &resp);
    }

    // Trusted peer with per-device auto_accept bypasses UI confirmation prompt (while keeping
    // disk-space check, path safety, and non-overwriting rename policy intact!).
    let mut override_dir: Option<PathBuf> = None;
    if !(peer.trusted && peer.auto_accept) {
        match state.accept_policy.decide(&propose.manifest, peer_fp) {
            Ok(dir) => override_dir = dir,
            Err(reason) => return Err(CoreError::TransferRejected(reason)),
        }
    }

    if let Some(dir) = override_dir {
        std::fs::create_dir_all(&dir)?;
        state
            .transfer_save_dirs
            .lock()
            .unwrap()
            .insert(propose.transfer_id.clone(), dir);
    }

    let recv_dir = effective_receive_dir(&state, peer, Some(&propose.transfer_id));
    state
        .fault_injector
        .trigger(FaultPoint::SimulatedDiskFull, None)?;
    check_disk_space(&recv_dir, propose.manifest.size_bytes)?;

    let temp_path = staging_temp_path(&recv_dir, &propose.transfer_id)?;
    let _ = open_staging_file(&temp_path)?;

    let record = TransferRecord {
        transfer_id: propose.transfer_id.clone(),
        direction: TransferDirection::Upload,
        peer_fingerprint: peer_fp.to_string(),
        manifest: propose.manifest.clone(),
        conflict_policy: propose.conflict_policy,
        status: TransferStatus::InProgress,
        committed_bytes: 0,
        temp_path: temp_path.to_string_lossy().to_string(),
        candidate_final_path: None,
        final_path: None,
        final_sha256: None,
        last_error: None,
    };
    state.store.create_transfer(&record)?;

    let resp = ProposeTransferResponse {
        accepted: true,
        transfer_id: propose.transfer_id,
        status: TransferStatus::InProgress,
        negotiated_chunk_size: propose.manifest.chunk_size,
        committed_chunks: Vec::new(),
        committed_bytes: 0,
        committed_sample_hashes: Vec::new(),
        final_sha256: None,
        final_path: None,
        reason: None,
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_status(
    state: Arc<ServerState>,
    peer_fp: &str,
    transfer_id: &str,
) -> Result<Response<Full<Bytes>>> {
    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }
    let committed_chunks = state.store.get_committed_chunks(transfer_id)?;
    let committed_sample_hashes = state.store.get_sample_committed_hashes(transfer_id)?;
    let resp = TransferStatusResponse {
        transfer_id: record.transfer_id,
        status: record.status,
        file_version_hash: record.manifest.file_version_hash,
        size_bytes: record.manifest.size_bytes,
        chunk_size: record.manifest.chunk_size,
        total_chunks: record.manifest.total_chunks,
        committed_chunks,
        committed_bytes: record.committed_bytes,
        committed_sample_hashes,
        final_sha256: record.final_sha256,
        final_path: record.final_path,
        last_error: record.last_error,
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_put_chunk(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    chunk_index: u64,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }
    if record.status == TransferStatus::Completed {
        let resp = ChunkAckResponse {
            transfer_id: transfer_id.to_string(),
            chunk_index,
            committed: true,
            already_committed: true,
            committed_bytes: record.committed_bytes,
        };
        return json_response(StatusCode::OK, &resp);
    }
    if record.status == TransferStatus::SourceChanged || record.status == TransferStatus::Rejected {
        return Err(CoreError::InvalidState(format!(
            "cannot accept chunk in status {:?}",
            record.status
        )));
    }

    let hdr_version = header_str(&headers, HDR_FILE_VERSION)?;
    if hdr_version != record.manifest.file_version_hash {
        state.store.update_status(
            transfer_id,
            TransferStatus::SourceChanged,
            Some("chunk file_version_hash mismatch"),
        )?;
        return Err(CoreError::SourceFileChanged(
            "chunk file_version_hash does not match transfer".into(),
        ));
    }

    let (expected_offset, expected_raw_len) = record.manifest.chunk_bounds(chunk_index)?;
    let hdr_offset: u64 = header_str(&headers, HDR_OFFSET)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Offset".into()))?;
    let hdr_len: u32 = header_str(&headers, HDR_LENGTH)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Length".into()))?;
    let expected_sha = header_str(&headers, HDR_CHUNK_SHA256)?.to_string();

    let algo = headers
        .get(HDR_COMPRESSION)
        .and_then(|v| v.to_str().ok())
        .map(CompressionAlgo::parse)
        .transpose()?
        .unwrap_or(CompressionAlgo::None);

    let declared_raw_len: u32 = headers
        .get(HDR_RAW_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Raw-Length".into()))
        })
        .transpose()?
        .unwrap_or(hdr_len);

    if hdr_offset != expected_offset || declared_raw_len != expected_raw_len {
        return Err(CoreError::InvalidChunkBounds(format!(
            "expected offset={expected_offset} raw_len={expected_raw_len}, got offset={hdr_offset} raw_len={declared_raw_len}"
        )));
    }

    let max_wire = (expected_raw_len as usize).saturating_add(4096);
    let wire_body = read_body_bytes(req, max_wire).await?;
    if wire_body.len() != hdr_len as usize {
        return Err(CoreError::InvalidChunkBounds(format!(
            "wire body length {} != declared X-ZTransfer-Length {}",
            wire_body.len(),
            hdr_len
        )));
    }

    // Decompress (if zstd) and verify SHA-256 of the RAW uncompressed chunk bytes!
    let raw_bytes = tokio::task::spawn_blocking(move || {
        decode_payload(algo, &wire_body, expected_raw_len as usize)
    })
    .await
    .map_err(|e| CoreError::Transport(format!("decompress task failed: {e}")))??;

    let actual_sha = sha256_bytes(&raw_bytes);
    if actual_sha != expected_sha {
        return Err(CoreError::ChecksumMismatch(format!(
            "chunk {chunk_index} digest mismatch: expected {expected_sha}, got {actual_sha}"
        )));
    }

    // Check SQLite BEFORE touching the staging temp file so a conflicting chunk NEVER
    // overwrites previously committed valid bytes on disk!
    if let Some((prev_sha, committed_bytes)) = state
        .store
        .get_committed_chunk_sha(transfer_id, chunk_index)?
    {
        if prev_sha != actual_sha {
            return Err(CoreError::ChunkConflict(format!(
                "chunk {chunk_index} already committed with different digest"
            )));
        }
        return json_response(
            StatusCode::OK,
            &ChunkAckResponse {
                transfer_id: transfer_id.to_string(),
                chunk_index,
                committed: true,
                already_committed: true,
                committed_bytes,
            },
        );
    }

    let recv_dir = effective_receive_dir(&state, peer, Some(transfer_id));
    if let Err(err) = state
        .fault_injector
        .trigger(FaultPoint::SimulatedDiskFull, Some(chunk_index))
        .and_then(|()| check_disk_space(&recv_dir, u64::from(expected_raw_len)))
    {
        let _ = state.store.update_status(
            transfer_id,
            TransferStatus::PausedInsufficientStorage,
            Some(&err.to_string()),
        );
        return Err(err);
    }

    state
        .fault_injector
        .trigger(FaultPoint::BeforeTempWrite, Some(chunk_index))?;

    let temp_path = PathBuf::from(&record.temp_path);
    let fi = state.fault_injector.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = open_staging_file(&temp_path)?;
        write_all_at(&file, expected_offset, &raw_bytes)?;
        fi.trigger(FaultPoint::AfterTempWriteBeforeFsync, Some(chunk_index))?;
        file.sync_data()?;
        fi.trigger(FaultPoint::AfterFsyncBeforeDbCommit, Some(chunk_index))?;
        Ok(())
    })
    .await
    .map_err(|e| CoreError::Transport(format!("blocking write task failed: {e}")))??;

    let (already_committed, committed_bytes) = state.store.record_committed_chunk(
        transfer_id,
        chunk_index,
        expected_offset,
        expected_raw_len,
        &actual_sha,
    )?;

    state
        .fault_injector
        .trigger(FaultPoint::AfterDbCommitBeforeAck, Some(chunk_index))?;

    let resp = ChunkAckResponse {
        transfer_id: transfer_id.to_string(),
        chunk_index,
        committed: true,
        already_committed,
        committed_bytes,
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_finalize(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    let body = read_body_bytes(req, 64 * 1024).await?;
    let fin_req: FinalizeRequest = serde_json::from_slice(&body)?;

    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }

    if record.status == TransferStatus::Completed {
        let final_sha = record.final_sha256.clone().unwrap_or_default();
        if final_sha != fin_req.expected_file_sha256 {
            return Err(CoreError::TempFileCorrupted(
                "completed transfer digest does not match finalize request".into(),
            ));
        }
        let resp = FinalizeResponse {
            transfer_id: transfer_id.to_string(),
            status: TransferStatus::Completed,
            final_sha256: final_sha,
            final_path: record.final_path.unwrap_or_default(),
            already_completed: true,
        };
        return json_response(StatusCode::OK, &resp);
    }

    if fin_req.expected_size_bytes != record.manifest.size_bytes {
        return Err(CoreError::InvalidChunkBounds(format!(
            "finalize size {} != manifest size {}",
            fin_req.expected_size_bytes, record.manifest.size_bytes
        )));
    }

    let temp_path = PathBuf::from(&record.temp_path);

    if !temp_path.exists() {
        if let Some(cand_str) = &record.candidate_final_path {
            let cand_path = PathBuf::from(cand_str);
            if cand_path.exists() {
                let (cand_size, cand_sha) =
                    tokio::task::spawn_blocking(move || compute_file_sha256(&cand_path))
                        .await
                        .map_err(|e| CoreError::Transport(format!("hash task failed: {e}")))??;
                if cand_size == record.manifest.size_bytes
                    && cand_sha == fin_req.expected_file_sha256
                {
                    let cand_path_ref = PathBuf::from(cand_str);
                    state
                        .store
                        .mark_completed(transfer_id, &cand_path_ref, &cand_sha)?;
                    let resp = FinalizeResponse {
                        transfer_id: transfer_id.to_string(),
                        status: TransferStatus::Completed,
                        final_sha256: cand_sha,
                        final_path: cand_str.clone(),
                        already_completed: true,
                    };
                    return json_response(StatusCode::OK, &resp);
                }
            }
        }
        state.store.update_status(
            transfer_id,
            TransferStatus::CorruptedTemp,
            Some("temporary staging file missing during finalize"),
        )?;
        return Err(CoreError::TempFileCorrupted(
            "temporary staging file missing during finalize".into(),
        ));
    }

    let committed = state.store.get_committed_chunks(transfer_id)?;
    if committed.len() as u64 != record.manifest.total_chunks {
        return Err(CoreError::InvalidState(format!(
            "cannot finalize: committed {} of {} chunks",
            committed.len(),
            record.manifest.total_chunks
        )));
    }

    let temp_for_hash = temp_path.clone();
    let (actual_size, actual_sha) =
        tokio::task::spawn_blocking(move || compute_file_sha256(&temp_for_hash))
            .await
            .map_err(|e| CoreError::Transport(format!("finalize hash task failed: {e}")))??;

    if actual_size != record.manifest.size_bytes || actual_sha != fin_req.expected_file_sha256 {
        let msg = format!(
            "temp file integrity check failed: size {actual_size} vs {}, sha {actual_sha} vs {}",
            record.manifest.size_bytes, fin_req.expected_file_sha256
        );
        state
            .store
            .update_status(transfer_id, TransferStatus::CorruptedTemp, Some(&msg))?;
        return Err(CoreError::TempFileCorrupted(msg));
    }

    let recv_dir = effective_receive_dir(&state, peer, Some(transfer_id));
    let dest_path = resolve_safe_destination(
        &recv_dir,
        &record.manifest.relative_path,
        record.conflict_policy,
    )?;

    state
        .store
        .set_candidate_final_path(transfer_id, &dest_path)?;

    let temp_for_commit = temp_path.clone();
    let dest_for_commit = dest_path.clone();
    tokio::task::spawn_blocking(move || atomic_commit_file(&temp_for_commit, &dest_for_commit))
        .await
        .map_err(|e| CoreError::Transport(format!("atomic commit task failed: {e}")))??;

    state
        .fault_injector
        .trigger(FaultPoint::AfterFileCommitBeforeFinalizeDb, None)?;

    state
        .store
        .mark_completed(transfer_id, &dest_path, &actual_sha)?;
    state.transfer_save_dirs.lock().unwrap().remove(transfer_id);

    state
        .fault_injector
        .trigger(FaultPoint::AfterFinalizeDbBeforeAck, None)?;

    let resp = FinalizeResponse {
        transfer_id: transfer_id.to_string(),
        status: TransferStatus::Completed,
        final_sha256: actual_sha,
        final_path: dest_path.to_string_lossy().to_string(),
        already_completed: false,
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_cancel(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;
    let body = read_body_bytes(req, 16 * 1024).await?;
    let cancel_req: CancelRequest = serde_json::from_slice(&body)?;

    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }

    let recv_dir = effective_receive_dir(&state, peer, Some(transfer_id));
    let temp_cleaned = if cancel_req.discard_partial && record.status != TransferStatus::Completed {
        state.store.safe_cleanup_temp_file(transfer_id, &recv_dir)?
    } else {
        false
    };
    state.transfer_save_dirs.lock().unwrap().remove(transfer_id);
    if record.status != TransferStatus::Completed {
        state.store.update_status(
            transfer_id,
            TransferStatus::PausedCancelled,
            Some("cancelled by peer"),
        )?;
    }
    let resp = CancelResponse {
        transfer_id: transfer_id.to_string(),
        status: TransferStatus::PausedCancelled,
        temp_cleaned,
    };
    json_response(StatusCode::OK, &resp)
}

async fn handle_propose_batch(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    let body = read_body_bytes(req, 2 * 1024 * 1024).await?;
    let propose: ProposeBatchRequest = serde_json::from_slice(&body)?;

    require_auth(
        peer,
        &headers,
        &propose.batch_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    if let Some(existing) = state.store.get_batch(&propose.batch_id)? {
        if existing.peer_fingerprint != peer_fp {
            return Err(CoreError::AuthInvalidOrExpired(
                "batch belongs to a different peer".into(),
            ));
        }
        let committed_bundles = state.store.get_committed_bundles(&propose.batch_id)?;
        return json_response(
            StatusCode::OK,
            &ProposeBatchResponse {
                accepted: true,
                batch_id: existing.batch_id,
                resolved_root_folder: existing.resolved_root_folder,
                committed_bundles,
                empty_dirs_created: 0,
                reason: None,
            },
        );
    }

    let mut override_dir: Option<PathBuf> = None;
    if !(peer.trusted && peer.auto_accept) {
        let synthetic_manifest = FileManifest {
            relative_path: propose
                .top_level_folder
                .clone()
                .unwrap_or_else(|| format!("{} 个文件", propose.total_files)),
            size_bytes: propose.total_bytes,
            mtime_unix_ns: 0,
            chunk_size: crate::protocol::DEFAULT_CHUNK_SIZE,
            total_chunks: propose.total_bundles,
            head_sha256: String::new(),
            tail_sha256: String::new(),
            file_version_hash: propose.batch_id.clone(),
        };
        match state.accept_policy.decide(&synthetic_manifest, peer_fp) {
            Ok(dir) => override_dir = dir,
            Err(reason) => return Err(CoreError::TransferRejected(reason)),
        }
    }

    if let Some(dir) = override_dir {
        std::fs::create_dir_all(&dir)?;
        state
            .transfer_save_dirs
            .lock()
            .unwrap()
            .insert(propose.batch_id.clone(), dir);
    }

    let recv_dir = effective_receive_dir(&state, peer, Some(&propose.batch_id));

    check_disk_space(&recv_dir, propose.total_bytes)?;

    let resolved_root = match &propose.top_level_folder {
        Some(orig) => {
            let (resolved_name, _) =
                resolve_safe_folder_root(&recv_dir, orig, propose.conflict_policy)?;
            Some(resolved_name)
        }
        None => None,
    };

    // Recreate all empty directories verbatim (rewriting top-level folder if renamed!).
    let mut created = 0usize;
    for dir in &propose.empty_dirs {
        let mapped = rewrite_batch_rel_path(
            dir,
            propose.top_level_folder.as_deref(),
            resolved_root.as_deref(),
        );
        let _ = create_safe_empty_dir(&recv_dir, &mapped)?;
        created += 1;
    }

    state.store.create_batch(&BatchRecord {
        batch_id: propose.batch_id.clone(),
        peer_fingerprint: peer_fp.to_string(),
        original_root_folder: propose.top_level_folder,
        resolved_root_folder: resolved_root.clone(),
        total_files: propose.total_files,
        total_bytes: propose.total_bytes,
        total_bundles: propose.total_bundles,
        status: TransferStatus::InProgress,
    })?;

    json_response(
        StatusCode::OK,
        &ProposeBatchResponse {
            accepted: true,
            batch_id: propose.batch_id,
            resolved_root_folder: resolved_root,
            committed_bundles: Vec::new(),
            empty_dirs_created: created,
            reason: None,
        },
    )
}

async fn handle_put_bundle(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    batch_id: &str,
    bundle_index: u64,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        batch_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    let batch = state
        .store
        .get_batch(batch_id)?
        .ok_or_else(|| CoreError::TransferNotFound(batch_id.to_string()))?;
    if batch.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "batch belongs to a different peer".into(),
        ));
    }

    let expected_raw_len: usize = header_str(&headers, HDR_RAW_LENGTH)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid raw length".into()))?;
    if expected_raw_len as u64 > MAX_BUNDLE_RAW_BYTES * 2 {
        return Err(CoreError::InvalidChunkBounds(
            "bundle raw size exceeds safety limit".into(),
        ));
    }
    let expected_sha = header_str(&headers, HDR_CHUNK_SHA256)?.to_string();
    let algo = headers
        .get(HDR_COMPRESSION)
        .and_then(|v| v.to_str().ok())
        .map(CompressionAlgo::parse)
        .transpose()?
        .unwrap_or(CompressionAlgo::None);

    let wire = read_body_bytes(req, expected_raw_len + 8192).await?;
    let raw = tokio::task::spawn_blocking(move || decode_payload(algo, &wire, expected_raw_len))
        .await
        .map_err(|e| CoreError::Transport(format!("bundle decode failed: {e}")))??;

    let actual_sha = sha256_bytes(&raw);
    if actual_sha != expected_sha {
        return Err(CoreError::ChecksumMismatch(
            "bundle SHA-256 mismatch".into(),
        ));
    }

    // Check SQLite BEFORE unpacking/writing files so bundle replays NEVER create duplicate renamed copies!
    if let Some((prev_sha, prev_files)) = state
        .store
        .get_committed_bundle_sha(batch_id, bundle_index)?
    {
        if prev_sha != actual_sha {
            return Err(CoreError::ChunkConflict(format!(
                "bundle {bundle_index} already committed with different digest"
            )));
        }
        return json_response(
            StatusCode::OK,
            &BundleAckResponse {
                batch_id: batch_id.to_string(),
                bundle_index,
                files_committed: prev_files as usize,
                already_committed: true,
            },
        );
    }

    let entries = tokio::task::spawn_blocking(move || unpack_small_file_bundle(&raw))
        .await
        .map_err(|e| CoreError::Transport(format!("bundle unpack failed: {e}")))??;

    let recv_dir = effective_receive_dir(&state, peer, Some(batch_id));
    let orig_root = batch.original_root_folder.clone();
    let resolved_root = batch.resolved_root_folder.clone();
    let files_count = entries.len();

    tokio::task::spawn_blocking(move || -> Result<()> {
        for entry in entries {
            let mapped = rewrite_batch_rel_path(
                &entry.relative_path,
                orig_root.as_deref(),
                resolved_root.as_deref(),
            );
            let dest = resolve_safe_destination(&recv_dir, &mapped, ConflictPolicy::Rename)?;
            write_small_file_atomic(&dest, &entry.bytes)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| CoreError::Transport(format!("bundle write failed: {e}")))??;

    let already = state.store.record_committed_bundle(
        batch_id,
        bundle_index,
        files_count as u64,
        expected_raw_len as u64,
        &actual_sha,
    )?;

    json_response(
        StatusCode::OK,
        &BundleAckResponse {
            batch_id: batch_id.to_string(),
            bundle_index,
            files_committed: files_count,
            already_committed: already,
        },
    )
}

/// Write a small bundle entry via a temporary sibling file (`sync_data` + atomic rename)
/// so an interrupted write never leaves a truncated file at `dest`.
fn write_small_file_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(".ztransfer-small-{}.part", uuid::Uuid::new_v4().simple());
    let tmp_path = dest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);
    let write_res = (|| -> Result<()> {
        let f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        write_all_at(&f, 0, bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = atomic_commit_file(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

pub fn rewrite_batch_rel_path(
    rel: &str,
    orig_root: Option<&str>,
    resolved_root: Option<&str>,
) -> String {
    match (orig_root, resolved_root) {
        (Some(orig), Some(res)) if orig != res => {
            if rel == orig {
                res.to_string()
            } else if let Some(rest) = rel.strip_prefix(&format!("{orig}/")) {
                format!("{res}/{rest}")
            } else {
                rel.to_string()
            }
        }
        _ => rel.to_string(),
    }
}

async fn handle_list_offers(
    state: Arc<ServerState>,
    peer_fp: &str,
) -> Result<Response<Full<Bytes>>> {
    let offers = state.store.list_pull_offers_for_peer(peer_fp)?;
    json_response(StatusCode::OK, &OffersListResponse { offers })
}

async fn handle_respond_offer(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
    )?;
    let body = read_body_bytes(req, 16 * 1024).await?;
    let respond: RespondOfferRequest = serde_json::from_slice(&body)?;

    let offer = state
        .store
        .get_pull_offer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if offer.receiver_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "offer belongs to a different peer".into(),
        ));
    }
    let new_status = if respond.accepted {
        TransferStatus::InProgress
    } else {
        TransferStatus::Rejected
    };
    state
        .store
        .update_pull_offer_status(transfer_id, new_status)?;
    json_response(
        StatusCode::OK,
        &RespondOfferResponse {
            transfer_id: transfer_id.to_string(),
            status: new_status,
        },
    )
}

async fn handle_get_offer_chunk(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    chunk_index: u64,
    headers: &HeaderMap,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    require_auth(
        peer,
        headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
    )?;
    let offer = state
        .store
        .get_pull_offer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if offer.receiver_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "offer belongs to a different peer".into(),
        ));
    }
    if offer.status != TransferStatus::InProgress && offer.status != TransferStatus::Proposed {
        return Err(CoreError::InvalidState(format!(
            "offer is not pullable in status {:?}",
            offer.status
        )));
    }

    let src_path = offer.source_path.clone();
    let rel_path = offer.manifest.relative_path.clone();
    let chunk_size = offer.manifest.chunk_size;
    let current_manifest =
        tokio::task::spawn_blocking(move || build_file_manifest(&src_path, &rel_path, chunk_size))
            .await
            .map_err(|e| CoreError::Transport(format!("manifest check failed: {e}")))??;

    if current_manifest.file_version_hash != offer.manifest.file_version_hash {
        state
            .store
            .update_pull_offer_status(transfer_id, TransferStatus::SourceChanged)?;
        return Err(CoreError::SourceFileChanged(
            "offered source file changed before pull chunk read".into(),
        ));
    }

    let (offset, len) = offer.manifest.chunk_bounds(chunk_index)?;
    let src_for_read = offer.source_path.clone();
    let data =
        tokio::task::spawn_blocking(move || read_chunk_at(&src_for_read, offset, len as usize))
            .await
            .map_err(|e| CoreError::Transport(format!("chunk read task failed: {e}")))??;
    let chunk_sha = sha256_bytes(&data);

    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/octet-stream")
        .header(HDR_OFFSET, offset.to_string())
        .header(HDR_LENGTH, len.to_string())
        .header(HDR_RAW_LENGTH, len.to_string())
        .header(HDR_COMPRESSION, CompressionAlgo::None.as_str())
        .header(HDR_CHUNK_SHA256, chunk_sha)
        .header(HDR_FILE_VERSION, offer.manifest.file_version_hash)
        .body(Full::new(Bytes::from(data)))
        .map_err(|e| CoreError::Transport(format!("response build error: {e}")))?;
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn handle_complete_offer(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
    )?;
    let body = read_body_bytes(req, 16 * 1024).await?;
    let complete: CompletePullRequest = serde_json::from_slice(&body)?;

    let offer = state
        .store
        .get_pull_offer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if offer.receiver_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "offer belongs to a different peer".into(),
        ));
    }
    if complete.final_sha256 != offer.expected_file_sha256
        || complete.bytes_verified != offer.manifest.size_bytes
    {
        return Err(CoreError::ChecksumMismatch(
            "pull completion digest or length mismatch".into(),
        ));
    }
    state
        .store
        .update_pull_offer_status(transfer_id, TransferStatus::Completed)?;
    json_response(
        StatusCode::OK,
        &CompletePullResponse {
            transfer_id: transfer_id.to_string(),
            status: TransferStatus::Completed,
        },
    )
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| CoreError::InvalidChunkBounds(format!("missing header {name}")))
}

fn json_response<T: Serialize>(status: StatusCode, payload: &T) -> Result<Response<Full<Bytes>>> {
    let bytes = serde_json::to_vec(payload)?;
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .map_err(|e| CoreError::Transport(format!("failed to build response: {e}")))
}

fn error_response(err: &CoreError) -> Response<Full<Bytes>> {
    let api_err: ApiError = err.to_api_error();
    let status = api_err.error_code.http_status();
    let body = serde_json::to_vec(&api_err).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .expect("error response builder valid")
}

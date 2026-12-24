// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::crypto::{
    build_mtls_server_config, cert_fingerprint_sha256, now_unix_secs, verify_transfer_token,
    DeviceIdentity,
};
use crate::error::{ApiError, CoreError, Result};
use crate::fault::{FaultInjector, FaultPoint};
use crate::path_safety::{resolve_safe_destination, validate_relative_path};
use crate::protocol::{
    CancelRequest, CancelResponse, ChunkAckResponse, CompletePullRequest, CompletePullResponse,
    FileManifest, FinalizeRequest, FinalizeResponse, HealthResponse, OffersListResponse,
    ProposeTransferRequest, ProposeTransferResponse, RespondOfferRequest, RespondOfferResponse,
    TransferDirection, TransferStatus, TransferStatusResponse, HDR_AUTH, HDR_CHUNK_SHA256,
    HDR_FILE_VERSION, HDR_LENGTH, HDR_OFFSET, PROTOCOL_VERSION,
};
use crate::storage::{
    atomic_commit_file, build_file_manifest, check_disk_space, compute_file_sha256,
    open_staging_file, read_chunk_at, sha256_bytes, staging_temp_path, write_all_at,
};
use crate::store::{StateStore, TransferRecord};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

pub type AcceptDecisionCallback =
    Arc<dyn Fn(&FileManifest, &str) -> std::result::Result<(), String> + Send + Sync>;

/// Receiver decision policy for incoming upload proposals.
#[derive(Clone)]
pub enum AcceptPolicy {
    AutoAccept,
    RejectAll(String),
    Callback(AcceptDecisionCallback),
}

impl AcceptPolicy {
    fn decide(&self, manifest: &FileManifest, peer_fp: &str) -> std::result::Result<(), String> {
        match self {
            Self::AutoAccept => Ok(()),
            Self::RejectAll(reason) => Err(reason.clone()),
            Self::Callback(cb) => cb(manifest, peer_fp),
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
    receive_dir: PathBuf,
    identity: DeviceIdentity,
    store: StateStore,
    accept_policy: AcceptPolicy,
    fault_injector: FaultInjector,
}

/// Handle to a running background ZTransfer server.
pub struct RunningServer {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join_handle.await;
    }
}

/// Start an HTTPS/mTLS ZTransfer server on `config.bind_addr`.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer> {
    std::fs::create_dir_all(&config.receive_dir)?;
    let peers = config.store.list_paired_peers()?;
    let allowed_fps: Vec<String> = peers.into_iter().map(|p| p.peer_fingerprint).collect();
    let tls_cfg = build_mtls_server_config(&config.identity, allowed_fps)?;
    let acceptor = TlsAcceptor::from(tls_cfg);

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(ServerState {
        receive_dir: config.receive_dir,
        identity: config.identity,
        store: config.store,
        accept_policy: config.accept_policy,
        fault_injector: config.fault_injector,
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
            handle_propose(state, peer_fp, req).await
        }
        (Method::GET, ["api", "v1", "transfers", transfer_id, "status"]) => {
            handle_status(state, peer_fp, transfer_id).await
        }
        (Method::PUT, ["api", "v1", "transfers", transfer_id, "chunks", chunk_idx_str]) => {
            let chunk_index: u64 = chunk_idx_str
                .parse()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid chunk index".into()))?;
            handle_put_chunk(state, peer_fp, transfer_id, chunk_index, req).await
        }
        (Method::POST, ["api", "v1", "transfers", transfer_id, "finalize"]) => {
            handle_finalize(state, peer_fp, transfer_id, req).await
        }
        (Method::POST, ["api", "v1", "transfers", transfer_id, "cancel"]) => {
            handle_cancel(state, peer_fp, transfer_id, req).await
        }
        (Method::GET, ["api", "v1", "offers"]) => handle_list_offers(state, peer_fp).await,
        (Method::POST, ["api", "v1", "offers", transfer_id, "respond"]) => {
            handle_respond_offer(state, peer_fp, transfer_id, req).await
        }
        (Method::GET, ["api", "v1", "offers", transfer_id, "chunks", chunk_idx_str]) => {
            let chunk_index: u64 = chunk_idx_str
                .parse()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid chunk index".into()))?;
            handle_get_offer_chunk(state, peer_fp, transfer_id, chunk_index, req.headers()).await
        }
        (Method::POST, ["api", "v1", "offers", transfer_id, "complete"]) => {
            handle_complete_offer(state, peer_fp, transfer_id, req).await
        }
        _ => Err(CoreError::TransferNotFound(format!(
            "unknown route: {path}"
        ))),
    }
}

fn require_auth(
    state: &ServerState,
    headers: &HeaderMap,
    transfer_id: &str,
    sender_fp: &str,
    receiver_fp: &str,
    direction: TransferDirection,
    peer_fp: &str,
) -> Result<()> {
    let peer = state
        .store
        .get_paired_peer(peer_fp)?
        .ok_or_else(|| CoreError::AuthInvalidOrExpired("peer is not paired".into()))?;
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
    peer_fp: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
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
        &state,
        &headers,
        &propose.transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
        peer_fp,
    )?;

    propose.manifest.validate()?;
    let _ = validate_relative_path(&propose.manifest.relative_path)?;

    // Resume path if transfer already exists.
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

    // Check receiver confirmation policy before writing anything to disk.
    if let Err(reason) = state.accept_policy.decide(&propose.manifest, peer_fp) {
        return Err(CoreError::TransferRejected(reason));
    }

    // Check destination storage capacity before allocating temp file.
    state
        .fault_injector
        .trigger(FaultPoint::SimulatedDiskFull, None)?;
    check_disk_space(&state.receive_dir, propose.manifest.size_bytes)?;

    let temp_path = staging_temp_path(&state.receive_dir, &propose.transfer_id)?;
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
    peer_fp: &str,
    transfer_id: &str,
    chunk_index: u64,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let headers = req.headers().clone();
    require_auth(
        &state,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
        peer_fp,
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

    let (expected_offset, expected_len) = record.manifest.chunk_bounds(chunk_index)?;
    let hdr_offset: u64 = header_str(&headers, HDR_OFFSET)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Offset".into()))?;
    let hdr_len: u32 = header_str(&headers, HDR_LENGTH)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Length".into()))?;
    let expected_sha = header_str(&headers, HDR_CHUNK_SHA256)?.to_string();

    if hdr_offset != expected_offset || hdr_len != expected_len {
        return Err(CoreError::InvalidChunkBounds(format!(
            "expected offset={expected_offset} len={expected_len}, got offset={hdr_offset} len={hdr_len}"
        )));
    }

    let body = read_body_bytes(req, (expected_len as usize).saturating_add(1)).await?;
    if body.len() != expected_len as usize {
        return Err(CoreError::InvalidChunkBounds(format!(
            "body length {} != declared length {}",
            body.len(),
            expected_len
        )));
    }

    let actual_sha = sha256_bytes(&body);
    if actual_sha != expected_sha {
        return Err(CoreError::ChecksumMismatch(format!(
            "chunk {chunk_index} digest mismatch: expected {expected_sha}, got {actual_sha}"
        )));
    }

    // Check simulated or real disk full before writing chunk.
    if let Err(err) = state
        .fault_injector
        .trigger(FaultPoint::SimulatedDiskFull, Some(chunk_index))
        .and_then(|()| check_disk_space(&state.receive_dir, u64::from(expected_len)))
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

    // Strict write-ahead order:
    // 1. Write chunk at exact 64-bit offset
    // 2. sync_data() to durable storage
    // 3. Commit SQLite transaction
    // 4. Send HTTP 200 ACK
    let temp_path = PathBuf::from(&record.temp_path);
    let fi = state.fault_injector.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file = open_staging_file(&temp_path)?;
        write_all_at(&file, expected_offset, &body)?;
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
        expected_len,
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
    peer_fp: &str,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let headers = req.headers().clone();
    require_auth(
        &state,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
        peer_fp,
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

    // Idempotent completion receipt recovery (lost ACK).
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

    // Crash recovery for `AfterFileCommitBeforeFinalizeDb`:
    // Temp file was already atomically moved to `candidate_final_path`, but SQLite
    // crashed before marking `completed`. Verify candidate file intact and complete without duplicates!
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

    // Stream temp file to compute full-file SHA-256 and verify exact length.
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

    // Resolve safe non-overwriting destination path.
    let dest_path = resolve_safe_destination(
        &state.receive_dir,
        &record.manifest.relative_path,
        record.conflict_policy,
    )?;

    // Record candidate final path before atomic rename for crash recovery.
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
    peer_fp: &str,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let headers = req.headers().clone();
    require_auth(
        &state,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
        peer_fp,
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

    let temp_cleaned = if cancel_req.discard_partial && record.status != TransferStatus::Completed {
        state
            .store
            .safe_cleanup_temp_file(transfer_id, &state.receive_dir)?
    } else {
        false
    };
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

async fn handle_list_offers(
    state: Arc<ServerState>,
    peer_fp: &str,
) -> Result<Response<Full<Bytes>>> {
    let offers = state.store.list_pull_offers_for_peer(peer_fp)?;
    json_response(StatusCode::OK, &OffersListResponse { offers })
}

async fn handle_respond_offer(
    state: Arc<ServerState>,
    peer_fp: &str,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let headers = req.headers().clone();
    require_auth(
        &state,
        &headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
        peer_fp,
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
    peer_fp: &str,
    transfer_id: &str,
    chunk_index: u64,
    headers: &HeaderMap,
) -> Result<Response<Full<Bytes>>> {
    require_auth(
        &state,
        headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
        peer_fp,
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

    // Re-check source file version before serving any chunk!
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
    peer_fp: &str,
    transfer_id: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let headers = req.headers().clone();
    require_auth(
        &state,
        &headers,
        transfer_id,
        &state.identity.fingerprint,
        peer_fp,
        TransferDirection::Pull,
        peer_fp,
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

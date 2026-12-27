// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

mod batches;
mod chunks;
use chunks::handle_put_chunk;
mod discard;
mod links;
mod phases;
use crate::compression::{
    decode_payload, unpack_view, CompressionAlgo, HDR_COMPRESSION, HDR_RAW_LENGTH,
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
use crate::path_safety::{create_safe_empty_dir, resolve_safe_folder_root, validate_relative_path};
use crate::protocol::{
    BundleAckResponse, CancelResponse, ChunkAckResponse, CompletePullRequest, CompletePullResponse,
    FileManifest, FinalizeRequest, FinalizeResponse, HealthResponse, OffersListResponse,
    ProposeBatchRequest, ProposeBatchResponse, ProposeTransferRequest, ProposeTransferResponse,
    RespondOfferRequest, RespondOfferResponse, StopRequest, TransferDirection, TransferStatus,
    TransferStatusResponse, HDR_AUTH, HDR_CHUNK_SHA256, HDR_FILE_VERSION, HDR_LENGTH, HDR_OFFSET,
    PROTOCOL_VERSION,
};
use crate::qr_pair::{derive_qr_session_secret, QrPairRequest, QrPairResponse, QrPairingManager};
use crate::storage::{read_chunk_at, sha256_bytes};
use crate::store::{BatchRecord, PairedPeer, StateStore, TransferRecord};
pub use batches::rewrite_batch_rel_path;
use batches::{handle_propose_batch, handle_put_bundle};
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
pub use links::ConnectedPeer;
pub(crate) use links::Links;
use phases::{Phase, Phases};
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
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
    Interactive(crate::consent::ConsentQueue),
}

impl AcceptPolicy {
    async fn decide(
        &self,
        manifest: &FileManifest,
        peer_fp: &str,
        transfer: &str,
    ) -> std::result::Result<Option<PathBuf>, String> {
        match self {
            Self::AutoAccept => Ok(None),
            Self::RejectAll(reason) => Err(reason.clone()),
            Self::Callback(cb) => cb(manifest, peer_fp).map(|()| None),
            Self::CallbackWithDir(cb) => cb(manifest, peer_fp),
            Self::Interactive(queue) => queue.ask(manifest, peer_fp, transfer).await,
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
    phases: Phases,
    receive_dir: Arc<RwLock<PathBuf>>,
    payload_slots: Arc<tokio::sync::Semaphore>,
    verification_slots: Arc<tokio::sync::Semaphore>,
    identity: DeviceIdentity,
    nickname: Arc<RwLock<String>>,
    store: StateStore,
    accept_policy: AcceptPolicy,
    fault_injector: FaultInjector,
    pairing: PairingManager,
    qr_pairing: QrPairingManager,
}

/// Handle to a running background ZTransfer server.
pub struct RunningServer {
    inbox: Arc<ServerState>,
    pub(crate) phases: Phases,
    pub(crate) links: Links,
    pub local_addr: SocketAddr,
    pub pairing: PairingManager,
    pub qr_pairing: QrPairingManager,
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
        self.links.shutdown();
        let _ = self.join_handle.await;
    }
}

/// Start an HTTPS/mTLS ZTransfer server on `config.bind_addr`.
/// Uses TLS 1.3 with mandatory client certificates; unpaired peers may ONLY reach
/// `/api/v1/pair/*` (SPAKE2 6-digit PIN), while all transfer/batch/offer/health endpoints
/// strictly require the verified client certificate fingerprint to exist in `StateStore`.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer> {
    std::fs::create_dir_all(&config.receive_dir)?;
    let mut tls_cfg = build_dynamic_mtls_server_config(&config.identity)?;
    Arc::make_mut(&mut tls_cfg).alpn_protocols =
        vec![links::RETURN_ALPN.to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(tls_cfg);

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let pairing = PairingManager::new();
    pairing.accept_new_pins(!matches!(
        config.store.get_setting("visibility")?.as_deref(),
        Some("trusted_only" | "invisible")
    ));
    let qr_pairing = QrPairingManager::new();
    let receive_dir = Arc::new(RwLock::new(config.receive_dir));
    let nickname = Arc::new(RwLock::new(config.identity.display_name.clone()));

    let phases = Phases::default();
    let state = Arc::new(ServerState {
        phases: phases.clone(),
        receive_dir: receive_dir.clone(),
        payload_slots: Arc::new(tokio::sync::Semaphore::new(3)),
        verification_slots: Arc::new(tokio::sync::Semaphore::new(2)),
        identity: config.identity,
        nickname: nickname.clone(),
        store: config.store,
        accept_policy: config.accept_policy,
        fault_injector: config.fault_injector,
        pairing: pairing.clone(),
        qr_pairing: qr_pairing.clone(),
    });

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let inbox = state.clone();
    let links = Links::new(state.clone(), local_addr.port());
    let inbound = links.clone();
    let join_handle = tokio::spawn(async move {
        let mut clients = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    inbound.shutdown();
                    tracing::info!("ZTransfer server shutting down");
                    break;
                }
                _ = clients.join_next(), if !clients.is_empty() => {},
                accept_res = listener.accept(), if clients.len()<48 => {
                    let (tcp_stream, remote_addr) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            tracing::warn!(%err, "TCP accept error");
                            continue;
                        }
                    };
                    let inbound=inbound.clone();
                    let acceptor = acceptor.clone();
                    let state = state.clone();
                    clients.spawn(async move {
                        let _=crate::transport::configure_stream(&tcp_stream);
                        let tls_stream = match tokio::time::timeout(std::time::Duration::from_secs(8),acceptor.accept(tcp_stream)).await {
                            Ok(Ok(s)) => s,
                            Err(_) => return,
                            Ok(Err(err)) => {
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
                        if tls_stream.get_ref().1.alpn_protocol()==Some(links::RETURN_ALPN){
                            if let Err(e)=inbound.accept(tls_stream,peer_fp,remote_addr).await{
                                tracing::debug!(%e,"return channel closed");
                            }
                            return;
                        }
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let state = state.clone();
                            let peer_fp = peer_fp.clone();
                            async move {
                                Ok::<_, std::convert::Infallible>(handle_request(state, peer_fp, req).await)
                            }
                        });
                        if let Err(err) = http1::Builder::new().timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(std::time::Duration::from_secs(40)).serve_connection(io, svc).await {
                            tracing::debug!(%remote_addr, %err, "HTTP connection closed");
                        }
                    });
                }
            }
        }
    });

    Ok(RunningServer {
        inbox,
        phases,
        links,
        local_addr,
        pairing,
        qr_pairing,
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
        (&Method::POST, ["api", "v1", "pair", session_id, "cancel"]) => {
            state.pairing.cancel_by_initiator(session_id, peer_fp)?;
            return json_response(StatusCode::OK, &true);
        }
        (&Method::POST, ["api", "v1", "pair", session_id, "finish"]) => {
            return handle_pair_finish(state, peer_fp, session_id, req).await;
        }
        (&Method::POST, ["api", "v1", "pair", "qr"]) => {
            return handle_pair_qr(state, peer_fp, req).await;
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
            handle_cancel(state, &paired_peer, transfer_id, req, false).await
        }
        (Method::POST, ["api", "v1", "batches", batch_id, "cancel"]) => {
            handle_cancel(state, &paired_peer, batch_id, req, true).await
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

    let trusted = completed.trust_long_term && fin_req.trust_long_term;
    state.store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: completed.peer_fingerprint,
        display_name: completed.peer_nickname,
        session_id: completed.session_id.clone(),
        session_secret: completed.session_secret,
        paired_at: now_unix_secs(),
        trusted,
        auto_accept: false,
        default_save_dir: None,
    })?;

    json_response(
        StatusCode::OK,
        &PairFinishResponse {
            session_id: completed.session_id,
            state: PairSessionState::Completed,
            trusted_by_responder: trusted,
        },
    )
}

async fn handle_pair_qr(
    state: Arc<ServerState>,
    peer_fp: &str,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let body = read_body_bytes(req, 16 * 1024).await?;
    let qr_req: QrPairRequest = serde_json::from_slice(&body)?;
    let now = now_unix_secs();
    let tok = state.qr_pairing.consume_token(&qr_req.token_hex, now)?;
    let session_secret =
        derive_qr_session_secret(&tok.token_bytes, peer_fp, &state.identity.fingerprint);
    let trusted = qr_req.trust_long_term && tok.trust_long_term;
    let display_name = if qr_req.initiator_nickname.trim().is_empty() {
        "扫码设备".to_string()
    } else {
        crate::discovery::device_name(&qr_req.initiator_nickname)
    };

    state.store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: peer_fp.to_string(),
        display_name,
        session_id: tok.session_id.clone(),
        session_secret,
        paired_at: now,
        trusted,
        auto_accept: false,
        default_save_dir: None,
    })?;

    let responder_nickname = state.nickname.read().unwrap().clone();
    json_response(
        StatusCode::OK,
        &QrPairResponse {
            session_id: tok.session_id,
            responder_fingerprint: state.identity.fingerprint.clone(),
            responder_nickname,
            trusted_by_responder: trusted,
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

impl ServerState {
    // A pairing may have been revoked while a prompt, body or lock was
    // pending. Re-check at the point of use, not only at HTTP dispatch.
    fn validate_session(&self, peer: &PairedPeer) -> Result<()> {
        if self
            .store
            .get_paired_peer(&peer.peer_fingerprint)?
            .is_none_or(|current| current.session_id != peer.session_id)
        {
            return Err(CoreError::AuthInvalidOrExpired(
                "配对已变更，请重新连接".into(),
            ));
        }
        Ok(())
    }
}

fn transfer_dir(record: &TransferRecord) -> Result<PathBuf> {
    Ok(record.stage_root()?.to_owned())
}

fn effective_receive_dir(state: &ServerState, peer: &PairedPeer) -> PathBuf {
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
    crate::transport::read_bounded(req.into_body(), max_bytes).await
}

async fn handle_propose(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    let body = read_body_bytes(req, 1024 * 1024).await?;
    let mut propose: ProposeTransferRequest = serde_json::from_slice(&body)?;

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

    crate::batch::validate_id(&propose.transfer_id)?;
    let _parent = if let Some(id) = &propose.batch_id {
        crate::batch::validate_id(id)?;
        // Lock ordering must be strict even for invalid input.
        if !propose.transfer_id.starts_with(&format!("{id}-f")) {
            return Err(CoreError::InvalidState("子任务编号无效".into()));
        }
        Some(state.store.lock_task(id).await)
    } else {
        None
    };
    let _guard = state.store.lock_task(&propose.transfer_id).await;
    state.validate_session(peer)?;
    propose.manifest.validate()?;
    let _ = validate_relative_path(&propose.manifest.relative_path)?;
    let member_dir = if let Some(bid) = &propose.batch_id {
        let (dir, path) = state.store.approved_member(bid, peer_fp, &propose)?;
        propose.manifest.relative_path = path;
        Some(dir)
    } else {
        None
    };

    if let Some(existing) = state.store.get_transfer(&propose.transfer_id)? {
        if existing.peer_fingerprint != peer_fp
            || existing.direction != TransferDirection::Upload
            || existing.manifest.relative_path != propose.manifest.relative_path
        {
            return Err(CoreError::AuthInvalidOrExpired(
                "transfer belongs to a different peer".into(),
            ));
        }
        if existing.status == TransferStatus::Rejected {
            return Err(CoreError::TransferRejected(
                "该接收任务已取消，请重新发送".into(),
            ));
        }
        if state.store.child_parent(&propose.transfer_id)? != propose.batch_id {
            return Err(CoreError::AuthInvalidOrExpired("本文件不属于该任务".into()));
        }
        if existing.manifest != propose.manifest {
            if existing.status != TransferStatus::Completed {
                state.store.update_status(
                    &propose.transfer_id,
                    TransferStatus::SourceChanged,
                    Some("source file version mismatch on resume"),
                )?;
            }
            return Err(CoreError::SourceFileChanged(
                "incoming file version does not match existing transfer".into(),
            ));
        }
        let store = state.store.clone();
        let slot = state
            .verification_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CoreError::Cancelled)?;
        let phase = state.phases.start(
            propose.batch_id.as_deref().unwrap_or(&propose.transfer_id),
            Phase::Checking.for_file(propose.batch_id.is_some(), existing.manifest.size_bytes),
        );
        let expected = if propose.batch_id.is_none() {
            existing.committed_bytes
        } else {
            0
        };
        let (existing, _guard) = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            (
                store.inspect_resume(existing, |bytes| phase.read_bytes(bytes, expected)),
                _guard,
            )
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("恢复检查失败，{e}")))?;
        let existing = existing?;
        let committed_chunks = state.store.get_committed_chunks(&propose.transfer_id)?;
        let hashes = state.store.committed_hashes(&propose.transfer_id)?;
        let mut summary = crate::protocol::ResumeDigest::new();
        for entry in &hashes {
            summary.append(entry.chunk_index, &entry.sha256);
        }
        let sample_hashes = if hashes.len() > 3 {
            vec![
                hashes[0].clone(),
                hashes[hashes.len() / 2].clone(),
                hashes[hashes.len() - 1].clone(),
            ]
        } else {
            hashes
        };
        let resp = ProposeTransferResponse {
            committed_set_sha256: Some(summary.finish()),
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

    let recv_dir = if let Some(dir) = member_dir {
        dir
    } else if peer.trusted && peer.auto_accept {
        effective_receive_dir(&state, peer)
    } else {
        state
            .accept_policy
            .decide(&propose.manifest, peer_fp, &propose.transfer_id)
            .await
            .map_err(CoreError::TransferRejected)?
            .unwrap_or_else(|| effective_receive_dir(&state, peer))
    };
    state.validate_session(peer)?;
    let prepared = (|| -> Result<()> {
        std::fs::create_dir_all(&recv_dir)?;
        state
            .fault_injector
            .trigger(FaultPoint::SimulatedDiskFull, None)?;
        state.store.check_receive_space(
            &recv_dir,
            propose.manifest.size_bytes,
            propose.manifest.size_bytes,
        )?;
        let record = TransferRecord {
            transfer_id: propose.transfer_id.clone(),
            direction: TransferDirection::Upload,
            peer_fingerprint: peer_fp.to_string(),
            manifest: propose.manifest.clone(),
            conflict_policy: propose.conflict_policy,
            status: TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: String::new(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        };
        state
            .store
            .begin_receive(record, propose.batch_id.as_deref(), &recv_dir)?;
        Ok(())
    })();
    if let (Some(id), Err(error)) = (propose.batch_id.as_deref(), &prepared) {
        state.store.interrupt_batch(id, error)?;
    }
    prepared?;

    let resp = ProposeTransferResponse {
        committed_set_sha256: None,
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
    if record.peer_fingerprint != peer_fp || record.direction != TransferDirection::Upload {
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

    let _guard = state.store.lock_task(transfer_id).await;
    state.validate_session(peer)?;
    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp || record.direction != TransferDirection::Upload {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }

    if fin_req.expected_size_bytes != record.manifest.size_bytes {
        return Err(CoreError::InvalidChunkBounds(
            "完成回执的文件长度不匹配".into(),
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

    if record.status != TransferStatus::InProgress {
        return Err(CoreError::InvalidState(
            "当前任务状态不允许交付，请先恢复".into(),
        ));
    }

    let temp_path = PathBuf::from(&record.temp_path);

    let verify_slot = state
        .verification_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| CoreError::Cancelled)?;
    let batch_id = state.store.child_parent(transfer_id)?;
    let phase = state.phases.start(
        batch_id.as_deref().unwrap_or(transfer_id),
        Phase::Verifying.for_file(batch_id.is_some(), record.manifest.size_bytes),
    );

    if !temp_path
        .try_exists()
        .map_err(CoreError::from)
        .inspect_err(|err| state.store.receive_failed(transfer_id, err))?
    {
        let worker = state.clone();
        let task_id = transfer_id.to_string();
        let hash = fin_req.expected_file_sha256;
        let recovered = tokio::task::spawn_blocking(move || -> Result<FinalizeResponse> {
            let _lock = _guard;
            let _slot = verify_slot;
            let _publishing = phase;
            if let Some(path) = worker
                .store
                .recover_moved(&record, &hash)
                .inspect_err(|err| worker.store.receive_failed(&task_id, err))?
            {
                return Ok(FinalizeResponse {
                    transfer_id: task_id,
                    status: TransferStatus::Completed,
                    final_sha256: hash,
                    final_path: path.to_string_lossy().into_owned(),
                    already_completed: true,
                });
            }
            let problem = "temporary staging file missing during finalize";
            worker
                .store
                .update_status(&task_id, TransferStatus::CorruptedTemp, Some(problem))?;
            Err(CoreError::TempFileCorrupted(problem.into()))
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("恢复交付失败，{e}")))??;
        return json_response(StatusCode::OK, &recovered);
    }

    let part = state
        .store
        .owned_stage(transfer_id, &temp_path)
        .inspect_err(|err| state.store.receive_failed(transfer_id, err))?;
    let committed = state.store.get_committed_chunks(transfer_id)?;
    if committed.len() as u64 != record.manifest.total_chunks {
        return Err(CoreError::InvalidState(format!(
            "cannot finalize: committed {} of {} chunks",
            committed.len(),
            record.manifest.total_chunks
        )));
    }

    let verifier = state.store.clone();
    let task = record.transfer_id.clone();
    let expected = if batch_id.is_none() {
        record.manifest.size_bytes
    } else {
        0
    };
    let ((actual_size, actual_sha), verify_slot, _guard, phase) =
        tokio::task::spawn_blocking(move || {
            let hash = crate::storage::hash_with_progress(part, None, |done| {
                phase.read_bytes(done, expected)
            })
            .inspect_err(|err| verifier.receive_failed(&task, err))?;
            Ok::<_, CoreError>((hash, verify_slot, _guard, phase))
        })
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

    let worker = state.clone();
    state.validate_session(peer)?;
    let digest = actual_sha.clone();
    let dest_path = tokio::task::spawn_blocking(move || {
        let _slot = verify_slot;
        let _publishing = phase;
        let _lock = _guard;
        worker
            .store
            .publish_transfer(&record, &digest, &worker.fault_injector)
    })
    .await
    .map_err(|e| CoreError::InvalidState(format!("保存失败，{e}")))??;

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
    batch: bool,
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
    let StopRequest {
        cancel: cancel_req,
        source_changed,
    } = serde_json::from_slice(&body)?;
    if source_changed && cancel_req.discard_partial {
        return Err(CoreError::InvalidState(
            "源文件变更通知不能同时清理已接收数据".into(),
        ));
    }
    crate::batch::validate_id(transfer_id)?;
    state.validate_session(peer)?;
    if batch && cancel_req.discard_partial {
        return Err(CoreError::InvalidState(
            "发送端不能清理已收到的文件夹".into(),
        ));
    }
    if let AcceptPolicy::Interactive(queue) = &state.accept_policy {
        if queue.withdraw(&peer.session_id, peer_fp, transfer_id) {
            return json_response(
                StatusCode::OK,
                &CancelResponse {
                    transfer_id: transfer_id.to_owned(),
                    status: TransferStatus::PausedCancelled,
                    temp_cleaned: false,
                },
            );
        }
    }

    let _guard = state.store.lock_task(transfer_id).await;
    state.validate_session(peer)?;
    if batch {
        let status = state
            .store
            .pause_batch(transfer_id, peer_fp, source_changed)?;
        return json_response(
            StatusCode::OK,
            &CancelResponse {
                transfer_id: transfer_id.to_owned(),
                status,
                temp_cleaned: false,
            },
        );
    }
    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp || record.direction != TransferDirection::Upload {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }

    if record.status == TransferStatus::Rejected {
        return json_response(
            StatusCode::OK,
            &CancelResponse {
                transfer_id: transfer_id.to_owned(),
                status: TransferStatus::Rejected,
                temp_cleaned: false,
            },
        );
    }
    let recv_dir = transfer_dir(&record)?;
    let temp_cleaned = if cancel_req.discard_partial && record.status != TransferStatus::Completed {
        state.store.safe_cleanup_temp_file(transfer_id, &recv_dir)?
    } else {
        false
    };
    let status = if temp_cleaned {
        TransferStatus::Rejected
    } else if !matches!(
        record.status,
        TransferStatus::InProgress | TransferStatus::Proposed
    ) {
        record.status
    } else if source_changed {
        state.store.update_status(
            transfer_id,
            TransferStatus::SourceChanged,
            Some("源文件已改变，请让发送方重新发送"),
        )?;
        TransferStatus::SourceChanged
    } else {
        state
            .store
            .update_status(transfer_id, TransferStatus::PausedCancelled, None)?;
        TransferStatus::PausedCancelled
    };
    let resp = CancelResponse {
        transfer_id: transfer_id.to_string(),
        status,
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

    let _slot = state.payload_slots.acquire().await.unwrap();
    let (offset, len) = offer.manifest.chunk_bounds(chunk_index)?;
    let src = offer.source_path;
    let manifest = offer.manifest.clone();
    let compress = headers
        .get("x-ztransfer-accept-compression")
        .is_some_and(|v| v == "zstd");
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        crate::storage::check_source_version(&src, &manifest)?;
        let raw = read_chunk_at(&src, offset, len as usize)?;
        let sha = sha256_bytes(&raw);
        if compress {
            let mut codec =
                crate::compression::AdaptiveCompressor::for_path(&manifest.relative_path);
            let payload = codec.encode_owned(raw, None);
            Ok((payload.wire_bytes, payload.algo, sha))
        } else {
            Ok((raw, CompressionAlgo::None, sha))
        }
    })
    .await
    .map_err(|e| CoreError::Transport(format!("读取发送文件失败，{e}")))?;
    if matches!(result, Err(CoreError::SourceFileChanged(_))) {
        state
            .store
            .update_pull_offer_status(transfer_id, TransferStatus::SourceChanged)?;
    }
    let (data, algo, chunk_sha) = result?;
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/octet-stream")
        .header(HDR_OFFSET, offset.to_string())
        .header(HDR_LENGTH, data.len().to_string())
        .header(HDR_RAW_LENGTH, len.to_string())
        .header(HDR_COMPRESSION, algo.as_str())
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

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::compression::{
    pack_small_file_bundle, scan_transfer_inputs, AdaptiveCompressor, CompressionAlgo,
    HDR_COMPRESSION, HDR_RAW_LENGTH,
};
use crate::crypto::{
    build_mtls_client_config, build_pairing_tls_client_config, issue_transfer_token, now_unix_secs,
    DeviceIdentity,
};
use crate::error::{ApiError, CoreError, Result};
use crate::fault::{FaultInjector, FaultPoint};
use crate::pake::{
    InitiatorPakeSession, PairFinishRequest, PairFinishResponse, PairPollResponse,
    PairSessionState, PairStartRequest, PairStartResponse, TransferPreview, PAIRING_PIN_TTL_SECS,
};
use crate::path_safety::resolve_safe_destination;
use crate::protocol::{
    BundleAckResponse, CancelRequest, CancelResponse, ChunkAckResponse, ChunkDigest,
    CompletePullRequest, CompletePullResponse, ConflictPolicy, FileManifest, FinalizeRequest,
    FinalizeResponse, HealthResponse, OffersListResponse, ProposeBatchRequest,
    ProposeBatchResponse, ProposeTransferRequest, ProposeTransferResponse, PullOffer,
    RespondOfferRequest, RespondOfferResponse, TransferDirection, TransferStatus,
    TransferStatusResponse, DEFAULT_CHUNK_SIZE, HDR_AUTH, HDR_CHUNK_SHA256, HDR_FILE_VERSION,
    HDR_LENGTH, HDR_OFFSET, PROTOCOL_VERSION,
};
use crate::server::rewrite_batch_rel_path;
use crate::storage::{
    atomic_commit_file, build_file_manifest, check_disk_space, compute_file_sha256,
    open_staging_file, read_chunk_at, sha256_bytes, staging_temp_path, write_all_at,
};
use crate::store::{PairedPeer, StateStore, TransferRecord};
use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use uuid::Uuid;

/// Progress snapshot emitted during upload or pull transfers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub committed_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: f64,
    pub eta_seconds: Option<f64>,
}

/// Summary returned upon completion of an upload or pull transfer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferSummary {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub final_sha256: String,
    pub final_path: String,
    pub total_bytes: u64,
    pub chunks_transferred: u64,
    pub chunks_skipped_committed: u64,
    pub already_completed: bool,
    pub elapsed_ms: u128,
    pub compression_saved_bytes: u64,
}

/// Summary of a complete multi-file / folder batch upload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUploadSummary {
    pub batch_id: String,
    pub resolved_root_folder: Option<String>,
    pub empty_dirs_created: usize,
    pub small_bundles_sent: usize,
    pub large_files_sent: usize,
    pub total_files: u64,
    pub total_bytes: u64,
    pub compression_saved_bytes: u64,
    pub elapsed_ms: u128,
}

/// Completed initiator-side 6-digit PIN SPAKE2 pairing result.
#[derive(Debug, Clone)]
pub struct CompletedInitiatorPairing {
    pub session_id: String,
    pub peer_fingerprint: String,
    pub peer_nickname: String,
    pub session_secret: [u8; 32],
    pub trusted_by_responder: bool,
}

/// Options controlling upload execution and testing behaviors.
#[derive(Clone)]
pub struct UploadOptions {
    pub transfer_id: String,
    pub source_path: PathBuf,
    pub relative_path: String,
    pub chunk_size: u32,
    pub conflict_policy: ConflictPolicy,
    pub token_ttl_secs: i64,
    pub max_retries: u32,
    pub cancel_flag: Arc<AtomicBool>,
    pub custom_chunk_order: Option<Vec<u64>>,
    pub override_auth_token: Option<String>,
    pub progress_cb: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
}

/// Options controlling pull (PC -> Phone) execution.
#[derive(Clone)]
pub struct PullOptions {
    pub transfer_id: String,
    pub receive_dir: PathBuf,
    pub conflict_policy: ConflictPolicy,
    pub token_ttl_secs: i64,
    pub max_retries: u32,
    pub cancel_flag: Arc<AtomicBool>,
    pub fault_injector: FaultInjector,
    pub progress_cb: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
}

/// Start an initiator-side 6-digit PIN SPAKE2 pairing request against `server_addr`.
/// Returns `(InitiatorPakeSession, PairStartResponse, observed_server_tls_fp)`.
pub async fn initiate_pin_pairing(
    server_addr: SocketAddr,
    identity: &DeviceIdentity,
    nickname: &str,
    preview: TransferPreview,
    pin_override: Option<String>,
) -> Result<(InitiatorPakeSession, PairStartResponse, String)> {
    let session_id = Uuid::new_v4().to_string();
    let pake = InitiatorPakeSession::start(
        session_id.clone(),
        identity.fingerprint.clone(),
        pin_override,
    )?;
    let req_body = PairStartRequest {
        session_id,
        initiator_nickname: nickname.to_string(),
        pake_msg_a_hex: pake.msg_a_hex(),
        expires_at_unix: now_unix_secs() + PAIRING_PIN_TTL_SECS,
        preview,
    };

    let (tls_cfg, observed_fp) = build_pairing_tls_client_config(identity)?;
    let (status, _, body) = send_raw_with_tls(
        server_addr,
        &TlsConnector::from(tls_cfg),
        Method::POST,
        "/api/v1/pair/start",
        json_headers(),
        Bytes::from(serde_json::to_vec(&req_body)?),
    )
    .await?;
    let resp: PairStartResponse = parse_json_or_err(status, &body)?;
    let actual_fp = observed_fp
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::Crypto("missing observed server TLS certificate".into()))?;
    if actual_fp != resp.responder_fingerprint {
        return Err(CoreError::AuthInvalidOrExpired(
            "server certificate fingerprint mismatch on pair/start".into(),
        ));
    }
    Ok((pake, resp, actual_fp))
}

/// Poll responder until user enters the 6-digit PIN (or timeout/reject/lockout),
/// verify SPAKE2 confirmation MAC bound to the TLS certificate fingerprint, and complete pairing.
pub async fn complete_pin_pairing(
    server_addr: SocketAddr,
    identity: &DeviceIdentity,
    pake: InitiatorPakeSession,
    expected_responder_fp: &str,
    timeout: Duration,
    store: &StateStore,
    trust_long_term: bool,
) -> Result<(ZTransferClient, CompletedInitiatorPairing)> {
    let deadline = Instant::now() + timeout;
    let poll_path = format!("/api/v1/pair/{}/poll", pake.session_id);
    let finish_path = format!("/api/v1/pair/{}/finish", pake.session_id);

    // Pin the exact server cert observed at pair/start so MITM cannot switch mid-pairing!
    let pinned_cfg = build_mtls_client_config(identity, expected_responder_fp.to_string())?;
    let connector = TlsConnector::from(pinned_cfg);

    let poll_ready = loop {
        if Instant::now() > deadline {
            return Err(CoreError::AuthInvalidOrExpired(
                "等待对端输入 6 位配对码超时".into(),
            ));
        }
        let (status, _, body) = send_raw_with_tls(
            server_addr,
            &connector,
            Method::POST,
            &poll_path,
            HeaderMap::new(),
            Bytes::new(),
        )
        .await?;
        let poll: PairPollResponse = parse_json_or_err(status, &body)?;
        match poll.state {
            PairSessionState::PinSubmitted => break poll,
            PairSessionState::PendingUserPin => {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            PairSessionState::Rejected => {
                return Err(CoreError::TransferRejected("对端拒绝了配对请求".into()));
            }
            PairSessionState::LockedOut => {
                return Err(CoreError::AuthInvalidOrExpired(
                    "对端输错次数过多，配对已锁定".into(),
                ));
            }
            PairSessionState::Expired => {
                return Err(CoreError::AuthInvalidOrExpired("6 位配对码已过期".into()));
            }
            PairSessionState::Completed => {
                return Err(CoreError::InvalidState("pairing already completed".into()));
            }
        }
    };

    let msg_b_hex = poll_ready
        .pake_msg_b_hex
        .ok_or_else(|| CoreError::AuthInvalidOrExpired("missing PAKE msg_b".into()))?;
    let confirm_b_hex = poll_ready
        .confirm_b_hex
        .ok_or_else(|| CoreError::AuthInvalidOrExpired("missing PAKE confirm_b".into()))?;
    let session_id = pake.session_id.clone();

    let (session_secret, confirm_a_hex) = pake.finish(
        expected_responder_fp,
        &poll_ready.responder_fingerprint,
        &msg_b_hex,
        &confirm_b_hex,
    )?;

    let (status, _, body) = send_raw_with_tls(
        server_addr,
        &connector,
        Method::POST,
        &finish_path,
        json_headers(),
        Bytes::from(serde_json::to_vec(&PairFinishRequest { confirm_a_hex })?),
    )
    .await?;
    let fin: PairFinishResponse = parse_json_or_err(status, &body)?;

    store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: expected_responder_fp.to_string(),
        display_name: poll_ready.responder_nickname.clone(),
        session_id: session_id.clone(),
        session_secret,
        paired_at: now_unix_secs(),
        trusted: trust_long_term,
        auto_accept: false,
        default_save_dir: None,
    })?;

    let client = ZTransferClient::new(
        server_addr,
        identity.clone(),
        expected_responder_fp.to_string(),
        session_secret,
    )?;
    Ok((
        client,
        CompletedInitiatorPairing {
            session_id,
            peer_fingerprint: expected_responder_fp.to_string(),
            peer_nickname: poll_ready.responder_nickname,
            session_secret,
            trusted_by_responder: fin.trusted_by_responder,
        },
    ))
}

/// HTTPS/mTLS client for ZTransfer (`ztransfer/1` + v0.2 extensions).
#[derive(Clone)]
pub struct ZTransferClient {
    server_addr: SocketAddr,
    identity: DeviceIdentity,
    server_fingerprint: String,
    session_secret: [u8; 32],
    tls_connector: TlsConnector,
}

impl ZTransferClient {
    pub fn new(
        server_addr: SocketAddr,
        identity: DeviceIdentity,
        server_fingerprint: String,
        session_secret: [u8; 32],
    ) -> Result<Self> {
        let tls_cfg = build_mtls_client_config(&identity, server_fingerprint.clone())?;
        Ok(Self {
            server_addr,
            identity,
            server_fingerprint,
            session_secret,
            tls_connector: TlsConnector::from(tls_cfg),
        })
    }

    pub fn with_server_addr(&self, new_addr: SocketAddr) -> Self {
        let mut cloned = self.clone();
        cloned.server_addr = new_addr;
        cloned
    }

    pub fn make_auth_token(
        &self,
        transfer_id: &str,
        direction: TransferDirection,
        ttl_secs: i64,
    ) -> String {
        let (sender_fp, receiver_fp) = match direction {
            TransferDirection::Upload => (&self.identity.fingerprint, &self.server_fingerprint),
            TransferDirection::Pull => (&self.server_fingerprint, &self.identity.fingerprint),
        };
        issue_transfer_token(
            &self.session_secret,
            transfer_id,
            sender_fp,
            receiver_fp,
            direction,
            now_unix_secs() + ttl_secs,
        )
    }

    pub async fn health(&self) -> Result<HealthResponse> {
        let (status, _, body) = self
            .send_raw(
                Method::GET,
                "/api/v1/health",
                HeaderMap::new(),
                Bytes::new(),
            )
            .await?;
        parse_json_or_err(status, &body)
    }

    pub async fn get_status(&self, transfer_id: &str) -> Result<TransferStatusResponse> {
        let path = format!("/api/v1/transfers/{transfer_id}/status");
        let (status, _, body) = self
            .send_raw(Method::GET, &path, HeaderMap::new(), Bytes::new())
            .await?;
        parse_json_or_err(status, &body)
    }

    pub async fn cancel_upload(
        &self,
        transfer_id: &str,
        discard_partial: bool,
    ) -> Result<CancelResponse> {
        let token = self.make_auth_token(transfer_id, TransferDirection::Upload, 300);
        let mut headers = json_headers();
        headers.insert(HDR_AUTH, token.parse().expect("valid ascii token"));
        let payload = serde_json::to_vec(&CancelRequest { discard_partial })?;
        let path = format!("/api/v1/transfers/{transfer_id}/cancel");
        let (status, _, body) = self
            .send_raw(Method::POST, &path, headers, Bytes::from(payload))
            .await?;
        parse_json_or_err(status, &body)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn put_chunk_raw(
        &self,
        transfer_id: &str,
        chunk_index: u64,
        offset: u64,
        declared_length: u32,
        chunk_sha256: &str,
        file_version_hash: &str,
        auth_token: &str,
        data: Bytes,
    ) -> Result<ChunkAckResponse> {
        self.put_chunk_encoded(
            transfer_id,
            chunk_index,
            offset,
            declared_length,
            declared_length,
            CompressionAlgo::None,
            chunk_sha256,
            file_version_hash,
            auth_token,
            data,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_chunk_encoded(
        &self,
        transfer_id: &str,
        chunk_index: u64,
        offset: u64,
        wire_length: u32,
        raw_length: u32,
        compression: CompressionAlgo,
        chunk_sha256: &str,
        file_version_hash: &str,
        auth_token: &str,
        data: Bytes,
    ) -> Result<ChunkAckResponse> {
        let mut headers = HeaderMap::new();
        headers.insert(
            HDR_AUTH,
            auth_token
                .parse()
                .map_err(|_| CoreError::AuthInvalidOrExpired("bad header".into()))?,
        );
        headers.insert(HDR_OFFSET, offset.to_string().parse().unwrap());
        headers.insert(HDR_LENGTH, wire_length.to_string().parse().unwrap());
        headers.insert(HDR_RAW_LENGTH, raw_length.to_string().parse().unwrap());
        headers.insert(HDR_COMPRESSION, compression.as_str().parse().unwrap());
        headers.insert(HDR_CHUNK_SHA256, chunk_sha256.parse().unwrap());
        headers.insert(HDR_FILE_VERSION, file_version_hash.parse().unwrap());
        let path = format!("/api/v1/transfers/{transfer_id}/chunks/{chunk_index}");
        let (status, _, body) = self.send_raw(Method::PUT, &path, headers, data).await?;
        parse_json_or_err(status, &body)
    }

    /// Execute a full or resumed Upload (Client -> Server) with 3-tier adaptive Zstd compression,
    /// source-version verification, chunk-level SHA-256, retry backoff, and lost-receipt recovery.
    pub async fn upload_file(&self, opts: UploadOptions) -> Result<TransferSummary> {
        let started = Instant::now();
        let src_path = opts.source_path.clone();
        let rel_path = opts.relative_path.clone();
        let chunk_size = opts.chunk_size;

        let manifest = tokio::task::spawn_blocking(move || {
            build_file_manifest(&src_path, &rel_path, chunk_size)
        })
        .await
        .map_err(|e| CoreError::Transport(format!("manifest build failed: {e}")))??;

        let src_for_hash = opts.source_path.clone();
        let (full_size, full_sha256) =
            tokio::task::spawn_blocking(move || compute_file_sha256(&src_for_hash))
                .await
                .map_err(|e| CoreError::Transport(format!("full hash failed: {e}")))??;
        if full_size != manifest.size_bytes {
            return Err(CoreError::SourceFileChanged(
                "source file size changed while computing digest".into(),
            ));
        }

        let auth_token = opts.override_auth_token.clone().unwrap_or_else(|| {
            self.make_auth_token(
                &opts.transfer_id,
                TransferDirection::Upload,
                opts.token_ttl_secs,
            )
        });

        let propose_req = ProposeTransferRequest {
            protocol_version: PROTOCOL_VERSION,
            transfer_id: opts.transfer_id.clone(),
            direction: TransferDirection::Upload,
            manifest: manifest.clone(),
            conflict_policy: opts.conflict_policy,
        };
        let mut headers = json_headers();
        headers.insert(
            HDR_AUTH,
            auth_token
                .parse()
                .map_err(|_| CoreError::AuthInvalidOrExpired("invalid token header".into()))?,
        );

        let (status, _, body) = self
            .send_raw(
                Method::POST,
                "/api/v1/transfers/propose",
                headers,
                Bytes::from(serde_json::to_vec(&propose_req)?),
            )
            .await?;
        let propose_resp: ProposeTransferResponse = parse_json_or_err(status, &body)?;

        if !propose_resp.accepted {
            return Err(CoreError::TransferRejected(
                propose_resp
                    .reason
                    .unwrap_or_else(|| "receiver declined transfer".into()),
            ));
        }

        if propose_resp.status == TransferStatus::Completed {
            let final_sha = propose_resp.final_sha256.unwrap_or_default();
            if final_sha != full_sha256 {
                return Err(CoreError::TempFileCorrupted(
                    "server completed transfer digest mismatch".into(),
                ));
            }
            return Ok(TransferSummary {
                transfer_id: opts.transfer_id,
                direction: TransferDirection::Upload,
                final_sha256: final_sha,
                final_path: propose_resp.final_path.unwrap_or_default(),
                total_bytes: manifest.size_bytes,
                chunks_transferred: 0,
                chunks_skipped_committed: manifest.total_chunks,
                already_completed: true,
                elapsed_ms: started.elapsed().as_millis(),
                compression_saved_bytes: 0,
            });
        }

        verify_sample_chunks_against_source(
            &opts.source_path,
            &manifest,
            &propose_resp.committed_sample_hashes,
        )
        .await?;

        let committed_set: HashSet<u64> = propose_resp.committed_chunks.into_iter().collect();
        let skipped = committed_set.len() as u64;

        let plan: Vec<u64> = match opts.custom_chunk_order {
            Some(order) => order,
            None => (0..manifest.total_chunks)
                .filter(|idx| !committed_set.contains(idx))
                .collect(),
        };

        let mut compressor = AdaptiveCompressor::for_path(&opts.relative_path);
        let mut chunks_transferred: u64 = 0;
        let mut session_bytes: u64 = 0;
        let mut observed_net_bps: Option<f64> = None;

        for chunk_index in plan {
            if opts.cancel_flag.load(Ordering::SeqCst) {
                let _ = self.cancel_upload(&opts.transfer_id, false).await;
                return Err(CoreError::Cancelled);
            }

            let check_path = opts.source_path.clone();
            let check_rel = opts.relative_path.clone();
            let c_size = manifest.chunk_size;
            let live_manifest = tokio::task::spawn_blocking(move || {
                build_file_manifest(&check_path, &check_rel, c_size)
            })
            .await
            .map_err(|e| CoreError::Transport(format!("live manifest check failed: {e}")))??;
            if live_manifest.file_version_hash != manifest.file_version_hash {
                return Err(CoreError::SourceFileChanged(
                    "source file modified during upload".into(),
                ));
            }

            let (offset, len) = manifest.chunk_bounds(chunk_index)?;
            let src_for_chunk = opts.source_path.clone();
            let raw_data = tokio::task::spawn_blocking(move || {
                read_chunk_at(&src_for_chunk, offset, len as usize)
            })
            .await
            .map_err(|e| CoreError::Transport(format!("chunk read task failed: {e}")))??;
            let chunk_sha = sha256_bytes(&raw_data);

            // Adaptive Zstd compression on blocking thread so UI/async executor never stalls.
            let mut comp_clone = compressor.clone();
            let net_hint = observed_net_bps;
            let (updated_comp, encoded) = tokio::task::spawn_blocking(move || {
                let enc = comp_clone.encode(&raw_data, net_hint);
                (comp_clone, enc)
            })
            .await
            .map_err(|e| CoreError::Transport(format!("compression task failed: {e}")))?;
            compressor = updated_comp;

            let wire_len = encoded.wire_bytes.len() as u32;
            let wire_payload = Bytes::from(encoded.wire_bytes);

            let send_started = Instant::now();
            let mut attempt = 0u32;
            let ack = loop {
                let token = opts.override_auth_token.clone().unwrap_or_else(|| {
                    self.make_auth_token(
                        &opts.transfer_id,
                        TransferDirection::Upload,
                        opts.token_ttl_secs,
                    )
                });
                match self
                    .put_chunk_encoded(
                        &opts.transfer_id,
                        chunk_index,
                        offset,
                        wire_len,
                        len,
                        encoded.algo,
                        &chunk_sha,
                        &manifest.file_version_hash,
                        &token,
                        wire_payload.clone(),
                    )
                    .await
                {
                    Ok(ack) => break ack,
                    Err(err) if is_retryable(&err) && attempt < opts.max_retries => {
                        attempt += 1;
                        let delay_ms = 50u64.saturating_mul(1u64 << attempt.min(5));
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    Err(err) => return Err(err),
                }
            };
            let send_secs = send_started.elapsed().as_secs_f64().max(1e-4);
            observed_net_bps = Some(f64::from(wire_len) / send_secs);

            chunks_transferred += 1;
            session_bytes += u64::from(len);

            if let Some(cb) = &opts.progress_cb {
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let bps = session_bytes as f64 / elapsed;
                let remaining = manifest.size_bytes.saturating_sub(ack.committed_bytes);
                let eta = if bps > 1.0 {
                    Some(remaining as f64 / bps)
                } else {
                    None
                };
                cb(TransferProgress {
                    transfer_id: opts.transfer_id.clone(),
                    committed_bytes: ack.committed_bytes,
                    total_bytes: manifest.size_bytes,
                    bytes_per_sec: bps,
                    eta_seconds: eta,
                });
            }
        }

        let token = opts.override_auth_token.clone().unwrap_or_else(|| {
            self.make_auth_token(
                &opts.transfer_id,
                TransferDirection::Upload,
                opts.token_ttl_secs,
            )
        });
        let mut fin_headers = json_headers();
        fin_headers.insert(HDR_AUTH, token.parse().unwrap());
        let fin_req = FinalizeRequest {
            expected_size_bytes: manifest.size_bytes,
            expected_file_sha256: full_sha256.clone(),
        };
        let fin_path = format!("/api/v1/transfers/{}/finalize", opts.transfer_id);

        let fin_resp: FinalizeResponse = match self
            .send_raw(
                Method::POST,
                &fin_path,
                fin_headers,
                Bytes::from(serde_json::to_vec(&fin_req)?),
            )
            .await
        {
            Ok((status, _, body)) => parse_json_or_err(status, &body)?,
            Err(err) => {
                if let Ok(st) = self.get_status(&opts.transfer_id).await {
                    if st.status == TransferStatus::Completed {
                        let final_sha = st.final_sha256.unwrap_or_default();
                        if final_sha != full_sha256 {
                            return Err(CoreError::TempFileCorrupted(
                                "recovered completion digest mismatch".into(),
                            ));
                        }
                        FinalizeResponse {
                            transfer_id: opts.transfer_id.clone(),
                            status: TransferStatus::Completed,
                            final_sha256: final_sha,
                            final_path: st.final_path.unwrap_or_default(),
                            already_completed: true,
                        }
                    } else {
                        return Err(err);
                    }
                } else {
                    return Err(err);
                }
            }
        };

        Ok(TransferSummary {
            transfer_id: opts.transfer_id,
            direction: TransferDirection::Upload,
            final_sha256: fin_resp.final_sha256,
            final_path: fin_resp.final_path,
            total_bytes: manifest.size_bytes,
            chunks_transferred,
            chunks_skipped_committed: skipped,
            already_completed: fin_resp.already_completed,
            elapsed_ms: started.elapsed().as_millis(),
            compression_saved_bytes: compressor.saved_bytes(),
        })
    }

    /// Upload a mixed set of files and/or folders, preserving directory trees & empty folders,
    /// batching small files (< 1 MiB) with adaptive Zstd compression, and chunking large files.
    pub async fn upload_paths(
        &self,
        batch_id: String,
        inputs: &[PathBuf],
        chunk_size: u32,
        conflict_policy: ConflictPolicy,
        cancel_flag: Arc<AtomicBool>,
        progress_cb: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
    ) -> Result<BatchUploadSummary> {
        let started = Instant::now();
        let inputs_owned = inputs.to_vec();
        let scanned = tokio::task::spawn_blocking(move || scan_transfer_inputs(&inputs_owned))
            .await
            .map_err(|e| CoreError::Transport(format!("folder scan failed: {e}")))??;

        let token = self.make_auth_token(&batch_id, TransferDirection::Upload, 3600);
        let mut prop_headers = json_headers();
        prop_headers.insert(HDR_AUTH, token.parse().unwrap());
        let prop_req = ProposeBatchRequest {
            protocol_version: PROTOCOL_VERSION,
            batch_id: batch_id.clone(),
            top_level_folder: scanned.top_level_folder.clone(),
            empty_dirs: scanned.empty_dirs.clone(),
            total_files: scanned.total_files,
            total_bytes: scanned.total_bytes,
            total_bundles: scanned.small_file_bundles.len() as u64,
            conflict_policy,
        };
        let (status, _, body) = self
            .send_raw(
                Method::POST,
                "/api/v1/batches/propose",
                prop_headers,
                Bytes::from(serde_json::to_vec(&prop_req)?),
            )
            .await?;
        let prop_resp: ProposeBatchResponse = parse_json_or_err(status, &body)?;
        if !prop_resp.accepted {
            return Err(CoreError::TransferRejected(
                prop_resp
                    .reason
                    .unwrap_or_else(|| "receiver declined folder transfer".into()),
            ));
        }

        let committed_bundles: HashSet<u64> = prop_resp.committed_bundles.into_iter().collect();
        let mut total_saved_bytes: u64 = 0;
        let mut committed_total_bytes: u64 = 0;
        let mut small_bundles_sent: usize = 0;

        // 1) Stream all Tier-3 small-file bundles with adaptive Zstd compression.
        for (idx, bundle_files) in scanned.small_file_bundles.iter().enumerate() {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(CoreError::Cancelled);
            }
            let bundle_idx = idx as u64;
            let bundle_raw_sum: u64 = bundle_files.iter().map(|f| f.size_bytes).sum();
            if committed_bundles.contains(&bundle_idx) {
                committed_total_bytes += bundle_raw_sum;
                continue;
            }
            let files_clone = bundle_files.clone();
            let (raw_sha, encoded, saved) = tokio::task::spawn_blocking(move || -> Result<_> {
                let raw = pack_small_file_bundle(&files_clone)?;
                let sha = sha256_bytes(&raw);
                let mut comp = AdaptiveCompressor::for_bundle();
                let enc = comp.encode(&raw, None);
                let saved = comp.saved_bytes();
                Ok((sha, enc, saved))
            })
            .await
            .map_err(|e| CoreError::Transport(format!("bundle pack task failed: {e}")))??;

            let mut hdrs = HeaderMap::new();
            let tok = self.make_auth_token(&batch_id, TransferDirection::Upload, 600);
            hdrs.insert(HDR_AUTH, tok.parse().unwrap());
            hdrs.insert(HDR_RAW_LENGTH, encoded.raw_len.to_string().parse().unwrap());
            hdrs.insert(HDR_COMPRESSION, encoded.algo.as_str().parse().unwrap());
            hdrs.insert(HDR_CHUNK_SHA256, raw_sha.parse().unwrap());

            let path = format!("/api/v1/batches/{batch_id}/bundles/{bundle_idx}");
            let (st, _, b) = self
                .send_raw(Method::PUT, &path, hdrs, Bytes::from(encoded.wire_bytes))
                .await?;
            let _ack: BundleAckResponse = parse_json_or_err(st, &b)?;

            small_bundles_sent += 1;
            total_saved_bytes += saved;
            committed_total_bytes += bundle_raw_sum;

            if let Some(cb) = &progress_cb {
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let bps = committed_total_bytes as f64 / elapsed;
                let rem = scanned.total_bytes.saturating_sub(committed_total_bytes);
                cb(TransferProgress {
                    transfer_id: batch_id.clone(),
                    committed_bytes: committed_total_bytes,
                    total_bytes: scanned.total_bytes,
                    bytes_per_sec: bps,
                    eta_seconds: if bps > 1.0 {
                        Some(rem as f64 / bps)
                    } else {
                        None
                    },
                });
            }
        }

        // 2) Upload every large file (>= 1 MiB) independently with 8 MiB chunking & resume.
        let mut large_files_sent: usize = 0;
        let eff_chunk = if chunk_size == 0 {
            DEFAULT_CHUNK_SIZE
        } else {
            chunk_size
        };
        for (i, lf) in scanned.large_files.iter().enumerate() {
            let mapped_rel = rewrite_batch_rel_path(
                &lf.relative_path,
                scanned.top_level_folder.as_deref(),
                prop_resp.resolved_root_folder.as_deref(),
            );
            let file_tid = format!("{batch_id}-f{i}");
            let summary = self
                .upload_file(UploadOptions {
                    transfer_id: file_tid,
                    source_path: lf.source_path.clone(),
                    relative_path: mapped_rel,
                    chunk_size: eff_chunk,
                    conflict_policy,
                    token_ttl_secs: 600,
                    max_retries: 3,
                    cancel_flag: cancel_flag.clone(),
                    custom_chunk_order: None,
                    override_auth_token: None,
                    progress_cb: progress_cb.clone(),
                })
                .await?;
            total_saved_bytes += summary.compression_saved_bytes;
            large_files_sent += 1;
        }

        Ok(BatchUploadSummary {
            batch_id,
            resolved_root_folder: prop_resp.resolved_root_folder,
            empty_dirs_created: prop_resp.empty_dirs_created,
            small_bundles_sent,
            large_files_sent,
            total_files: scanned.total_files,
            total_bytes: scanned.total_bytes,
            compression_saved_bytes: total_saved_bytes,
            elapsed_ms: started.elapsed().as_millis(),
        })
    }

    pub async fn list_offers(&self) -> Result<Vec<PullOffer>> {
        let (status, _, body) = self
            .send_raw(
                Method::GET,
                "/api/v1/offers",
                HeaderMap::new(),
                Bytes::new(),
            )
            .await?;
        let list: OffersListResponse = parse_json_or_err(status, &body)?;
        Ok(list.offers)
    }

    pub async fn respond_offer(
        &self,
        transfer_id: &str,
        accepted: bool,
        reason: Option<String>,
    ) -> Result<RespondOfferResponse> {
        let token = self.make_auth_token(transfer_id, TransferDirection::Pull, 300);
        let mut headers = json_headers();
        headers.insert(HDR_AUTH, token.parse().unwrap());
        let path = format!("/api/v1/offers/{transfer_id}/respond");
        let (status, _, body) = self
            .send_raw(
                Method::POST,
                &path,
                headers,
                Bytes::from(serde_json::to_vec(&RespondOfferRequest {
                    accepted,
                    reason,
                })?),
            )
            .await?;
        parse_json_or_err(status, &body)
    }

    pub async fn pull_file(
        &self,
        local_store: &StateStore,
        opts: PullOptions,
    ) -> Result<TransferSummary> {
        let started = Instant::now();
        let offers = self.list_offers().await?;
        let offer = offers
            .into_iter()
            .find(|o| o.transfer_id == opts.transfer_id)
            .ok_or_else(|| CoreError::TransferNotFound(opts.transfer_id.clone()))?;
        offer.manifest.validate()?;

        let record = match local_store.get_transfer(&opts.transfer_id)? {
            Some(existing) => {
                if existing.status == TransferStatus::Completed {
                    let final_sha = existing.final_sha256.unwrap_or_default();
                    let _ = self
                        .send_pull_complete(
                            &opts.transfer_id,
                            &final_sha,
                            existing.manifest.size_bytes,
                        )
                        .await;
                    return Ok(TransferSummary {
                        transfer_id: opts.transfer_id,
                        direction: TransferDirection::Pull,
                        final_sha256: final_sha,
                        final_path: existing.final_path.unwrap_or_default(),
                        total_bytes: existing.manifest.size_bytes,
                        chunks_transferred: 0,
                        chunks_skipped_committed: existing.manifest.total_chunks,
                        already_completed: true,
                        elapsed_ms: started.elapsed().as_millis(),
                        compression_saved_bytes: 0,
                    });
                }
                if existing.manifest.file_version_hash != offer.manifest.file_version_hash {
                    local_store.update_status(
                        &opts.transfer_id,
                        TransferStatus::SourceChanged,
                        Some("offered source file changed on pull resume"),
                    )?;
                    return Err(CoreError::SourceFileChanged(
                        "offered source file version changed on resume".into(),
                    ));
                }
                existing
            }
            None => {
                opts.fault_injector
                    .trigger(FaultPoint::SimulatedDiskFull, None)?;
                check_disk_space(&opts.receive_dir, offer.manifest.size_bytes)?;
                let temp_path = staging_temp_path(&opts.receive_dir, &opts.transfer_id)?;
                let _ = open_staging_file(&temp_path)?;
                let rec = TransferRecord {
                    transfer_id: opts.transfer_id.clone(),
                    direction: TransferDirection::Pull,
                    peer_fingerprint: self.server_fingerprint.clone(),
                    manifest: offer.manifest.clone(),
                    conflict_policy: opts.conflict_policy,
                    status: TransferStatus::InProgress,
                    committed_bytes: 0,
                    temp_path: temp_path.to_string_lossy().to_string(),
                    candidate_final_path: None,
                    final_path: None,
                    final_sha256: None,
                    last_error: None,
                };
                local_store.create_transfer(&rec)?;
                rec
            }
        };

        let _ = self.respond_offer(&opts.transfer_id, true, None).await?;

        let committed_set: HashSet<u64> = local_store
            .get_committed_chunks(&opts.transfer_id)?
            .into_iter()
            .collect();
        let skipped = committed_set.len() as u64;
        let missing: Vec<u64> = (0..offer.manifest.total_chunks)
            .filter(|idx| !committed_set.contains(idx))
            .collect();

        let mut chunks_transferred: u64 = 0;
        let mut session_bytes: u64 = 0;
        let temp_path = PathBuf::from(&record.temp_path);

        for chunk_index in missing {
            if opts.cancel_flag.load(Ordering::SeqCst) {
                local_store.update_status(
                    &opts.transfer_id,
                    TransferStatus::PausedCancelled,
                    Some("cancelled by receiver"),
                )?;
                return Err(CoreError::Cancelled);
            }

            let (expected_offset, expected_len) = offer.manifest.chunk_bounds(chunk_index)?;
            let mut attempt = 0u32;
            let (resp_headers, chunk_bytes) = loop {
                let token = self.make_auth_token(
                    &opts.transfer_id,
                    TransferDirection::Pull,
                    opts.token_ttl_secs,
                );
                let mut headers = HeaderMap::new();
                headers.insert(HDR_AUTH, token.parse().unwrap());
                let path = format!("/api/v1/offers/{}/chunks/{chunk_index}", opts.transfer_id);
                match self
                    .send_raw(Method::GET, &path, headers, Bytes::new())
                    .await
                {
                    Ok((StatusCode::OK, h, b)) => break (h, b),
                    Ok((st, _, b)) => {
                        let api_err: ApiError = serde_json::from_slice(&b).unwrap_or_else(|_| {
                            ApiError::new(
                                crate::error::ErrorCode::InternalError,
                                format!("HTTP {st}"),
                                false,
                            )
                        });
                        let core_err = CoreError::from_api_error(api_err);
                        if is_retryable(&core_err) && attempt < opts.max_retries {
                            attempt += 1;
                            tokio::time::sleep(Duration::from_millis(50 << attempt.min(5))).await;
                        } else {
                            return Err(core_err);
                        }
                    }
                    Err(err) if is_retryable(&err) && attempt < opts.max_retries => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(50 << attempt.min(5))).await;
                    }
                    Err(err) => return Err(err),
                }
            };

            let hdr_sha = resp_headers
                .get(HDR_CHUNK_SHA256)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| CoreError::ChecksumMismatch("missing chunk sha header".into()))?
                .to_string();
            let hdr_ver = resp_headers
                .get(HDR_FILE_VERSION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if hdr_ver != offer.manifest.file_version_hash {
                return Err(CoreError::SourceFileChanged(
                    "pull chunk file version mismatch".into(),
                ));
            }
            if chunk_bytes.len() != expected_len as usize {
                return Err(CoreError::InvalidChunkBounds(format!(
                    "pull chunk length {} != expected {}",
                    chunk_bytes.len(),
                    expected_len
                )));
            }
            let actual_sha = sha256_bytes(&chunk_bytes);
            if actual_sha != hdr_sha {
                return Err(CoreError::ChecksumMismatch(format!(
                    "pull chunk {chunk_index} sha mismatch"
                )));
            }

            opts.fault_injector
                .trigger(FaultPoint::BeforeTempWrite, Some(chunk_index))?;
            let tp = temp_path.clone();
            let fi = opts.fault_injector.clone();
            let bytes_clone = chunk_bytes.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let f = open_staging_file(&tp)?;
                write_all_at(&f, expected_offset, &bytes_clone)?;
                fi.trigger(FaultPoint::AfterTempWriteBeforeFsync, Some(chunk_index))?;
                f.sync_data()?;
                fi.trigger(FaultPoint::AfterFsyncBeforeDbCommit, Some(chunk_index))?;
                Ok(())
            })
            .await
            .map_err(|e| CoreError::Transport(format!("pull write task failed: {e}")))??;

            let (_, committed_bytes) = local_store.record_committed_chunk(
                &opts.transfer_id,
                chunk_index,
                expected_offset,
                expected_len,
                &actual_sha,
            )?;

            opts.fault_injector
                .trigger(FaultPoint::AfterDbCommitBeforeAck, Some(chunk_index))?;

            chunks_transferred += 1;
            session_bytes += u64::from(expected_len);

            if let Some(cb) = &opts.progress_cb {
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let bps = session_bytes as f64 / elapsed;
                let rem = offer.manifest.size_bytes.saturating_sub(committed_bytes);
                cb(TransferProgress {
                    transfer_id: opts.transfer_id.clone(),
                    committed_bytes,
                    total_bytes: offer.manifest.size_bytes,
                    bytes_per_sec: bps,
                    eta_seconds: if bps > 1.0 {
                        Some(rem as f64 / bps)
                    } else {
                        None
                    },
                });
            }
        }

        let tp_hash = temp_path.clone();
        let (actual_size, actual_sha) =
            tokio::task::spawn_blocking(move || compute_file_sha256(&tp_hash))
                .await
                .map_err(|e| CoreError::Transport(format!("pull hash task failed: {e}")))??;

        if actual_size != offer.manifest.size_bytes || actual_sha != offer.expected_file_sha256 {
            local_store.update_status(
                &opts.transfer_id,
                TransferStatus::CorruptedTemp,
                Some("pull final SHA-256 mismatch"),
            )?;
            return Err(CoreError::TempFileCorrupted(
                "pull final SHA-256 or size mismatch".into(),
            ));
        }

        let dest_path = resolve_safe_destination(
            &opts.receive_dir,
            &offer.manifest.relative_path,
            opts.conflict_policy,
        )?;
        local_store.set_candidate_final_path(&opts.transfer_id, &dest_path)?;

        let tp_commit = temp_path.clone();
        let dp_commit = dest_path.clone();
        tokio::task::spawn_blocking(move || atomic_commit_file(&tp_commit, &dp_commit))
            .await
            .map_err(|e| CoreError::Transport(format!("pull atomic commit failed: {e}")))??;

        opts.fault_injector
            .trigger(FaultPoint::AfterFileCommitBeforeFinalizeDb, None)?;

        local_store.mark_completed(&opts.transfer_id, &dest_path, &actual_sha)?;

        opts.fault_injector
            .trigger(FaultPoint::AfterFinalizeDbBeforeAck, None)?;

        let _ = self
            .send_pull_complete(&opts.transfer_id, &actual_sha, actual_size)
            .await;

        Ok(TransferSummary {
            transfer_id: opts.transfer_id,
            direction: TransferDirection::Pull,
            final_sha256: actual_sha,
            final_path: dest_path.to_string_lossy().to_string(),
            total_bytes: offer.manifest.size_bytes,
            chunks_transferred,
            chunks_skipped_committed: skipped,
            already_completed: false,
            elapsed_ms: started.elapsed().as_millis(),
            compression_saved_bytes: 0,
        })
    }

    async fn send_pull_complete(
        &self,
        transfer_id: &str,
        final_sha256: &str,
        bytes_verified: u64,
    ) -> Result<CompletePullResponse> {
        let token = self.make_auth_token(transfer_id, TransferDirection::Pull, 300);
        let mut headers = json_headers();
        headers.insert(HDR_AUTH, token.parse().unwrap());
        let path = format!("/api/v1/offers/{transfer_id}/complete");
        let (status, _, body) = self
            .send_raw(
                Method::POST,
                &path,
                headers,
                Bytes::from(serde_json::to_vec(&CompletePullRequest {
                    final_sha256: final_sha256.to_string(),
                    bytes_verified,
                })?),
            )
            .await?;
        parse_json_or_err(status, &body)
    }

    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<(StatusCode, HeaderMap, Bytes)> {
        send_raw_with_tls(
            self.server_addr,
            &self.tls_connector,
            method,
            path,
            headers,
            body,
        )
        .await
    }
}

async fn send_raw_with_tls(
    server_addr: SocketAddr,
    tls_connector: &TlsConnector,
    method: Method,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap, Bytes)> {
    let tcp = TcpStream::connect(server_addr)
        .await
        .map_err(|e| CoreError::Transport(format!("connect {server_addr}: {e}")))?;
    let server_name = ServerName::try_from("ztransfer.local")
        .map_err(|e| CoreError::Crypto(format!("invalid server name: {e}")))?;
    let tls = tls_connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| CoreError::Crypto(format!("mTLS handshake failed: {e}")))?;

    let io = TokioIo::new(tls);
    let (mut sender, conn) = http1::handshake(io)
        .await
        .map_err(|e| CoreError::Transport(format!("HTTP/1.1 handshake failed: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req_builder = Request::builder()
        .method(method)
        .uri(path)
        .header(http::header::HOST, "ztransfer.local");
    for (k, v) in &headers {
        req_builder = req_builder.header(k, v);
    }
    let req = req_builder
        .body(Full::new(body))
        .map_err(|e| CoreError::Transport(format!("request build error: {e}")))?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| CoreError::Transport(format!("request failed: {e}")))?;
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let resp_body = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| CoreError::Transport(format!("response body read failed: {e}")))?
        .to_bytes();
    Ok((status, resp_headers, resp_body))
}

fn json_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        "application/json".parse().unwrap(),
    );
    headers
}

async fn verify_sample_chunks_against_source(
    source_path: &Path,
    manifest: &FileManifest,
    samples: &[ChunkDigest],
) -> Result<()> {
    for sample in samples {
        let (offset, len) = manifest.chunk_bounds(sample.chunk_index)?;
        let src = source_path.to_path_buf();
        let bytes = tokio::task::spawn_blocking(move || read_chunk_at(&src, offset, len as usize))
            .await
            .map_err(|e| CoreError::Transport(format!("sample read failed: {e}")))??;
        let actual = sha256_bytes(&bytes);
        if actual != sample.sha256 {
            return Err(CoreError::SourceFileChanged(format!(
                "committed sample chunk {} digest mismatch: local {actual} vs remote {}",
                sample.chunk_index, sample.sha256
            )));
        }
    }
    Ok(())
}

fn is_retryable(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Transport(_) | CoreError::ChecksumMismatch(_)
    )
}

fn parse_json_or_err<T: DeserializeOwned>(status: StatusCode, body: &[u8]) -> Result<T> {
    if status.is_success() {
        Ok(serde_json::from_slice(body)?)
    } else if let Ok(api_err) = serde_json::from_slice::<ApiError>(body) {
        Err(CoreError::from_api_error(api_err))
    } else {
        Err(CoreError::Transport(format!(
            "HTTP {}: {}",
            status,
            String::from_utf8_lossy(body)
        )))
    }
}

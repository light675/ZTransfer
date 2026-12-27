// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

mod folders;
mod pull;
mod upload;
use crate::compression::{
    scan_transfer_inputs, AdaptiveCompressor, CompressionAlgo, HDR_COMPRESSION, HDR_RAW_LENGTH,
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
use crate::protocol::{
    BundleAckResponse, CancelRequest, CancelResponse, ChunkAckResponse, ChunkDigest,
    CompletePullRequest, CompletePullResponse, ConflictPolicy, FileManifest, FinalizeRequest,
    FinalizeResponse, HealthResponse, OffersListResponse, ProposeBatchRequest,
    ProposeBatchResponse, ProposeTransferRequest, ProposeTransferResponse, PullOffer,
    RespondOfferRequest, RespondOfferResponse, StopRequest, TransferDirection, TransferStatus,
    TransferStatusResponse, DEFAULT_CHUNK_SIZE, HDR_AUTH, HDR_CHUNK_SHA256, HDR_FILE_VERSION,
    HDR_LENGTH, HDR_OFFSET, PROTOCOL_VERSION,
};
use crate::qr_pair::{derive_qr_session_secret, ParsedQrPayload, QrPairRequest, QrPairResponse};
use crate::server::rewrite_batch_rel_path;
use crate::storage::{read_chunk_at, sha256_bytes};
use crate::store::{PairedPeer, StateStore, TransferRecord};
use crate::transport::{send_raw_with_tls, Channel, Connections, Exchange};
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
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
    if resp.session_id != pake.session_id || resp.state != PairSessionState::PendingUserPin {
        return Err(CoreError::AuthInvalidOrExpired("对端配对请求不匹配".into()));
    }
    if actual_fp != resp.responder_fingerprint {
        return Err(CoreError::AuthInvalidOrExpired(
            "server certificate fingerprint mismatch on pair/start".into(),
        ));
    }
    Ok((pake, resp, actual_fp))
}

pub(crate) async fn cancel_pin_pairing(
    addr: SocketAddr,
    id: &DeviceIdentity,
    fp: &str,
    session_id: &str,
) {
    let Ok(tls) = build_mtls_client_config(id, fp.into()) else {
        return;
    };
    let path = format!("/api/v1/pair/{session_id}/cancel");
    let connector = TlsConnector::from(tls);
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        send_raw_with_tls(
            addr,
            &connector,
            Method::POST,
            &path,
            HeaderMap::new(),
            Bytes::new(),
        ),
    )
    .await;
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

    let pairing_connections = Connections::default();
    let poll_ready = loop {
        if Instant::now() > deadline {
            return Err(CoreError::AuthInvalidOrExpired(
                "等待对端输入 6 位配对码超时".into(),
            ));
        }
        let (status, _, body) = pairing_connections
            .request(
                server_addr,
                &connector,
                Exchange::new(Method::POST, &poll_path, HeaderMap::new(), Bytes::new()),
            )
            .await?;
        let poll: PairPollResponse = parse_json_or_err(status, &body)?;
        if poll.session_id != pake.session_id || poll.responder_fingerprint != expected_responder_fp
        {
            return Err(CoreError::AuthInvalidOrExpired("配对会话不匹配".into()));
        }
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
        Bytes::from(serde_json::to_vec(&PairFinishRequest {
            confirm_a_hex,
            trust_long_term,
        })?),
    )
    .await?;
    let fin: PairFinishResponse = parse_json_or_err(status, &body)?;
    if fin.session_id != session_id || fin.state != PairSessionState::Completed {
        return Err(CoreError::AuthInvalidOrExpired(
            "未收到对应的配对确认".into(),
        ));
    }
    let trusted = trust_long_term && fin.trusted_by_responder;

    store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: expected_responder_fp.to_string(),
        display_name: crate::discovery::device_name(&poll_ready.responder_nickname),
        session_id: session_id.clone(),
        session_secret,
        paired_at: now_unix_secs(),
        trusted,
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
            peer_nickname: crate::discovery::device_name(&poll_ready.responder_nickname),
            session_secret,
            trusted_by_responder: trusted,
        },
    ))
}

/// Authenticate directly against a receiver using a scanned out-of-band QR payload.
/// Pins the receiver's TLS 1.3 certificate fingerprint BEFORE sending the one-time token.
/// Race the advertised LAN endpoints with a bounded timeout and send the token only to the pinned winner.
pub async fn pair_via_qr(
    parsed: &ParsedQrPayload,
    identity: &DeviceIdentity,
    nickname: &str,
    store: &StateStore,
    trust_long_term: bool,
) -> Result<(String, u16, QrPairResponse)> {
    let now = now_unix_secs();
    if now >= parsed.expires_at_unix {
        return Err(CoreError::AuthInvalidOrExpired(
            "二维码已过期，请在电脑端刷新二维码".into(),
        ));
    }
    let token_bytes = hex::decode(&parsed.token_hex)
        .map_err(|_| CoreError::AuthInvalidOrExpired("二维码令牌格式无效".into()))?;
    if token_bytes.len() != 32 {
        return Err(CoreError::AuthInvalidOrExpired("二维码令牌长度无效".into()));
    }

    let pinned_cfg = build_mtls_client_config(identity, parsed.responder_fingerprint.clone())?;
    let connector = TlsConnector::from(pinned_cfg);
    let req_bytes = Bytes::from(serde_json::to_vec(&QrPairRequest {
        token_hex: parsed.token_hex.clone(),
        initiator_nickname: nickname.to_string(),
        trust_long_term,
    })?);

    // Race *pinned mTLS handshakes*, not unauthenticated TCP probes. Only
    // the verified winner receives the one-use token, and only once.
    let mut failures = crate::transport::DialFailures::default();
    let mut attempts = tokio::task::JoinSet::new();
    for host in &parsed.addrs {
        if let Ok(addr) = format!("{host}:{}", parsed.port).parse::<SocketAddr>() {
            let tls = connector.clone();
            attempts.spawn(async move { Channel::dial(addr, &tls).await.map(|c| (addr, c)) });
        }
    }
    let (addr, mut channel) = loop {
        match attempts.join_next().await {
            Some(Ok(Ok(winner))) => break winner,
            Some(Ok(Err((cause, _)))) => failures.record(cause),
            Some(Err(_)) => continue,
            None => return Err(failures.explain(&parsed.addrs)),
        }
    };
    attempts.abort_all();
    let (status, _, body) = channel
        .exchange(Exchange::new(
            Method::POST,
            "/api/v1/pair/qr",
            json_headers(),
            req_bytes,
        ))
        .await?;
    let resp: QrPairResponse = parse_json_or_err(status, &body)?;
    if resp.responder_fingerprint != parsed.responder_fingerprint {
        return Err(CoreError::AuthInvalidOrExpired(
            "对端证书指纹与二维码不匹配".into(),
        ));
    }
    let session_secret = derive_qr_session_secret(
        &token_bytes,
        &identity.fingerprint,
        &parsed.responder_fingerprint,
    );
    store.upsert_paired_peer(&PairedPeer {
        peer_fingerprint: parsed.responder_fingerprint.clone(),
        display_name: crate::discovery::device_name(&resp.responder_nickname),
        session_id: resp.session_id.clone(),
        session_secret,
        paired_at: now_unix_secs(),
        trusted: trust_long_term && resp.trusted_by_responder,
        auto_accept: false,
        default_save_dir: None,
    })?;
    Ok((addr.ip().to_string(), parsed.port, resp))
}

/// Local display signals. The public progress callback reports logical bytes.
/// A file counts only after its final receipt or a verified reuse.
pub(crate) enum Activity {
    Phase(&'static str),
    Reused(u64),
    Payload(u64),
    Confirmed { files: u64, bytes: u64 },
}
type ActivityListener = Arc<dyn Fn(Activity) + Send + Sync>;

/// HTTPS/mTLS client for ZTransfer (`ztransfer/1` + v0.2 extensions).
#[derive(Clone)]
pub struct ZTransferClient {
    pub(crate) server_addr: SocketAddr,
    identity: DeviceIdentity,
    server_fingerprint: String,
    session_secret: [u8; 32],
    tls_connector: TlsConnector,
    pub(crate) channels: Connections,
    single_stream: bool,
    resume_hint: u64,
    activity: Option<ActivityListener>,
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
            channels: Connections::default(),
            single_stream: false,
            resume_hint: 0,
            activity: None,
        })
    }

    /// Limit data requests to one at a time on constrained networks.
    pub fn with_single_stream(mut self, enabled: bool) -> Self {
        self.single_stream = enabled;
        self
    }
    /// Local progress is advisory. The receiver alone determines reuse.
    pub(crate) fn expect_resume(&mut self, bytes: u64) {
        self.resume_hint = bytes;
    }

    pub(crate) fn observe(&mut self, cb: impl Fn(Activity) + Send + Sync + 'static) {
        self.activity = Some(Arc::new(cb));
    }

    fn report(&self, activity: Activity) {
        if let Some(ref cb) = self.activity {
            cb(activity);
        }
    }

    async fn propose(
        &self,
        path: &str,
        headers: HeaderMap,
        body: Bytes,
        needs_consent: bool,
    ) -> Result<(StatusCode, HeaderMap, Bytes)> {
        if needs_consent {
            self.report(Activity::Phase(if self.resume_hint > 0 {
                "checking_resume"
            } else {
                "awaiting_accept"
            }));
        }
        let reply = self.send_raw(Method::POST, path, headers, body).await;
        if needs_consent {
            self.report(Activity::Phase("in_progress"));
        }
        reply
    }

    pub fn with_server_addr(&self, new_addr: SocketAddr) -> Self {
        let mut cloned = self.clone();
        cloned.server_addr = new_addr;
        cloned.channels = Connections::default();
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
        self.notify_stop(transfer_id, false, discard_partial).await
    }

    pub(crate) async fn notify_stop(
        &self,
        transfer_id: &str,
        batch: bool,
        discard_partial: bool,
    ) -> Result<CancelResponse> {
        self.send_stop(
            transfer_id,
            batch,
            StopRequest {
                cancel: CancelRequest { discard_partial },
                source_changed: false,
            },
        )
        .await
    }

    async fn notify_failure(&self, id: &str, batch: bool, error: &CoreError) {
        let source_changed = match error {
            CoreError::SourceFileChanged(_) => true,
            CoreError::Cancelled => false,
            _ => return,
        };
        let body = StopRequest {
            cancel: CancelRequest {
                discard_partial: false,
            },
            source_changed,
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), self.send_stop(id, batch, body)).await;
    }

    async fn send_stop(
        &self,
        transfer_id: &str,
        batch: bool,
        body: StopRequest,
    ) -> Result<CancelResponse> {
        crate::batch::validate_id(transfer_id)?;
        let token = self.make_auth_token(transfer_id, TransferDirection::Upload, 300);
        let mut headers = json_headers();
        headers.insert(HDR_AUTH, token.parse().expect("valid ascii token"));
        let payload = serde_json::to_vec(&body)?;
        let resource = if batch { "batches" } else { "transfers" };
        let path = format!("/api/v1/{resource}/{transfer_id}/cancel");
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

    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<(StatusCode, HeaderMap, Bytes)> {
        let verifying = path.ends_with("/finalize");
        if verifying {
            self.report(Activity::Phase("verifying"));
        }
        if method == Method::PUT && (path.contains("/chunks/") || path.contains("/bundles/")) {
            self.report(Activity::Payload(body.len() as u64));
        }
        let response = self
            .channels
            .request(
                self.server_addr,
                &self.tls_connector,
                Exchange::new(method, path, headers, body).resuming(self.resume_hint),
            )
            .await;
        if verifying {
            self.report(Activity::Phase("in_progress"));
        }
        response
    }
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

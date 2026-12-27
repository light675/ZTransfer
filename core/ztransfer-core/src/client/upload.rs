// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
mod digest;
mod pipeline;
mod resume;
use crate::storage::SourceFile;
use digest::UploadDigest;

impl ZTransferClient {
    /// Execute a full or resumed Upload (Client -> Server) with 3-tier adaptive Zstd compression,
    /// source-version verification, chunk-level SHA-256, retry backoff, and lost-receipt recovery.
    pub async fn upload_file(&self, opts: UploadOptions) -> Result<TransferSummary> {
        self.upload_member(opts, None, None).await
    }

    pub(super) async fn upload_member(
        &self,
        opts: UploadOptions,
        batch_id: Option<String>,
        after: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<TransferSummary> {
        crate::batch::validate_id(&opts.transfer_id)?;
        if opts.cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        let transfer = opts.transfer_id.clone();
        let result = self.send_member(opts, batch_id, after).await;
        if let Err(e) = &result {
            self.notify_failure(&transfer, false, e).await;
        }
        result
    }

    fn reused(&self, opts: &UploadOptions, bytes: u64, total: u64) {
        if bytes == 0 {
            return;
        }
        self.report(Activity::Reused(bytes));
        if let Some(cb) = &opts.progress_cb {
            cb(TransferProgress {
                transfer_id: opts.transfer_id.clone(),
                committed_bytes: bytes,
                total_bytes: total,
                bytes_per_sec: 0.0,
                eta_seconds: None,
            });
        }
    }

    async fn send_member(
        &self,
        opts: UploadOptions,
        batch_id: Option<String>,
        after: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Result<TransferSummary> {
        if opts.cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        let started = Instant::now();
        let src_path = opts.source_path.clone();
        let rel_path = opts.relative_path.clone();
        let chunk_size = opts.chunk_size;

        let (manifest, source) =
            tokio::task::spawn_blocking(move || SourceFile::open(&src_path, &rel_path, chunk_size))
                .await
                .map_err(|e| CoreError::Transport(format!("manifest build failed: {e}")))??;

        if opts.cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }

        let auth_token = opts.override_auth_token.clone().unwrap_or_else(|| {
            self.make_auth_token(
                &opts.transfer_id,
                TransferDirection::Upload,
                opts.token_ttl_secs,
            )
        });

        let propose_req = ProposeTransferRequest {
            batch_id,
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

        let hint = if propose_req.batch_id.is_none() {
            self.resume_hint
        } else {
            0
        };
        let preparation = resume::Preparation::start(source, &opts, &manifest, hint);
        let (status, _, body) = self
            .propose(
                "/api/v1/transfers/propose",
                headers,
                Bytes::from(serde_json::to_vec(&propose_req)?),
                propose_req.batch_id.is_none(),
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

        if propose_resp.transfer_id != opts.transfer_id
            || propose_resp.negotiated_chunk_size != manifest.chunk_size
        {
            return Err(CoreError::InvalidState(
                "接收端返回了错误的任务或分块大小".into(),
            ));
        }
        if opts.cancel_flag.load(Ordering::Acquire)
            && propose_resp.status != TransferStatus::Completed
        {
            return Err(CoreError::Cancelled);
        }
        let (source, prefix) = preparation.settle(&propose_resp).await?;
        let mut digest = UploadDigest::new(source, &opts, &manifest, &propose_resp);
        if propose_resp.status == TransferStatus::Completed {
            let full_sha256 = digest.finish(&opts.source_path, &manifest).await?;
            let final_sha = propose_resp.final_sha256.unwrap_or_default();
            if final_sha != full_sha256 {
                return Err(CoreError::TempFileCorrupted(
                    "server completed transfer digest mismatch".into(),
                ));
            }
            self.reused(&opts, manifest.size_bytes, manifest.size_bytes);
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

        if !propose_resp.committed_chunks.is_empty() {
            self.report(Activity::Phase("checking_resume"));
            let checked =
                resume::verify_receipts(&opts, &manifest, &propose_resp, digest, prefix).await;
            self.report(Activity::Phase("in_progress"));
            digest = checked?;
        } else if propose_resp.committed_bytes != 0 {
            return Err(CoreError::InvalidState("接收端记录的已传长度不一致".into()));
        }

        let committed_set: HashSet<u64> = propose_resp.committed_chunks.into_iter().collect();
        let skipped = committed_set.len() as u64;
        self.reused(&opts, propose_resp.committed_bytes, manifest.size_bytes);

        let (chunks_transferred, saved, digest) = pipeline::transmit(
            self,
            &opts,
            &manifest,
            committed_set,
            propose_resp.committed_bytes,
            digest,
        )
        .await?;
        if let Some(release) = after {
            // Wait without holding a socket. Recheck the source after waiting.
            release.await.map_err(|_| CoreError::Cancelled)?;
        }
        let full_sha256 = digest.finish(&opts.source_path, &manifest).await?;
        if opts.cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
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

        if fin_resp.status != TransferStatus::Completed
            || fin_resp.transfer_id != opts.transfer_id
            || fin_resp.final_sha256 != full_sha256
        {
            return Err(CoreError::ChecksumMismatch(
                "接收端完成回执与源文件不一致".into(),
            ));
        }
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
            compression_saved_bytes: saved,
        })
    }
}

use crate::compression::EncodedPayload;
use std::sync::atomic::AtomicU64;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

struct PreparedChunk {
    index: u64,
    offset: u64,
    len: u32,
    sha: String,
    encoded: EncodedPayload,
}

type Prepared = (u64, UploadDigest);

/// A one-slot queue overlaps disk, digest and optional compression with the
/// bounded network window. Only authenticated durable receipts count.
fn prepare_chunks(
    opts: &UploadOptions,
    manifest: &FileManifest,
    committed: HashSet<u64>,
    mut digest: UploadDigest,
    spares: std::sync::mpsc::Receiver<Vec<u8>>,
) -> (
    mpsc::Receiver<PreparedChunk>,
    JoinHandle<Result<Prepared>>,
    Arc<AtomicU64>,
) {
    let path = opts.source_path.clone();
    let manifest = manifest.clone();
    let order = opts.custom_chunk_order.clone();
    let cancel = opts.cancel_flag.clone();
    let rate = Arc::new(AtomicU64::new(0));
    let observed = rate.clone();
    let (tx, rx) = mpsc::channel(1);
    let handle = tokio::task::spawn_blocking(move || {
        let mut codec = AdaptiveCompressor::for_path(&manifest.relative_path);
        let plan: Box<dyn Iterator<Item = u64>> = match order {
            Some(order) => Box::new(order.into_iter()),
            None => Box::new((0..manifest.total_chunks).filter(|i| !committed.contains(i))),
        };
        let mut data = Vec::new();
        for index in plan {
            if tx.is_closed() || cancel.load(Ordering::SeqCst) {
                return Err(CoreError::Cancelled);
            }
            crate::storage::check_source_version(&path, &manifest)?;
            let (offset, len) = manifest.chunk_bounds(index)?;
            if data.capacity() == 0 {
                data = spares.try_recv().unwrap_or_default();
            }
            let sha = digest.read(offset, len as usize, &mut data)?;
            let speed = observed.load(Ordering::Relaxed);
            let encoded = codec.encode_reusing(&mut data, (speed != 0).then_some(speed as f64));
            tx.blocking_send(PreparedChunk {
                index,
                offset,
                len,
                sha,
                encoded,
            })
            .map_err(|_| CoreError::Cancelled)?;
        }
        Ok((codec.saved_bytes(), digest))
    });
    (rx, handle, rate)
}

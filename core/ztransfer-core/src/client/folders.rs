// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

mod bundles;
mod members;
use super::*;

impl crate::compression::ScannedBatch {
    pub(crate) fn is_standalone_file(&self) -> bool {
        self.total_files == 1
            && self.top_level_folder.is_none()
            && self.empty_dirs.is_empty()
            && self.large_files.len() == 1
            && !self.large_files[0].relative_path.contains('/')
    }
}

impl ZTransferClient {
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
        let inputs_owned = inputs.to_vec();
        let scanned = tokio::task::spawn_blocking(move || scan_transfer_inputs(&inputs_owned))
            .await
            .map_err(|e| CoreError::Transport(format!("folder scan failed: {e}")))??;

        self.upload_scanned(
            batch_id,
            &scanned,
            chunk_size,
            conflict_policy,
            cancel_flag,
            progress_cb,
        )
        .await
    }

    pub(crate) async fn upload_scanned(
        &self,
        batch_id: String,
        scanned: &crate::compression::ScannedBatch,
        chunk_size: u32,
        conflict_policy: ConflictPolicy,
        cancel_flag: Arc<AtomicBool>,
        progress_cb: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
    ) -> Result<BatchUploadSummary> {
        let eff_chunk = if chunk_size == 0 {
            DEFAULT_CHUNK_SIZE
        } else {
            chunk_size
        };
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(CoreError::Cancelled);
        }
        if scanned.is_standalone_file() {
            let file = &scanned.large_files[0];
            let summary = self
                .upload_file(UploadOptions {
                    transfer_id: batch_id.clone(),
                    source_path: file.source_path.clone(),
                    relative_path: file.relative_path.clone(),
                    chunk_size: eff_chunk,
                    conflict_policy,
                    token_ttl_secs: 600,
                    max_retries: 3,
                    cancel_flag,
                    custom_chunk_order: None,
                    override_auth_token: None,
                    progress_cb,
                })
                .await?;
            return Ok(BatchUploadSummary {
                batch_id,
                resolved_root_folder: None,
                empty_dirs_created: 0,
                small_bundles_sent: 0,
                large_files_sent: 1,
                total_files: 1,
                total_bytes: summary.total_bytes,
                compression_saved_bytes: summary.compression_saved_bytes,
                elapsed_ms: summary.elapsed_ms,
            });
        }
        let result = self
            .send_folder(
                &batch_id,
                scanned,
                eff_chunk,
                conflict_policy,
                cancel_flag,
                progress_cb,
            )
            .await;
        if let Err(e) = &result {
            self.notify_failure(&batch_id, true, e).await;
        }
        result
    }

    async fn send_folder(
        &self,
        id: &str,
        scanned: &crate::compression::ScannedBatch,
        eff_chunk: u32,
        conflict_policy: ConflictPolicy,
        cancel_flag: Arc<AtomicBool>,
        progress_cb: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
    ) -> Result<BatchUploadSummary> {
        let started = Instant::now();
        let batch_id = id.to_owned();
        let token = self.make_auth_token(&batch_id, TransferDirection::Upload, 3600);
        let mut prop_headers = json_headers();
        prop_headers.insert(HDR_AUTH, token.parse().unwrap());
        let prop_req = ProposeBatchRequest {
            plan: Some(scanned.into()),
            protocol_version: PROTOCOL_VERSION,
            batch_id: batch_id.clone(),
            top_level_folder: scanned.top_level_folder.clone(),
            empty_dirs: scanned.empty_dirs.clone(),
            total_files: scanned.total_files,
            total_bytes: scanned.total_bytes,
            total_bundles: scanned.small_file_bundles.len() as u64,
            conflict_policy,
        };
        prop_req.validate_plan()?;
        let (status, _, body) = self
            .propose(
                "/api/v1/batches/propose",
                prop_headers,
                Bytes::from(serde_json::to_vec(&prop_req)?),
                true,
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

        if prop_resp.batch_id != batch_id {
            return Err(CoreError::InvalidState("接收清单编号不匹配".into()));
        }
        let receipts = bundles::receipts(&prop_resp, scanned.small_file_bundles.len())?;
        let mut progress = self
            .upload_bundles(
                &batch_id,
                scanned,
                &receipts,
                &cancel_flag,
                progress_cb.as_ref(),
            )
            .await?;
        members::Members {
            id: &batch_id,
            scan: scanned,
            resolved: prop_resp.resolved_root_folder.as_deref(),
            chunk_size: eff_chunk,
            policy: conflict_policy,
            cancel: cancel_flag,
            progress: progress_cb,
        }
        .send(self, &mut progress)
        .await?;

        Ok(BatchUploadSummary {
            batch_id,
            resolved_root_folder: prop_resp.resolved_root_folder,
            empty_dirs_created: prop_resp.empty_dirs_created,
            small_bundles_sent: progress.sent,
            large_files_sent: scanned.large_files.len(),
            total_files: scanned.total_files,
            total_bytes: scanned.total_bytes,
            compression_saved_bytes: progress.saved,
            elapsed_ms: started.elapsed().as_millis(),
        })
    }
}

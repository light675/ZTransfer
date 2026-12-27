// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
mod window;

impl ZTransferClient {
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
        crate::batch::validate_id(&opts.transfer_id)?;
        let started = Instant::now();
        let receipt_lock = Arc::new(local_store.lock_task(&opts.transfer_id).await);
        if opts.cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        let offers = self.list_offers().await?;
        let offer = offers
            .into_iter()
            .find(|o| o.transfer_id == opts.transfer_id)
            .ok_or_else(|| CoreError::TransferNotFound(opts.transfer_id.clone()))?;
        offer.manifest.validate()?;
        crate::path_safety::validate_relative_path(&offer.manifest.relative_path)?;

        let record = match local_store.get_transfer(&opts.transfer_id)? {
            Some(existing) => {
                if existing.direction != TransferDirection::Pull
                    || existing.peer_fingerprint != self.server_fingerprint
                {
                    return Err(CoreError::AuthInvalidOrExpired(
                        "该拉取任务属于另一设备".into(),
                    ));
                }
                if existing.manifest != offer.manifest {
                    return Err(CoreError::SourceFileChanged(
                        "拉取任务的源版本已变化".into(),
                    ));
                }
                if existing.status == TransferStatus::Rejected {
                    return Err(CoreError::TransferRejected("已拒绝".into()));
                }
                let local = local_store.clone();
                let expected = offer.expected_file_sha256.clone();
                let checking = receipt_lock.clone();
                let existing = tokio::task::spawn_blocking(move || -> Result<TransferRecord> {
                    let _lock = checking;
                    let rec = local.checked_resume(existing)?;
                    if rec.status != TransferStatus::Completed
                        && rec.candidate_final_path.is_some()
                        && !PathBuf::from(&rec.temp_path).try_exists()?
                    {
                        if local.recover_moved(&rec, &expected)?.is_some() {
                            return local.get_transfer(&rec.transfer_id)?.ok_or_else(|| {
                                CoreError::TransferNotFound(rec.transfer_id.clone())
                            });
                        }
                        return Err(CoreError::TempFileCorrupted(
                            "旧版拉取任务的交付文件已变化".into(),
                        ));
                    }
                    Ok(rec)
                })
                .await
                .map_err(|e| CoreError::InvalidState(format!("恢复检查失败，{e}")))??;
                if existing.status == TransferStatus::Completed {
                    if existing.final_sha256.as_deref() != Some(offer.expected_file_sha256.as_str())
                    {
                        return Err(CoreError::SourceFileChanged(
                            "已完成文件摘要与拉取清单不符".into(),
                        ));
                    }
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
                existing
            }
            None => {
                opts.fault_injector
                    .trigger(FaultPoint::SimulatedDiskFull, None)?;
                local_store.check_receive_space(
                    &opts.receive_dir,
                    offer.manifest.size_bytes,
                    offer.manifest.size_bytes,
                )?;
                let rec = TransferRecord {
                    transfer_id: opts.transfer_id.clone(),
                    direction: TransferDirection::Pull,
                    peer_fingerprint: self.server_fingerprint.clone(),
                    manifest: offer.manifest.clone(),
                    conflict_policy: opts.conflict_policy,
                    status: TransferStatus::InProgress,
                    committed_bytes: 0,
                    temp_path: String::new(),
                    candidate_final_path: None,
                    final_path: None,
                    final_sha256: None,
                    last_error: None,
                };
                local_store.begin_receive(rec, None, &opts.receive_dir)?
            }
        };

        self.respond_offer(&opts.transfer_id, true, None)
            .await
            .inspect_err(|e| local_store.receive_failed(&opts.transfer_id, e))?;

        let committed_set: HashSet<u64> = local_store
            .get_committed_chunks(&opts.transfer_id)?
            .into_iter()
            .collect();
        let skipped = committed_set.len() as u64;
        let mut missing =
            (0..offer.manifest.total_chunks).filter(|idx| !committed_set.contains(idx));

        let mut chunks_transferred: u64 = 0;
        let mut session_bytes: u64 = 0;
        let mut savings = 0u64;
        let mut window = window::Window::new(self, &opts, &offer.manifest);
        while let Some(download) = window
            .next(&mut missing)
            .await
            .inspect_err(|err| local_store.receive_failed(&record.transfer_id, err))?
        {
            let length = download.chunk.raw.len() as u64;
            let local = local_store.clone();
            let fi = opts.fault_injector.clone();
            let receipt = record.clone();
            let writing = receipt_lock.clone();
            let (_, committed_bytes) = tokio::task::spawn_blocking(move || {
                let _lock = writing;
                download.chunk.commit(&local, &fi, &receipt)
            })
            .await
            .map_err(|e| CoreError::Transport(format!("拉取写盘失败，{e}")))??;
            chunks_transferred += 1;
            session_bytes += length;
            savings += download.saved;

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

        let part = local_store
            .owned_stage(&record.transfer_id, Path::new(&record.temp_path))
            .inspect_err(|e| local_store.receive_failed(&record.transfer_id, e))?;
        let checking = receipt_lock.clone();
        let (actual_size, actual_sha) = tokio::task::spawn_blocking(move || {
            let _lock = checking;
            crate::storage::hash_handle(part, None)
        })
        .await
        .map_err(|e| CoreError::Transport(format!("pull hash task failed: {e}")))?
        .inspect_err(|e| local_store.receive_failed(&record.transfer_id, e))?;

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

        let local = local_store.clone();
        let digest = actual_sha.clone();
        let fi = opts.fault_injector.clone();
        let dest_path = tokio::task::spawn_blocking(move || {
            let _lock = receipt_lock;
            local.publish_transfer(&record, &digest, &fi)
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("拉取保存失败，{e}")))??;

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
            compression_saved_bytes: savings,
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
}

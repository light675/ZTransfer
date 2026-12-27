// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Overlap one following bundle read with the current request. Only a
//! verified receipt advances progress. Never queue a second publication.
use super::*;
use crate::compression::{
    pack_cancellable, recheck_bundle, EncodedPayload, ScannedBatch, ScannedFile,
};
use std::collections::HashMap;

type Receipts = HashMap<usize, String>;

pub(super) fn receipts(reply: &ProposeBatchResponse, count: usize) -> Result<Receipts> {
    let ids = &reply.committed_bundles;
    let hashes = &reply.committed_bundle_hashes;
    let invalid = || CoreError::InvalidState("接收端返回的小文件清单不完整，请重新连接".into());
    if ids.len() > count || (!hashes.is_empty() && hashes.len() != ids.len()) {
        return Err(invalid());
    }
    let mut result = HashMap::with_capacity(ids.len());
    for (position, id) in ids.iter().enumerate() {
        if *id >= count as u64 {
            return Err(invalid());
        }
        let digest = hashes.get(position).map(String::as_str).unwrap_or("");
        if !hashes.is_empty()
            && (digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        if result
            .insert(*id as usize, digest.to_ascii_lowercase())
            .is_some()
        {
            return Err(invalid());
        }
    }
    // Old peers omitted the hash list. Re-submit idempotently and never
    // infer a verified skip merely from the peer's numeric bundle index.
    if hashes.is_empty() {
        result.clear();
    }
    Ok(result)
}

#[derive(Default)]
pub(super) struct Progress {
    pub(super) bytes: u64,
    pub(super) files: u64,
    pub(super) sent: usize,
    pub(super) saved: u64,
    reused: u64,
}

enum Ready {
    Reuse,
    Send {
        sha: String,
        encoded: EncodedPayload,
        saved: u64,
    },
}

async fn prepare(
    files: &[ScannedFile],
    receipt: Option<&String>,
    cancel: &Arc<AtomicBool>,
) -> Result<Ready> {
    let stop = cancel.clone();
    let files = files.to_vec();
    let expected = receipt.cloned();
    tokio::task::spawn_blocking(move || {
        let raw = pack_cancellable(&files, &stop)?;
        let sha = sha256_bytes(&raw);
        if let Some(wanted) = expected {
            if sha != wanted {
                return Err(CoreError::SourceFileChanged(
                    "已传的小文件内容变化，请重新发送".into(),
                ));
            }
            return Ok(Ready::Reuse);
        }
        if stop.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        let mut comp = AdaptiveCompressor::for_bundle();
        let encoded = comp.encode_owned(raw, None);
        Ok(Ready::Send {
            sha,
            encoded,
            saved: comp.saved_bytes(),
        })
    })
    .await
    .map_err(|e| CoreError::Transport(format!("小文件打包失败，{e}")))?
}

async fn check_after_wait(files: &[ScannedFile], cancel: &Arc<AtomicBool>) -> Result<()> {
    let files = files.to_vec();
    let stop = cancel.clone();
    tokio::task::spawn_blocking(move || recheck_bundle(&files, &stop))
        .await
        .map_err(|e| CoreError::InvalidState(format!("核对小文件失败，{e}")))?
}

impl ZTransferClient {
    async fn put_bundle(
        &self,
        id: &str,
        index: usize,
        count: usize,
        ready: Ready,
    ) -> Result<Option<u64>> {
        let Ready::Send {
            sha,
            encoded,
            saved,
        } = ready
        else {
            return Ok(None);
        };
        let mut headers = HeaderMap::new();
        let token = self.make_auth_token(id, TransferDirection::Upload, 600);
        headers.insert(HDR_AUTH, token.parse().unwrap());
        headers.insert(HDR_RAW_LENGTH, encoded.raw_len.to_string().parse().unwrap());
        headers.insert(HDR_COMPRESSION, encoded.algo.as_str().parse().unwrap());
        headers.insert(HDR_CHUNK_SHA256, sha.parse().unwrap());
        let path = format!("/api/v1/batches/{id}/bundles/{index}");
        let (status, _, body) = self
            .send_raw(Method::PUT, &path, headers, Bytes::from(encoded.wire_bytes))
            .await?;
        let ack: BundleAckResponse = parse_json_or_err(status, &body)?;
        if ack.batch_id != id || ack.bundle_index != index as u64 || ack.files_committed != count {
            return Err(CoreError::InvalidState("接收端小文件回执不匹配".into()));
        }
        Ok(Some(saved))
    }

    pub(super) async fn upload_bundles(
        &self,
        id: &str,
        scanned: &ScannedBatch,
        committed: &Receipts,
        cancel: &Arc<AtomicBool>,
        on_progress: Option<&Arc<dyn Fn(TransferProgress) + Send + Sync>>,
    ) -> Result<Progress> {
        let groups = &scanned.small_file_bundles;
        let mut completed = Progress::default();
        let start = Instant::now();
        let mut pending = None;
        for (index, files) in groups.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(CoreError::Cancelled);
            }
            let ready = if let Some(candidate) = pending.take() {
                // The previous send could have taken seconds. Revalidate
                // length, timestamp and file type after its receipt.
                let candidate = candidate?;
                check_after_wait(files, cancel).await?;
                candidate
            } else {
                prepare(files, committed.get(&index), cancel).await?
            };
            if cancel.load(Ordering::Acquire) {
                return Err(CoreError::Cancelled);
            }
            let size: u64 = files.iter().map(|f| f.size_bytes).sum();
            let saved = if matches!(ready, Ready::Reuse) {
                None
            } else if let Some(next) = groups.get(index + 1) {
                // Wait for both workers even on failure. If the following
                // read fails, publish the current receipt before returning it.
                let (ack, prepared) = tokio::join!(
                    self.put_bundle(id, index, files.len(), ready),
                    prepare(next, committed.get(&(index + 1)), cancel)
                );
                pending = Some(prepared);
                ack?
            } else {
                self.put_bundle(id, index, files.len(), ready).await?
            };
            if let Some(amount) = saved {
                completed.saved += amount;
                completed.sent += 1;
            } else {
                completed.reused += size;
                self.report(Activity::Reused(size));
            }
            completed.bytes += size;
            completed.files += files.len() as u64;
            self.report(Activity::Confirmed {
                files: completed.files,
                bytes: completed.bytes,
            });
            if let Some(cb) = on_progress {
                let bps = (completed.bytes - completed.reused) as f64
                    / start.elapsed().as_secs_f64().max(0.001);
                let remaining = scanned.total_bytes.saturating_sub(completed.bytes);
                cb(TransferProgress {
                    transfer_id: id.to_owned(),
                    committed_bytes: completed.bytes,
                    total_bytes: scanned.total_bytes,
                    bytes_per_sec: bps,
                    eta_seconds: if bps > 0.0 {
                        Some(remaining as f64 / bps)
                    } else {
                        None
                    },
                });
            }
        }
        Ok(completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_or_legacy_receipts_cannot_skip_a_changed_member() {
        let mut reply = ProposeBatchResponse {
            batch_id: "bid".into(),
            accepted: true,
            resolved_root_folder: None,
            committed_bundles: vec![1, 0],
            committed_bundle_hashes: Vec::new(),
            empty_dirs_created: 0,
            reason: None,
        };
        assert!(receipts(&reply, 2).unwrap().is_empty());
        reply.committed_bundle_hashes.push("ab".repeat(32));
        assert!(receipts(&reply, 2).is_err());
        reply.committed_bundle_hashes.push("x".repeat(64));
        assert!(receipts(&reply, 2).is_err());
        reply.committed_bundle_hashes[1] = "CD".repeat(32);
        let got = receipts(&reply, 2).unwrap();
        assert_eq!(got.get(&0), Some(&"cd".repeat(32)));
        assert_eq!(got.get(&1), Some(&"ab".repeat(32)));
        reply.committed_bundles[0] = 0;
        assert!(receipts(&reply, 2).is_err());
        reply.committed_bundles[0] = 2;
        assert!(receipts(&reply, 2).is_err());
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Read a locally acknowledged prefix while the receiver rechecks its own
//! disk. A UI checkpoint is only a read-ahead hint. Every reused chunk must
//! be covered by the authenticated receiver's current receipt set.

use super::*;
use crate::protocol::ResumeDigest;
use sha2::{Digest, Sha256};

pub(super) enum Preparation {
    Ready(SourceFile),
    Reading(Reader),
}

pub(super) struct Reader {
    count: u64,
    stop: Arc<AtomicBool>,
    task: JoinHandle<Result<(SourceFile, Prefix)>>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Prefix {
    count: u64,
    bytes: u64,
    whole: Sha256,
    proof: ResumeDigest,
}

fn covers(count: u64, reply: &ProposeTransferResponse) -> bool {
    reply.status != TransferStatus::Completed
        && reply.committed_set_sha256.is_some()
        && (reply.committed_chunks.len() as u64) >= count
        && reply
            .committed_chunks
            .iter()
            .copied()
            .eq(0..reply.committed_chunks.len() as u64)
}

impl Preparation {
    pub(super) fn start(
        source: SourceFile,
        opts: &UploadOptions,
        manifest: &FileManifest,
        hint: u64,
    ) -> Self {
        if hint < 32 * 1024 * 1024
            || hint > manifest.size_bytes
            || opts.custom_chunk_order.is_some()
            || !source.has_change_time()
        {
            return Self::Ready(source);
        }
        let count = hint / u64::from(manifest.chunk_size);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let cancel = opts.cancel_flag.clone();
        let manifest = manifest.clone();
        let task = tokio::task::spawn_blocking(move || {
            let mut whole = Sha256::new();
            let mut proof = ResumeDigest::new();
            let mut scratch = Vec::new();
            let mut bytes = 0;
            let mut scanned = 0;
            for index in 0..count {
                if flag.load(Ordering::Relaxed) || cancel.load(Ordering::Acquire) {
                    break;
                }
                let (offset, len) = manifest.chunk_bounds(index)?;
                source.read_into(offset, len as usize, &mut scratch)?;
                whole.update(&scratch);
                proof.append(index, &sha256_bytes(&scratch));
                bytes += u64::from(len);
                scanned += 1;
            }
            Ok((
                source,
                Prefix {
                    count: scanned,
                    whole,
                    proof,
                    bytes,
                },
            ))
        });
        Self::Reading(Reader { count, stop, task })
    }

    pub(super) async fn settle(
        self,
        reply: &ProposeTransferResponse,
    ) -> Result<(SourceFile, Option<Prefix>)> {
        let mut reader = match self {
            Self::Ready(source) => return Ok((source, None)),
            Self::Reading(r) => r,
        };
        let eligible = covers(reader.count, reply);
        if !eligible {
            reader.stop.store(true, Ordering::Relaxed);
        }
        let (source, prefix) = (&mut reader.task)
            .await
            .map_err(|e| CoreError::Transport(format!("读取续传数据失败，{e}")))??;
        let matched = eligible && prefix.count == reader.count;
        Ok((source, matched.then_some(prefix)))
    }
}

pub(super) async fn verify_receipts(
    opts: &UploadOptions,
    manifest: &FileManifest,
    reply: &ProposeTransferResponse,
    mut digest: UploadDigest,
    prefix: Option<Prefix>,
) -> Result<UploadDigest> {
    let Some(summary) = reply.committed_set_sha256.clone() else {
        verify_sample_chunks_against_source(
            &opts.source_path,
            manifest,
            &reply.committed_sample_hashes,
        )
        .await?;
        return Ok(digest);
    };
    let indices = reply.committed_chunks.clone();
    let expected = reply.committed_bytes;
    let cancel = opts.cancel_flag.clone();
    let manifest = manifest.clone();
    tokio::task::spawn_blocking(move || {
        let (mut proof, mut bytes, skip) = if let Some(p) = prefix {
            digest.continue_from(p.whole, p.bytes)?;
            (p.proof, p.bytes, p.count as usize)
        } else {
            (ResumeDigest::new(), 0, 0)
        };
        let mut last = (skip as u64).checked_sub(1);
        let mut chunk = Vec::new();
        for index in indices.into_iter().skip(skip) {
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::Cancelled);
            }
            if last.is_some_and(|v| index <= v) {
                return Err(CoreError::InvalidState("分块回执重复或乱序".into()));
            }
            let (offset, len) = manifest.chunk_bounds(index)?;
            let sha = digest.read(offset, len as usize, &mut chunk)?;
            proof.append(index, &sha);
            bytes += u64::from(len);
            last = Some(index);
        }
        if bytes != expected {
            return Err(CoreError::InvalidState("已传字节数与分块清单不符".into()));
        }
        if proof.finish() != summary {
            return Err(CoreError::SourceFileChanged(
                "原文件中已传部分发生变化，旧任务已停止".into(),
            ));
        }
        Ok(digest)
    })
    .await
    .map_err(|e| CoreError::InvalidState(format!("核对续传数据失败，{e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipts(indices: &[u64], digest: Option<String>) -> ProposeTransferResponse {
        ProposeTransferResponse {
            committed_set_sha256: digest,
            accepted: true,
            transfer_id: "test".into(),
            status: TransferStatus::InProgress,
            negotiated_chunk_size: 4096,
            committed_chunks: indices.to_vec(),
            committed_bytes: indices.len() as u64 * 4096,
            committed_sample_hashes: vec![],
            final_sha256: None,
            final_path: None,
            reason: None,
        }
    }

    #[test]
    fn hint_requires_complete_authoritative_prefix() {
        let proof = || Some("a".repeat(64));
        assert!(covers(2, &receipts(&[0, 1, 2], proof())));
        assert!(!covers(2, &receipts(&[0, 1], None)));
        for set in [&[0][..], &[0, 2], &[0, 1, 1], &[0, 2, 1], &[0, 1, 4]] {
            assert!(!covers(2, &receipts(set, proof())));
        }
        let mut done = receipts(&[0, 1], proof());
        done.status = TransferStatus::Completed;
        assert!(!covers(2, &done));
    }

    #[tokio::test]
    async fn prechecked_prefix_still_needs_the_full_receipt_summary_and_length() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("file");
        let bytes: Vec<_> = (0..8301).map(|v| (v % 181) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let opts = UploadOptions {
            transfer_id: "test".into(),
            relative_path: "file".into(),
            source_path: path.clone(),
            chunk_size: 4096,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 90,
            max_retries: 1,
            cancel_flag: Default::default(),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        };
        for scenario in 0..3 {
            let (manifest, source) = SourceFile::open(&path, "file", 4096).unwrap();
            let mut proof = ResumeDigest::new();
            proof.append(0, &sha256_bytes(&bytes[..4096]));
            proof.append(1, &sha256_bytes(&bytes[4096..8192]));
            let mut r = receipts(&[0, 1], Some(proof.finish()));
            if scenario == 1 {
                r.committed_bytes -= 1;
            }
            if scenario == 2 {
                r.committed_set_sha256 = Some("0".repeat(64));
            }
            let mut first = ResumeDigest::new();
            first.append(0, &sha256_bytes(&bytes[..4096]));
            let prefix = Prefix {
                whole: Sha256::new().chain_update(&bytes[..4096]),
                count: 1,
                bytes: 4096,
                proof: first,
            };
            let mut digest = UploadDigest::new(source, &opts, &manifest, &r);
            let outcome = verify_receipts(&opts, &manifest, &r, digest, Some(prefix)).await;
            match scenario {
                1 => assert!(matches!(outcome, Err(CoreError::InvalidState(_)))),
                2 => assert!(matches!(outcome, Err(CoreError::SourceFileChanged(_)))),
                _ => {
                    digest = outcome.unwrap();
                    let mut buffer = vec![];
                    digest.read(8192, 109, &mut buffer).unwrap();
                    assert_eq!(
                        digest.finish(&path, &manifest).await.unwrap(),
                        sha256_bytes(&bytes)
                    );
                }
            }
        }
    }
}

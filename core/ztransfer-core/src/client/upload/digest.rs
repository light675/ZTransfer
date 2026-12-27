// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Feed the whole-file digest from the same bytes used for chunk checksums.
//! Retries resend prepared bytes; neither retries nor out-of-order ACKs
//! advance the digest. A sparse or legacy resume uses an independent pass.

use super::*;
use sha2::{Digest, Sha256};

enum Whole {
    Sequential { hash: Sha256, next: u64 },
    Independent(DigestTask),
}

pub(super) struct UploadDigest {
    source: SourceFile,
    whole: Whole,
}

impl UploadDigest {
    pub(super) fn new(
        source: SourceFile,
        opts: &UploadOptions,
        manifest: &FileManifest,
        reply: &ProposeTransferResponse,
    ) -> Self {
        let prefix = reply.committed_chunks.is_empty()
            || (reply.committed_set_sha256.is_some()
                && reply
                    .committed_chunks
                    .iter()
                    .copied()
                    .eq(0..reply.committed_chunks.len() as u64));
        let whole = if opts.custom_chunk_order.is_none()
            && prefix
            && reply.status != TransferStatus::Completed
            && source.has_change_time()
        {
            Whole::Sequential {
                hash: Sha256::new(),
                next: 0,
            }
        } else {
            Whole::Independent(DigestTask::start(
                opts.source_path.clone(),
                manifest.size_bytes,
            ))
        };
        Self { source, whole }
    }

    pub(super) fn continue_from(&mut self, hash: Sha256, next: u64) -> Result<()> {
        match self.whole {
            Whole::Sequential { next: 0, .. } => {
                self.whole = Whole::Sequential { hash, next };
                Ok(())
            }
            _ => Err(CoreError::InvalidState("无法合并已核对的续传进度".into())),
        }
    }

    pub(super) fn read(&mut self, offset: u64, len: usize, data: &mut Vec<u8>) -> Result<String> {
        self.source.read_into(offset, len, data)?;
        if let Whole::Sequential { hash, next } = &mut self.whole {
            if *next != offset {
                return Err(CoreError::InvalidState("文件摘要分块顺序异常".into()));
            }
            hash.update(&*data);
            *next = next
                .checked_add(data.len() as u64)
                .ok_or_else(|| CoreError::InvalidChunkBounds("文件位置超出范围".into()))?;
            // At byte zero the rolling file hash represents this chunk
            // exactly. Finalize a clone and retain the live file digest.
            if offset == 0 {
                return Ok(hex::encode(hash.clone().finalize()));
            }
        }
        Ok(sha256_bytes(data))
    }

    pub(super) async fn finish(self, path: &Path, manifest: &FileManifest) -> Result<String> {
        let digest = match self.whole {
            Whole::Independent(task) => task.finish().await?,
            Whole::Sequential { next, hash } if next == manifest.size_bytes => {
                hex::encode(hash.finalize())
            }
            Whole::Sequential { .. } => {
                return Err(CoreError::InvalidState("未读完全部数据，停止提交".into()))
            }
        };
        let path = path.to_owned();
        let manifest = manifest.clone();
        tokio::task::spawn_blocking(move || self.source.verify(&path, &manifest))
            .await
            .map_err(|e| CoreError::Transport(format!("重新检查源文件失败，{e}")))??;
        Ok(digest)
    }
}

// Fallback only. Start after consent and stop on cancellation.
struct DigestTask {
    stop: Arc<AtomicBool>,
    task: JoinHandle<Result<String>>,
}
impl Drop for DigestTask {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
impl DigestTask {
    fn start(path: PathBuf, size: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let task = tokio::task::spawn_blocking(move || {
            let (count, digest) = crate::storage::hash_until_cancelled(&path, Some(&flag))?;
            if count != size {
                return Err(CoreError::SourceFileChanged(
                    "计算摘要时文件大小发生改变".into(),
                ));
            }
            Ok(digest)
        });
        Self { stop, task }
    }
    async fn finish(mut self) -> Result<String> {
        (&mut self.task)
            .await
            .map_err(|e| CoreError::Transport(format!("文件摘要线程失败，{e}")))?
    }
}

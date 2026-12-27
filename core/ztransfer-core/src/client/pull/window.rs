// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Fetch at most two missing chunks in parallel. Only reads may complete
//! out of order. A single caller owns the ordered flush and receipt path.
use super::*;
use crate::store::VerifiedChunk;
use std::collections::VecDeque;
use tokio::task::JoinHandle;

struct Source {
    client: ZTransferClient,
    id: String,
    ttl: i64,
    retries: u32,
    manifest: FileManifest,
    cancel: Arc<AtomicBool>,
}

pub(super) struct Download {
    pub chunk: VerifiedChunk,
    pub saved: u64,
    compressed: bool,
}

pub(super) struct Window {
    source: Arc<Source>,
    limit: usize,
    pending: VecDeque<JoinHandle<Result<Download>>>,
    compress: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        // Dropping a bare JoinHandle would detach the request. No task in
        // this queue has write access to the file or SQLite connection.
        for task in &self.pending {
            task.abort();
        }
    }
}

impl Window {
    pub(super) fn new(
        client: &ZTransferClient,
        opts: &PullOptions,
        manifest: &FileManifest,
    ) -> Self {
        let limit = if !client.single_stream
            && manifest.chunk_size <= DEFAULT_CHUNK_SIZE
            && manifest.size_bytes >= 32 * 1024 * 1024
            && client.channels.width() >= 2
        {
            2
        } else {
            1
        };
        Self {
            source: Arc::new(Source {
                client: client.clone(),
                id: opts.transfer_id.clone(),
                ttl: opts.token_ttl_secs,
                retries: opts.max_retries,
                manifest: manifest.clone(),
                cancel: opts.cancel_flag.clone(),
            }),
            limit,
            pending: VecDeque::with_capacity(limit),
            compress: true,
        }
    }

    fn fill(&mut self, missing: &mut impl Iterator<Item = u64>) {
        while self.pending.len() < self.limit {
            let Some(index) = missing.next() else { break };
            let source = self.source.clone();
            let compress = self.compress;
            self.pending.push_back(tokio::spawn(async move {
                source.download(index, compress).await
            }));
        }
    }

    pub(super) async fn next(
        &mut self,
        missing: &mut impl Iterator<Item = u64>,
    ) -> Result<Option<Download>> {
        self.source.check_cancelled()?;
        self.fill(missing);
        let Some(first) = self.pending.front_mut() else {
            return Ok(None);
        };
        // Check cancellation even when the server is no longer answering.
        // A join handle can safely be polled again after a timeout.
        let data = loop {
            if let Ok(joined) = tokio::time::timeout(Duration::from_millis(120), &mut *first).await
            {
                break joined.map_err(|e| CoreError::Transport(format!("读取分块失败，{e}")))??;
            }
            self.source.check_cancelled()?;
        };
        self.pending.pop_front();
        self.source.check_cancelled()?;
        self.compress &= data.compressed;
        // Refill before the serial disk write, keeping at most one local
        // block plus two network blocks. Low-memory mode keeps one total.
        if self.limit > 1 {
            self.fill(missing);
        }
        Ok(Some(data))
    }
}

impl Source {
    fn check_cancelled(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(CoreError::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn download(&self, index: u64, compress: bool) -> Result<Download> {
        let mut attempt = 0u32;
        loop {
            self.check_cancelled()?;
            match self.request(index, compress).await {
                Err(e) if is_retryable(&e) && attempt < self.retries => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(50 << attempt.min(5))).await;
                }
                result => return result,
            }
        }
    }

    async fn request(&self, chunk_index: u64, compress: bool) -> Result<Download> {
        let (expected_offset, expected_len) = self.manifest.chunk_bounds(chunk_index)?;
        let token = self
            .client
            .make_auth_token(&self.id, TransferDirection::Pull, self.ttl);
        let mut headers = HeaderMap::new();
        headers.insert(HDR_AUTH, token.parse().unwrap());
        if compress {
            headers.insert(
                "x-ztransfer-accept-compression",
                http::HeaderValue::from_static("zstd"),
            );
        }
        let path = format!("/api/v1/offers/{}/chunks/{chunk_index}", self.id);
        let (status, resp_headers, chunk_bytes) = self
            .client
            .send_raw(Method::GET, &path, headers, Bytes::new())
            .await?;
        if status != StatusCode::OK {
            let error = serde_json::from_slice::<ApiError>(&chunk_bytes).unwrap_or_else(|_| {
                ApiError::new(
                    crate::error::ErrorCode::InternalError,
                    format!("HTTP {status}"),
                    false,
                )
            });
            return Err(CoreError::from_api_error(error));
        }
        self.check_cancelled()?;
        let hdr_sha = resp_headers
            .get(HDR_CHUNK_SHA256)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| CoreError::ChecksumMismatch("missing chunk sha header".into()))?
            .to_string();
        let hdr_ver = resp_headers
            .get(HDR_FILE_VERSION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if hdr_ver != self.manifest.file_version_hash {
            return Err(CoreError::SourceFileChanged(
                "pull chunk file version mismatch".into(),
            ));
        }
        let numeric = |key: &str| {
            resp_headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
        };
        if numeric(HDR_OFFSET) != Some(expected_offset)
            || numeric(HDR_LENGTH) != Some(chunk_bytes.len() as u64)
            || (resp_headers.contains_key(HDR_RAW_LENGTH)
                && numeric(HDR_RAW_LENGTH) != Some(u64::from(expected_len)))
        {
            return Err(CoreError::InvalidChunkBounds(
                "拉取的数据块位置或长度不符".into(),
            ));
        }
        let algo = resp_headers
            .get(HDR_COMPRESSION)
            .and_then(|v| v.to_str().ok())
            .map(CompressionAlgo::parse)
            .transpose()?
            .unwrap_or_default();
        let saved = u64::from(expected_len).saturating_sub(chunk_bytes.len() as u64);
        if chunk_bytes.len() > expected_len as usize + 4096 {
            return Err(CoreError::InvalidChunkBounds("拉取的分块过大".into()));
        }
        let (chunk_bytes, actual_sha) = tokio::task::spawn_blocking(move || -> Result<_> {
            let raw = if algo == CompressionAlgo::None {
                chunk_bytes
            } else {
                Bytes::from(crate::compression::decode_payload(
                    algo,
                    &chunk_bytes,
                    expected_len as usize,
                )?)
            };
            if raw.len() != expected_len as usize {
                return Err(CoreError::InvalidChunkBounds("拉取的数据块大小不符".into()));
            }
            let sha = sha256_bytes(&raw);
            if sha != hdr_sha {
                return Err(CoreError::ChecksumMismatch(format!(
                    "pull chunk {chunk_index} sha mismatch"
                )));
            }
            Ok((raw, sha))
        })
        .await
        .map_err(|e| CoreError::Transport(format!("校验线程失败，{e}")))??;

        Ok(Download {
            chunk: VerifiedChunk {
                index: chunk_index,
                offset: expected_offset,
                raw: chunk_bytes,
                sha256: actual_sha,
            },
            saved,
            compressed: algo != CompressionAlgo::None,
        })
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Limit the number of complete chunks held by the network. The peer may
//! acknowledge two different chunks out of order. A durable aggregate is a
//! high-water mark, not a count of responses received on this connection.

use super::*;
use tokio::task::JoinSet;

struct Upload {
    client: ZTransferClient,
    transfer: String,
    version: String,
    size: u64,
    attempts: u32,
    token: Option<String>,
    ttl: i64,
    cancelled: Arc<AtomicBool>,
    spare: std::sync::mpsc::SyncSender<Vec<u8>>,
}

impl Upload {
    fn new(
        client: &ZTransferClient,
        opts: &UploadOptions,
        manifest: &FileManifest,
        spare: std::sync::mpsc::SyncSender<Vec<u8>>,
    ) -> Self {
        Self {
            client: client.clone(),
            transfer: opts.transfer_id.clone(),
            version: manifest.file_version_hash.clone(),
            size: manifest.size_bytes,
            attempts: opts.max_retries,
            token: opts.override_auth_token.clone(),
            ttl: opts.token_ttl_secs,
            cancelled: opts.cancel_flag.clone(),
            spare,
        }
    }

    async fn put(self: Arc<Self>, chunk: PreparedChunk) -> Result<u64> {
        let PreparedChunk {
            index,
            offset,
            len,
            sha,
            encoded,
        } = chunk;
        let wire = Bytes::from(encoded.wire_bytes);
        let mut attempt = 0u32;
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(CoreError::Cancelled);
            }
            let token = self.token.clone().unwrap_or_else(|| {
                self.client
                    .make_auth_token(&self.transfer, TransferDirection::Upload, self.ttl)
            });
            let reply = self
                .client
                .put_chunk_encoded(
                    &self.transfer,
                    index,
                    offset,
                    wire.len() as u32,
                    len,
                    encoded.algo,
                    &sha,
                    &self.version,
                    &token,
                    wire.clone(),
                )
                .await;
            match reply {
                Ok(ack) => {
                    if ack.transfer_id != self.transfer
                        || ack.chunk_index != index
                        || !ack.committed
                        || ack.committed_bytes > self.size
                        || ack.committed_bytes < len as u64
                    {
                        return Err(CoreError::InvalidState("接收端块确认不匹配".into()));
                    }
                    // Only return uniquely owned raw bytes after an authenticated
                    // acknowledgement. Never wait for a spare or hold up a retry.
                    if encoded.algo == CompressionAlgo::None {
                        if let Ok(buf) = wire.try_into_mut() {
                            let _ = self.spare.try_send(buf.into());
                        }
                    }
                    return Ok(ack.committed_bytes);
                }
                Err(_) if self.cancelled.load(Ordering::Acquire) => {
                    return Err(CoreError::Cancelled)
                }
                Err(err) if is_retryable(&err) && attempt < self.attempts => {
                    attempt += 1;
                    let delay_ms = 50u64.saturating_mul(1u64 << attempt.min(5));
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

struct Progress<'a> {
    opts: &'a UploadOptions,
    start: Instant,
    initial: u64,
    committed: u64,
    total: u64,
}

impl Progress<'_> {
    fn acknowledge(&mut self, bytes: u64) {
        if bytes <= self.committed {
            return;
        }
        self.committed = bytes;
        if let Some(cb) = &self.opts.progress_cb {
            let elapsed = self.start.elapsed().as_secs_f64().max(0.001);
            let bps = (bytes - self.initial) as f64 / elapsed;
            let remaining = self.total.saturating_sub(bytes);
            cb(TransferProgress {
                transfer_id: self.opts.transfer_id.clone(),
                committed_bytes: bytes,
                total_bytes: self.total,
                bytes_per_sec: bps,
                eta_seconds: (bps > 1.0).then_some(remaining as f64 / bps),
            });
        }
    }
}

async fn drain(active: &mut JoinSet<(Result<u64>, u64)>, progress: &mut Progress<'_>) {
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(reply) = active.join_next().await {
            if let Ok((Ok(bytes), _)) = reply {
                progress.acknowledge(bytes);
            }
        }
    })
    .await;
}

/// At most two uploads, one prepared chunk and one encoding buffer.
/// Large custom chunks and exact-order recovery tests stay serial.
fn width(client: &ZTransferClient, opts: &UploadOptions, size: u64) -> usize {
    if !client.single_stream
        && opts.custom_chunk_order.is_none()
        && opts.chunk_size <= 8 * 1024 * 1024
        && size >= 32 * 1024 * 1024
        && client.channels.width() >= 2
    {
        2
    } else {
        1
    }
}

pub(super) async fn transmit(
    client: &ZTransferClient,
    opts: &UploadOptions,
    manifest: &FileManifest,
    committed: HashSet<u64>,
    initial: u64,
    digest: UploadDigest,
) -> Result<(u64, u64, UploadDigest)> {
    let depth = width(client, opts, manifest.size_bytes.saturating_sub(initial));
    let (spare, spares) = std::sync::mpsc::sync_channel(1);
    let shared = Arc::new(Upload::new(client, opts, manifest, spare));
    let mut progress = Progress {
        opts,
        start: Instant::now(),
        initial,
        committed: initial,
        total: manifest.size_bytes,
    };
    let (mut chunks, producer, rate) = prepare_chunks(opts, manifest, committed, digest, spares);
    let mut active: JoinSet<(Result<u64>, u64)> = JoinSet::new();
    let mut done = false;
    let mut sent = 0;
    let mut sample = Instant::now();
    let mut encoded_bytes = 0;
    while !done || !active.is_empty() {
        if opts.cancel_flag.load(Ordering::Acquire) {
            // Stop feeding new chunks. Aborting tasks after writing an HTTP
            // request also destroys their authenticated return sockets.
            chunks.close();
            drain(&mut active, &mut progress).await;
            return Err(CoreError::Cancelled);
        }
        tokio::select! {
            biased;
            reply = active.join_next(), if !active.is_empty() => {
                let (result,wire) = reply.expect("nonempty set")
                    .map_err(|e| CoreError::Transport(format!("分块任务中断，{e}")))?;
                let bytes = match result {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        chunks.close();
                        drain(&mut active, &mut progress).await;
                        return Err(err);
                    }
                };
                progress.acknowledge(bytes);
                sent += 1;
                encoded_bytes += wire;
                let elapsed = sample.elapsed().as_secs_f64();
                if elapsed >= 0.05 || sent == 1 {
                    rate.store((encoded_bytes as f64 / elapsed.max(0.0001)) as u64, Ordering::Relaxed);
                    sample = Instant::now();
                    encoded_bytes = 0;
                }
            }
            part = chunks.recv(), if !done && active.len() < depth => {
                if let Some(chunk) = part {
                    let wire = chunk.encoded.wire_bytes.len() as u64;
                    let upload = shared.clone();
                    active.spawn(async move { (upload.put(chunk).await, wire) });
                } else {
                    done = true;
                }
            }
        }
    }
    let (saved, digest) = producer
        .await
        .map_err(|e| CoreError::Transport(format!("读取线程失败，{e}")))??;
    if opts.cancel_flag.load(Ordering::Acquire) {
        return Err(CoreError::Cancelled);
    }
    Ok((sent, saved, digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn reordered_receipts_never_regress_or_double_count_progress() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let store = seen.clone();
        let opts = UploadOptions {
            transfer_id: "queue".into(),
            relative_path: "one".into(),
            source_path: PathBuf::new(),
            chunk_size: 8 * 1024 * 1024,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 90,
            max_retries: 1,
            cancel_flag: Default::default(),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: Some(Arc::new(move |p| {
                store.lock().unwrap().push(p.committed_bytes)
            })),
        };
        let mut p = Progress {
            opts: &opts,
            start: Instant::now(),
            initial: 10,
            committed: 10,
            total: 50,
        };
        for ack in [10, 30, 20, 30, 40, 50, 50] {
            p.acknowledge(ack);
        }
        assert_eq!(*seen.lock().unwrap(), [30, 40, 50]);
    }
}

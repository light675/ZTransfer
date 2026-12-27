// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! A single large file can already fill both sockets with chunks. Only
//! adjacent one-chunk members can overlap. The two-slot window advances
//! after each receipt. The next file may use the free socket, but its final
//! name cannot be resolved until the previous delivery has succeeded.
use super::*;
use crate::compression::ScannedFile;
use tokio::sync::oneshot;

pub(super) struct Members<'a> {
    pub(super) id: &'a str,
    pub(super) scan: &'a crate::compression::ScannedBatch,
    pub(super) resolved: Option<&'a str>,
    pub(super) chunk_size: u32,
    pub(super) policy: ConflictPolicy,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) progress: Option<Arc<dyn Fn(TransferProgress) + Send + Sync>>,
}

fn can_overlap(files: &[ScannedFile], chunk: u32, sockets: usize) -> bool {
    sockets >= 2
        && files.len() >= 2
        && files[..2]
            .iter()
            .all(|f| f.size_bytes <= u64::from(chunk.min(DEFAULT_CHUNK_SIZE)))
}

impl Members<'_> {
    fn options(&self, index: usize, base: Option<u64>) -> UploadOptions {
        let file = &self.scan.large_files[index];
        let relative_path = rewrite_batch_rel_path(
            &file.relative_path,
            self.scan.top_level_folder.as_deref(),
            self.resolved,
        );
        let progress_cb = base.and_then(|base| {
            self.progress.as_ref().map(|cb| {
                let cb = cb.clone();
                let parent = self.id.to_owned();
                let size = self.scan.total_bytes;
                Arc::new(move |mut p: TransferProgress| {
                    p.committed_bytes += base;
                    p.total_bytes = size;
                    p.transfer_id = parent.clone();
                    p.eta_seconds = (p.bytes_per_sec > 1.0)
                        .then(|| size.saturating_sub(p.committed_bytes) as f64 / p.bytes_per_sec);
                    cb(p);
                }) as Arc<dyn Fn(TransferProgress) + Send + Sync>
            })
        });
        UploadOptions {
            transfer_id: format!("{}-f{index}", self.id),
            source_path: file.source_path.clone(),
            relative_path,
            chunk_size: self.chunk_size,
            conflict_policy: self.policy,
            token_ttl_secs: 600,
            max_retries: 3,
            cancel_flag: self.cancel.clone(),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb,
        }
    }

    pub(super) async fn send(
        &self,
        client: &ZTransferClient,
        progress: &mut bundles::Progress,
    ) -> Result<()> {
        let files = &self.scan.large_files;
        // A short member finishes while the rest of the batch keeps moving.
        // Forward payload + reuse counters, but never turn the whole queue
        // row into a non-pausable "verifying" state for each such member.
        let mut short = client.clone();
        if let Some(report) = client.activity.clone() {
            short.observe(move |event| {
                if !matches!(event, Activity::Phase(_)) {
                    report(event);
                }
            });
        }
        let mut at = 0;
        while at < files.len() {
            if self.cancel.load(Ordering::Acquire) {
                return Err(CoreError::Cancelled);
            }
            if client.single_stream
                || !can_overlap(&files[at..], self.chunk_size, client.channels.width())
            {
                let sender =
                    if files[at].size_bytes <= u64::from(self.chunk_size.min(DEFAULT_CHUNK_SIZE)) {
                        &short
                    } else {
                        client
                    };
                let summary = sender
                    .upload_member(
                        self.options(at, Some(progress.bytes)),
                        Some(self.id.to_owned()),
                        None,
                    )
                    .await?;
                record(client, progress, &summary);
                at += 1;
                continue;
            }
            let count = files[at..]
                .iter()
                .take_while(|m| m.size_bytes <= u64::from(self.chunk_size.min(DEFAULT_CHUNK_SIZE)))
                .count();
            self.send_window(&short, progress, at..at + count).await?;
            at += count;
        }
        Ok(())
    }

    async fn send_window(
        &self,
        short: &ZTransferClient,
        progress: &mut bundles::Progress,
        run: std::ops::Range<usize>,
    ) -> Result<()> {
        let count = run.len();
        let mut rate = MemberRate {
            start: Instant::now(),
            sent: 0,
        };
        let member = |index, gate| {
            Box::pin(short.upload_member(self.options(index, None), Some(self.id.to_owned()), gate))
        };
        // Keep both sockets useful while the previous member finalizes.
        // The next member can prepare and send, but it must wait for
        // our publication gate without holding a socket. Never detach.
        let mut first = member(run.start, None);
        let mut early: Option<Result<TransferSummary>> = None;
        for n in 1..count {
            let (allow, wait) = oneshot::channel();
            let mut second = member(run.start + n, Some(wait));
            let result = if let Some(done) = early.take() {
                done
            } else {
                tokio::select! {
                    biased;
                    result = &mut first => result,
                    // Only an error or an already delivered member
                    // can reply before the publication gate opens.
                    done = &mut second => {
                        early = Some(done);
                        (&mut first).await
                    }
                }
            };
            match result {
                Ok(summary) => {
                    record(short, progress, &summary);
                    rate.observe(self, progress, &summary, n.is_multiple_of(2));
                    if let Some(Err(err)) = early {
                        return Err(err);
                    }
                    let _ = allow.send(());
                }
                Err(err) => {
                    drop(allow);
                    let sibling = match early {
                        Some(done) => done,
                        None => second.await,
                    };
                    return match sibling {
                        Ok(prev) => {
                            record(short, progress, &prev);
                            Err(err)
                        }
                        Err(next) => Err(primary_error(err, next)),
                    };
                }
            }
            first = second;
        }
        let last = match early {
            Some(done) => done,
            None => first.await,
        }?;
        record(short, progress, &last);
        rate.observe(self, progress, &last, true);
        Ok(())
    }
}

// Two receipts can land only microseconds apart. Sample each pair and
// flush the last partial pair. Reused bytes advance progress, never speed.
struct MemberRate {
    start: Instant,
    sent: u64,
}

impl MemberRate {
    fn observe(
        &mut self,
        batch: &Members<'_>,
        progress: &bundles::Progress,
        summary: &TransferSummary,
        flush: bool,
    ) {
        let Some(cb) = &batch.progress else { return };
        if summary.chunks_transferred > 0 {
            self.sent += summary.total_bytes;
        }
        if !flush {
            return;
        }
        let speed = self.sent as f64 / self.start.elapsed().as_secs_f64().max(0.001);
        let remaining = batch.scan.total_bytes.saturating_sub(progress.bytes);
        cb(TransferProgress {
            transfer_id: batch.id.to_owned(),
            committed_bytes: progress.bytes,
            total_bytes: batch.scan.total_bytes,
            bytes_per_sec: speed,
            eta_seconds: if speed > 1.0 {
                Some(remaining as f64 / speed)
            } else {
                None
            },
        });
        self.start = Instant::now();
        self.sent = 0;
    }
}

// A failed write stops the batch. A sibling proposing just afterwards can
// then see a generic denial. Arrival order must not hide the recovery action.
fn primary_error(a: CoreError, b: CoreError) -> CoreError {
    fn priority(e: &CoreError) -> u8 {
        match e {
            CoreError::SourceFileChanged(_) => 4,
            e if e.disk_full() => 3,
            CoreError::TempFileCorrupted(_) | CoreError::ChunkConflict(_) => 2,
            CoreError::AuthInvalidOrExpired(_)
            | CoreError::InvalidState(_)
            | CoreError::Cancelled => 0,
            _ => 1,
        }
    }
    if priority(&b) > priority(&a) {
        b
    } else {
        a
    }
}

fn record(client: &ZTransferClient, progress: &mut bundles::Progress, summary: &TransferSummary) {
    progress.files += 1;
    progress.bytes += summary.total_bytes;
    progress.saved += summary.compression_saved_bytes;
    client.report(Activity::Confirmed {
        files: progress.files,
        bytes: progress.bytes,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_failure_precedes_cascading_denial_in_either_order() {
        let space = || CoreError::InsufficientStorage {
            needed_bytes: 600,
            available_bytes: 100,
        };
        let denied = || CoreError::AuthInvalidOrExpired("batch stopped".into());
        for result in [
            primary_error(space(), denied()),
            primary_error(denied(), space()),
            primary_error(CoreError::Cancelled, space()),
        ] {
            assert!(matches!(
                result,
                CoreError::InsufficientStorage {
                    needed_bytes: 600,
                    available_bytes: 100
                }
            ));
        }
    }

    #[test]
    fn only_two_adjacent_single_chunks_can_overlap() {
        let item = |mib| ScannedFile {
            source_path: PathBuf::new(),
            relative_path: "image.bin".into(),
            size_bytes: mib * 1024u64 * 1024,
            mtime_unix_ns: 0,
        };
        let chunk = DEFAULT_CHUNK_SIZE;
        assert!(can_overlap(&[item(2), item(8), item(70)], chunk, 2));
        assert!(!can_overlap(&[item(2), item(8)], chunk, 1));
        assert!(!can_overlap(&[item(2), item(8)], chunk / 2, 2));
        assert!(!can_overlap(&[item(9), item(8)], chunk * 2, 2));
        assert!(!can_overlap(&[item(1)], chunk, 2));
    }
}

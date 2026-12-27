// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
mod proposal;
pub(super) use proposal::handle_propose_batch;

/// Move CPU-heavy verification and durable writes off the runtime's I/O
/// threads. Move task guards into closures so a lost connection cannot
/// release a task while its file operations are still in flight.
async fn blocking<T: Send + 'static>(op: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|e| CoreError::InvalidState(format!("文件夹处理任务未完成，{e}")))?
}

pub(super) async fn handle_put_bundle(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    batch_id: &str,
    bundle_index: u64,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        batch_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    let slot = state
        .payload_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| CoreError::Cancelled)?;
    let guard = state.store.lock_task(batch_id).await;
    let batch = state
        .store
        .get_batch(batch_id)?
        .ok_or_else(|| CoreError::TransferNotFound(batch_id.to_string()))?;
    if batch.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "batch belongs to a different peer".into(),
        ));
    }

    if !matches!(
        batch.status,
        TransferStatus::InProgress | TransferStatus::Completed
    ) {
        return Err(CoreError::InvalidState("请先恢复文件夹任务".into()));
    }
    if bundle_index >= batch.total_bundles {
        return Err(CoreError::InvalidChunkBounds("小文件组编号越界".into()));
    }
    let expected_raw_len: usize = header_str(&headers, HDR_RAW_LENGTH)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid raw length".into()))?;
    if expected_raw_len as u64 > MAX_BUNDLE_RAW_BYTES * 2 {
        return Err(CoreError::InvalidChunkBounds(
            "bundle raw size exceeds safety limit".into(),
        ));
    }
    let expected_sha = header_str(&headers, HDR_CHUNK_SHA256)?.to_string();
    let algo = headers
        .get(HDR_COMPRESSION)
        .and_then(|v| v.to_str().ok())
        .map(CompressionAlgo::parse)
        .transpose()?
        .unwrap_or(CompressionAlgo::None);

    let wire = read_body_bytes(req, expected_raw_len + 8192).await?;
    let owner = peer.clone();
    blocking(move || {
        let _slot = slot;
        let _guard = guard;
        let payload = IncomingBundle {
            algo,
            wire,
            expected_raw_len,
            expected_sha,
            index: bundle_index,
        };
        payload.store(&state, &owner, &batch)
    })
    .await
}

struct IncomingBundle {
    algo: CompressionAlgo,
    wire: Bytes,
    expected_raw_len: usize,
    expected_sha: String,
    index: u64,
}

fn decode_bundle(wire: Bytes, algo: CompressionAlgo, expected: usize) -> Result<Bytes> {
    if matches!(algo, CompressionAlgo::None) && wire.len() == expected {
        return Ok(wire);
    }
    Ok(Bytes::from(decode_payload(algo, &wire, expected)?))
}

impl IncomingBundle {
    fn store(
        self,
        state: &ServerState,
        peer: &PairedPeer,
        batch: &BatchRecord,
    ) -> Result<Response<Full<Bytes>>> {
        let Self {
            algo,
            wire,
            expected_raw_len,
            expected_sha,
            index: bundle_index,
        } = self;
        let batch_id = batch.batch_id.as_str();
        state.validate_session(peer)?;
        let raw = decode_bundle(wire, algo, expected_raw_len)?;
        let actual_sha = sha256_bytes(&raw);
        if actual_sha != expected_sha {
            return Err(CoreError::ChecksumMismatch(
                "bundle SHA-256 mismatch".into(),
            ));
        }

        // Check SQLite BEFORE unpacking/writing files so bundle replays NEVER create duplicate renamed copies!
        if let Some((prev_sha, prev_files)) = state
            .store
            .get_committed_bundle_sha(batch_id, bundle_index)?
        {
            if prev_sha != actual_sha {
                return Err(CoreError::ChunkConflict(format!(
                    "bundle {bundle_index} already committed with different digest"
                )));
            }
            return json_response(
                StatusCode::OK,
                &BundleAckResponse {
                    batch_id: batch_id.to_string(),
                    bundle_index,
                    files_committed: prev_files as usize,
                    already_committed: true,
                },
            );
        }

        let entries = unpack_view(&raw)?;
        state.validate_session(peer)?;
        let files_count = entries.len();
        let publishing = state.phases.saving(&batch.batch_id, files_count);
        let result = state
            .store
            .publish_bundle(
                batch,
                bundle_index,
                &entries,
                &state.fault_injector,
                &|| publishing.wrote_file(),
            )
            .and_then(|()| {
                state.store.record_committed_bundle(
                    &batch.batch_id,
                    bundle_index,
                    files_count as u64,
                    expected_raw_len as u64,
                    &actual_sha,
                )
            });
        if let Err(error) = &result {
            state.store.interrupt_batch(&batch.batch_id, error)?;
        }
        let already = result?;
        json_response(
            StatusCode::OK,
            &BundleAckResponse {
                batch_id: batch_id.to_string(),
                bundle_index,
                files_committed: files_count,
                already_committed: already,
            },
        )
    }
}

pub fn rewrite_batch_rel_path(
    rel: &str,
    orig_root: Option<&str>,
    resolved_root: Option<&str>,
) -> String {
    match (orig_root, resolved_root) {
        (Some(orig), Some(res)) if orig != res => {
            if rel == orig {
                res.to_string()
            } else if let Some(rest) = rel.strip_prefix(&format!("{orig}/")) {
                format!("{res}/{rest}")
            } else {
                rel.to_string()
            }
        }
        _ => rel.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_wire_buffer_is_reused_after_a_strict_size_check() {
        let data = Bytes::from_static(b"example");
        let raw = decode_bundle(data.clone(), CompressionAlgo::None, 7).unwrap();
        assert_eq!(raw.as_ptr(), data.as_ptr());
        assert!(decode_bundle(data.clone(), CompressionAlgo::None, 6).is_err());
        assert!(decode_bundle(data, CompressionAlgo::None, 8).is_err());
    }
}

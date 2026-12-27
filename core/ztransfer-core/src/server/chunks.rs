// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;

pub(super) async fn handle_put_chunk(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    transfer_id: &str,
    chunk_index: u64,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    let peer_fp = peer.peer_fingerprint.as_str();
    let headers = req.headers().clone();
    require_auth(
        peer,
        &headers,
        transfer_id,
        peer_fp,
        &state.identity.fingerprint,
        TransferDirection::Upload,
    )?;

    // Bodies and SHA checks on two sockets may overlap. No file or DB
    // state is mutated until the task lock has been reacquired below.
    let slot = state
        .payload_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| CoreError::Cancelled)?;
    let record = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if record.peer_fingerprint != peer_fp || record.direction != TransferDirection::Upload {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer belongs to a different peer".into(),
        ));
    }
    if !matches!(
        record.status,
        TransferStatus::Completed | TransferStatus::InProgress
    ) {
        return Err(CoreError::InvalidState(
            "请先恢复该任务，再传输数据块".into(),
        ));
    }

    let hdr_version = header_str(&headers, HDR_FILE_VERSION)?;
    if hdr_version != record.manifest.file_version_hash {
        let _guard = state.store.lock_task(transfer_id).await;
        state.validate_session(peer)?;
        if state
            .store
            .get_transfer(transfer_id)?
            .is_some_and(|r| r.status == TransferStatus::InProgress)
        {
            state.store.update_status(
                transfer_id,
                TransferStatus::SourceChanged,
                Some("chunk file_version_hash mismatch"),
            )?;
        }
        return Err(CoreError::SourceFileChanged(
            "chunk file_version_hash does not match transfer".into(),
        ));
    }

    let (expected_offset, expected_raw_len) = record.manifest.chunk_bounds(chunk_index)?;
    let hdr_offset: u64 = header_str(&headers, HDR_OFFSET)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Offset".into()))?;
    let hdr_len: u32 = header_str(&headers, HDR_LENGTH)?
        .parse()
        .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Length".into()))?;
    let expected_sha = header_str(&headers, HDR_CHUNK_SHA256)?.to_string();

    let algo = headers
        .get(HDR_COMPRESSION)
        .and_then(|v| v.to_str().ok())
        .map(CompressionAlgo::parse)
        .transpose()?
        .unwrap_or(CompressionAlgo::None);

    let declared_raw_len: u32 = headers
        .get(HDR_RAW_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| CoreError::InvalidChunkBounds("invalid X-ZTransfer-Raw-Length".into()))
        })
        .transpose()?
        .unwrap_or(hdr_len);

    if hdr_offset != expected_offset || declared_raw_len != expected_raw_len {
        return Err(CoreError::InvalidChunkBounds(format!(
            "expected offset={expected_offset} raw_len={expected_raw_len}, got offset={hdr_offset} raw_len={declared_raw_len}"
        )));
    }

    let max_wire = (expected_raw_len as usize).saturating_add(4096);
    let wire_body = read_body_bytes(req, max_wire).await?;
    if wire_body.len() != hdr_len as usize {
        return Err(CoreError::InvalidChunkBounds(format!(
            "wire body length {} != declared X-ZTransfer-Length {}",
            wire_body.len(),
            hdr_len
        )));
    }

    let (raw_bytes, actual_sha, slot) = tokio::task::spawn_blocking(move || -> Result<_> {
        let raw = if algo == CompressionAlgo::None {
            if wire_body.len() != expected_raw_len as usize {
                return Err(CoreError::InvalidChunkBounds("原始块长度不符".into()));
            }
            wire_body
        } else {
            Bytes::from(decode_payload(algo, &wire_body, expected_raw_len as usize)?)
        };
        let sha = sha256_bytes(&raw);
        Ok((raw, sha, slot))
    })
    .await
    .map_err(|e| CoreError::Transport(format!("解压校验失败，{e}")))??;
    if actual_sha != expected_sha {
        return Err(CoreError::ChecksumMismatch(format!(
            "chunk {chunk_index} digest mismatch: expected {expected_sha}, got {actual_sha}"
        )));
    }

    let _guard = state.store.lock_task(transfer_id).await;
    state.validate_session(peer)?;
    let current = state
        .store
        .get_transfer(transfer_id)?
        .ok_or_else(|| CoreError::TransferNotFound(transfer_id.to_string()))?;
    if current.peer_fingerprint != peer_fp
        || current.manifest != record.manifest
        || current.direction != TransferDirection::Upload
        || !matches!(
            current.status,
            TransferStatus::InProgress | TransferStatus::Completed
        )
    {
        return Err(CoreError::InvalidState("任务已变化，未写入分块".into()));
    }
    let record = current;
    // Check SQLite BEFORE touching the staging temp file so a conflicting chunk NEVER
    // overwrites previously committed valid bytes on disk!
    if let Some((prev_sha, committed_bytes)) = state
        .store
        .get_committed_chunk_sha(transfer_id, chunk_index)?
    {
        if prev_sha != actual_sha {
            return Err(CoreError::ChunkConflict(format!(
                "chunk {chunk_index} already committed with different digest"
            )));
        }
        return json_response(
            StatusCode::OK,
            &ChunkAckResponse {
                transfer_id: transfer_id.to_string(),
                chunk_index,
                committed: true,
                already_committed: true,
                committed_bytes,
            },
        );
    }

    if record.status == TransferStatus::Completed {
        return Err(CoreError::InvalidState("任务已完成，无法添加数据块".into()));
    }
    let part = crate::store::VerifiedChunk {
        offset: expected_offset,
        index: chunk_index,
        raw: raw_bytes,
        sha256: actual_sha,
    };
    let (already_committed, committed_bytes) = tokio::task::spawn_blocking(move || {
        // Preserve lifetime even if HTTP disconnects during the transaction.
        let _slot = slot;
        let _lock = _guard;
        part.commit(&state.store, &state.fault_injector, &record)
    })
    .await
    .map_err(|e| CoreError::InvalidState(format!("写盘线程失败，{e}")))??;

    let resp = ChunkAckResponse {
        transfer_id: transfer_id.to_string(),
        chunk_index,
        committed: true,
        already_committed,
        committed_bytes,
    };
    json_response(StatusCode::OK, &resp)
}

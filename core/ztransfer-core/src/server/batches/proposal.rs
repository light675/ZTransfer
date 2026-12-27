// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Folder admission. Do not pin an async worker while checking a large
//! manifest, hashing a resume descriptor, updating SQLite or creating folders.
use super::*;
use crate::path_safety::RootNames;

fn prepare_folders(
    store: &StateStore,
    proposal: &ProposeBatchRequest,
    dir: &std::path::Path,
    resolved: Option<&str>,
    aliases: &RootNames,
) -> Result<usize> {
    let id = &proposal.batch_id;
    let prepare = || -> Result<usize> {
        for name in &proposal.empty_dirs {
            let mapped =
                rewrite_batch_rel_path(name, proposal.top_level_folder.as_deref(), resolved);
            create_safe_empty_dir(dir, &aliases.translate(&mapped, true))?;
        }
        store.mark_batch_ready(id)?;
        Ok(proposal.empty_dirs.len())
    };
    prepare().inspect_err(|e| {
        let _ = store.interrupt_batch(id, e);
    })
}

pub(in crate::server) async fn handle_propose_batch(
    state: Arc<ServerState>,
    peer: &PairedPeer,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>> {
    // Bound large in-memory bodies; never keep a payload permit during
    // a consent dialog or while waiting for another request's task lock.
    let slot = state
        .payload_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| CoreError::Cancelled)?;
    let headers = req.headers().clone();
    let body = read_body_bytes(req, 8 * 1024 * 1024).await?;
    let sender = peer.clone();
    let receiver = state.identity.fingerprint.clone();
    let propose = blocking(move || {
        let _slot = slot;
        let request: ProposeBatchRequest = serde_json::from_slice(&body)?;
        require_auth(
            &sender,
            &headers,
            &request.batch_id,
            &sender.peer_fingerprint,
            &receiver,
            TransferDirection::Upload,
        )?;
        request.validate_plan()?;
        Ok(request)
    })
    .await?;

    let guard = state.store.lock_task(&propose.batch_id).await;
    let owner = peer.clone();
    let check = state.clone();
    let key = propose.batch_id.clone();
    let existing = blocking(move || {
        check.validate_session(&owner)?;
        check.store.get_batch(&key)
    })
    .await?;
    let sender = peer.clone();
    if let Some(prior) = existing {
        return blocking(move || {
            let _guard = guard;
            state.validate_session(&sender)?;
            resume_batch(&state, &sender.peer_fingerprint, propose, prior)
        })
        .await;
    }

    let peer_fp = peer.peer_fingerprint.as_str();
    let mut override_dir: Option<PathBuf> = None;
    if !(peer.trusted && peer.auto_accept) {
        let synthetic_manifest = FileManifest {
            relative_path: propose.preview_title(),
            size_bytes: propose.total_bytes,
            mtime_unix_ns: 0,
            chunk_size: crate::protocol::DEFAULT_CHUNK_SIZE,
            total_chunks: propose.total_bundles,
            head_sha256: String::new(),
            tail_sha256: String::new(),
            file_version_hash: propose.batch_id.clone(),
        };
        match state
            .accept_policy
            .decide(&synthetic_manifest, peer_fp, &propose.batch_id)
            .await
        {
            Ok(dir) => override_dir = dir,
            Err(reason) => return Err(CoreError::TransferRejected(reason)),
        }
    }

    blocking(move || {
        let _guard = guard;
        create_batch(&state, &sender, propose, override_dir)
    })
    .await
}

fn resume_batch(
    state: &ServerState,
    peer_fp: &str,
    propose: ProposeBatchRequest,
    existing: BatchRecord,
) -> Result<Response<Full<Bytes>>> {
    if existing.peer_fingerprint != peer_fp {
        return Err(CoreError::AuthInvalidOrExpired(
            "batch belongs to a different peer".into(),
        ));
    }
    state.store.verify_batch_resume(&propose)?;
    if existing.status == TransferStatus::Rejected {
        return Err(CoreError::TransferRejected("此任务已取消".into()));
    }
    if existing.status != TransferStatus::Completed {
        let (dir, _) = state.store.batch_destination(&propose.batch_id)?;
        let aliases = state.store.root_names(&propose.batch_id)?;
        prepare_folders(
            &state.store,
            &propose,
            &dir,
            existing.resolved_root_folder.as_deref(),
            &aliases,
        )?;
    }
    let committed_bundle_hashes = state.store.committed_bundle_hashes(&propose.batch_id)?;
    let committed_bundles = state.store.get_committed_bundles(&propose.batch_id)?;
    json_response(
        StatusCode::OK,
        &ProposeBatchResponse {
            accepted: true,
            batch_id: existing.batch_id,
            resolved_root_folder: existing.resolved_root_folder,
            committed_bundles,
            committed_bundle_hashes,
            empty_dirs_created: 0,
            reason: None,
        },
    )
}

fn create_batch(
    state: &ServerState,
    peer: &PairedPeer,
    propose: ProposeBatchRequest,
    override_dir: Option<PathBuf>,
) -> Result<Response<Full<Bytes>>> {
    state.validate_session(peer)?;
    let recv_dir = override_dir.unwrap_or_else(|| effective_receive_dir(state, peer));
    std::fs::create_dir_all(&recv_dir)?;
    let largest = propose
        .plan
        .as_ref()
        .and_then(|plan| {
            plan.large
                .iter()
                .chain(plan.bundles.iter().flatten())
                .map(|m| m.bytes)
                .max()
        })
        .unwrap_or(propose.total_bytes);
    state
        .store
        .check_receive_space(&recv_dir, propose.total_bytes, largest)?;

    let resolved_root = match &propose.top_level_folder {
        Some(orig) => {
            let (resolved_name, _) =
                resolve_safe_folder_root(&recv_dir, orig, propose.conflict_policy)?;
            Some(resolved_name)
        }
        None => None,
    };

    let aliases = RootNames::allocate(&recv_dir, &propose)?;
    state.store.create_batch(
        &BatchRecord {
            batch_id: propose.batch_id.clone(),
            peer_fingerprint: peer.peer_fingerprint.clone(),
            original_root_folder: propose.top_level_folder.clone(),
            resolved_root_folder: resolved_root.clone(),
            total_files: propose.total_files,
            total_bytes: propose.total_bytes,
            total_bundles: propose.total_bundles,
            status: TransferStatus::Proposed,
        },
        &propose,
        &recv_dir,
        &aliases,
    )?;
    let created = prepare_folders(
        &state.store,
        &propose,
        &recv_dir,
        resolved_root.as_deref(),
        &aliases,
    )?;

    json_response(
        StatusCode::OK,
        &ProposeBatchResponse {
            accepted: true,
            batch_id: propose.batch_id,
            resolved_root_folder: resolved_root,
            committed_bundles: Vec::new(),
            committed_bundle_hashes: Vec::new(),
            empty_dirs_created: created,
            reason: None,
        },
    )
}

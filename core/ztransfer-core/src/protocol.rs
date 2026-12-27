// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Default chunk size: 8 MiB as specified in AGENTS.md §6.
pub const DEFAULT_CHUNK_SIZE: u32 = 8 * 1024 * 1024;

/// Minimum allowed chunk size (4 KiB for deterministic small-chunk testing).
pub const MIN_CHUNK_SIZE: u32 = 4 * 1024;

/// Maximum allowed chunk size (32 MiB to bound memory usage).
pub const MAX_CHUNK_SIZE: u32 = 32 * 1024 * 1024;

/// Head/tail sample window size for file version identity (1 MiB).
pub const VERSION_SAMPLE_BYTES: u64 = 1024 * 1024;

/// HTTP header names for ztransfer/1.
pub const HDR_AUTH: &str = "x-ztransfer-auth";
pub const HDR_OFFSET: &str = "x-ztransfer-offset";
pub const HDR_LENGTH: &str = "x-ztransfer-length";
pub const HDR_CHUNK_SHA256: &str = "x-ztransfer-chunk-sha256";
pub const HDR_FILE_VERSION: &str = "x-ztransfer-file-version-hash";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    /// HTTP/mTLS client pushes file chunks (`PUT`) to the peer's HTTP/mTLS server.
    Upload,
    /// HTTP/mTLS client pulls offered file chunks (`GET`) from the peer's HTTP/mTLS server.
    Pull,
}

impl TransferDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Pull => "pull",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "upload" => Ok(Self::Upload),
            "pull" => Ok(Self::Pull),
            _ => Err(CoreError::InvalidState(format!("unknown direction: {s}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// Never overwrite; append ` (1)`, ` (2)`, etc.
    #[default]
    Rename,
    /// Reject if a colliding file already exists.
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Proposed,
    InProgress,
    PausedInsufficientStorage,
    PausedCancelled,
    Rejected,
    SourceChanged,
    CorruptedTemp,
    Completed,
}

impl TransferStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::InProgress => "in_progress",
            Self::PausedInsufficientStorage => "paused_insufficient_storage",
            Self::PausedCancelled => "paused_cancelled",
            Self::Rejected => "rejected",
            Self::SourceChanged => "source_changed",
            Self::CorruptedTemp => "corrupted_temp",
            Self::Completed => "completed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "proposed" => Ok(Self::Proposed),
            "in_progress" => Ok(Self::InProgress),
            "paused_insufficient_storage" => Ok(Self::PausedInsufficientStorage),
            "paused_cancelled" => Ok(Self::PausedCancelled),
            "rejected" => Ok(Self::Rejected),
            "source_changed" => Ok(Self::SourceChanged),
            "corrupted_temp" => Ok(Self::CorruptedTemp),
            "completed" => Ok(Self::Completed),
            _ => Err(CoreError::InvalidState(format!("unknown status: {s}"))),
        }
    }
}

/// Complete file version & chunking manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileManifest {
    pub relative_path: String,
    pub size_bytes: u64,
    pub mtime_unix_ns: i64,
    pub chunk_size: u32,
    pub total_chunks: u64,
    pub head_sha256: String,
    pub tail_sha256: String,
    pub file_version_hash: String,
}

impl FileManifest {
    pub fn compute_total_chunks(size_bytes: u64, chunk_size: u32) -> Result<u64> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size) {
            return Err(CoreError::InvalidChunkBounds(format!(
                "chunk_size {chunk_size} out of bounds [{MIN_CHUNK_SIZE}, {MAX_CHUNK_SIZE}]"
            )));
        }
        if size_bytes > i64::MAX as u64 {
            return Err(CoreError::InvalidChunkBounds(
                "file size exceeds 64-bit signed storage bound".into(),
            ));
        }
        if size_bytes == 0 {
            return Ok(0);
        }
        Ok(size_bytes.div_ceil(u64::from(chunk_size)))
    }

    pub fn compute_version_hash(
        size_bytes: u64,
        mtime_unix_ns: i64,
        chunk_size: u32,
        head_sha256: &str,
        tail_sha256: &str,
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"ztransfer-file-version-v1\0");
        hasher.update(size_bytes.to_le_bytes());
        hasher.update(mtime_unix_ns.to_le_bytes());
        hasher.update(chunk_size.to_le_bytes());
        hasher.update(head_sha256.as_bytes());
        hasher.update(b"\0");
        hasher.update(tail_sha256.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn validate(&self) -> Result<()> {
        let expected_chunks = Self::compute_total_chunks(self.size_bytes, self.chunk_size)?;
        if self.total_chunks != expected_chunks {
            return Err(CoreError::InvalidChunkBounds(format!(
                "total_chunks {} does not match expected {}",
                self.total_chunks, expected_chunks
            )));
        }
        let expected_hash = Self::compute_version_hash(
            self.size_bytes,
            self.mtime_unix_ns,
            self.chunk_size,
            &self.head_sha256,
            &self.tail_sha256,
        );
        if self.file_version_hash != expected_hash {
            return Err(CoreError::SourceFileChanged(
                "file_version_hash does not match manifest fields".into(),
            ));
        }
        Ok(())
    }

    /// Expected byte offset and exact byte length for `chunk_index`.
    pub fn chunk_bounds(&self, chunk_index: u64) -> Result<(u64, u32)> {
        if chunk_index >= self.total_chunks {
            return Err(CoreError::InvalidChunkBounds(format!(
                "chunk_index {chunk_index} >= total_chunks {}",
                self.total_chunks
            )));
        }
        let offset = chunk_index
            .checked_mul(u64::from(self.chunk_size))
            .ok_or_else(|| CoreError::InvalidChunkBounds("chunk offset overflow".into()))?;
        if offset >= self.size_bytes {
            return Err(CoreError::InvalidChunkBounds(format!(
                "chunk offset {offset} >= file size {}",
                self.size_bytes
            )));
        }
        let remaining = self.size_bytes - offset;
        let len = remaining.min(u64::from(self.chunk_size)) as u32;
        Ok((offset, len))
    }
}

/// Streaming digest keeps the extra wire cost constant as the file grows.
pub(crate) struct ResumeDigest(Sha256);
impl ResumeDigest {
    pub(crate) fn new() -> Self {
        let mut hash = Sha256::new();
        hash.update(b"ztransfer/committed-chunks/v1\0");
        Self(hash)
    }
    pub(crate) fn append(&mut self, index: u64, sha_hex: &str) {
        self.0.update(index.to_le_bytes());
        self.0.update(sha_hex.as_bytes());
    }
    pub(crate) fn finish(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Digest of a committed chunk returned for resume source-file verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkDigest {
    pub chunk_index: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub protocol_version: u8,
    pub device_fingerprint: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeTransferRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub protocol_version: u8,
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub manifest: FileManifest,
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeTransferResponse {
    /// Summary of every durable (index, digest) pair in ascending order.
    /// The existing samples are retained for v1 interoperability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_set_sha256: Option<String>,
    pub accepted: bool,
    pub transfer_id: String,
    pub status: TransferStatus,
    pub negotiated_chunk_size: u32,
    pub committed_chunks: Vec<u64>,
    pub committed_bytes: u64,
    pub committed_sample_hashes: Vec<ChunkDigest>,
    pub final_sha256: Option<String>,
    pub final_path: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferStatusResponse {
    pub transfer_id: String,
    pub status: TransferStatus,
    pub file_version_hash: String,
    pub size_bytes: u64,
    pub chunk_size: u32,
    pub total_chunks: u64,
    pub committed_chunks: Vec<u64>,
    pub committed_bytes: u64,
    pub committed_sample_hashes: Vec<ChunkDigest>,
    pub final_sha256: Option<String>,
    pub final_path: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkAckResponse {
    pub transfer_id: String,
    pub chunk_index: u64,
    pub committed: bool,
    pub already_committed: bool,
    pub committed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalizeRequest {
    pub expected_size_bytes: u64,
    pub expected_file_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalizeResponse {
    pub transfer_id: String,
    pub status: TransferStatus,
    pub final_sha256: String,
    pub final_path: String,
    pub already_completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelRequest {
    pub discard_partial: bool,
}

// Keep the public v1 cancel body usable unchanged. Older receivers ignore
// this optional hint and pause. A reason never authorizes removal of bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StopRequest {
    #[serde(flatten)]
    pub cancel: CancelRequest,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelResponse {
    pub transfer_id: String,
    pub status: TransferStatus,
    pub temp_cleaned: bool,
}

/// Outgoing offer exposed by server for Pull transfers (PC -> Phone).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullOffer {
    pub transfer_id: String,
    pub sender_fingerprint: String,
    pub receiver_fingerprint: String,
    pub manifest: FileManifest,
    pub expected_file_sha256: String,
    pub status: TransferStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OffersListResponse {
    pub offers: Vec<PullOffer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondOfferRequest {
    pub accepted: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondOfferResponse {
    pub transfer_id: String,
    pub status: TransferStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletePullRequest {
    pub final_sha256: String,
    pub bytes_verified: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletePullResponse {
    pub transfer_id: String,
    pub status: TransferStatus,
}

/// Propose a multi-file / folder batch transfer (preserving directory trees & empty dirs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeBatchRequest {
    #[serde(default)]
    pub plan: Option<crate::batch::BatchPlan>,
    pub protocol_version: u8,
    pub batch_id: String,
    pub top_level_folder: Option<String>,
    pub empty_dirs: Vec<String>,
    pub total_files: u64,
    pub total_bytes: u64,
    pub total_bundles: u64,
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeBatchResponse {
    #[serde(default)]
    pub committed_bundle_hashes: Vec<String>,
    pub accepted: bool,
    pub batch_id: String,
    pub resolved_root_folder: Option<String>,
    pub committed_bundles: Vec<u64>,
    pub empty_dirs_created: usize,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleAckResponse {
    pub batch_id: String,
    pub bundle_index: u64,
    pub files_committed: usize,
    pub already_committed: bool,
}

#[cfg(test)]
mod stop_compatibility {
    use super::*;

    #[test]
    fn v1_pauses_on_change_and_never_discards_data() {
        for discard_partial in [false, true] {
            let original = serde_json::to_vec(&CancelRequest { discard_partial }).unwrap();
            let parsed: StopRequest = serde_json::from_slice(&original).unwrap();
            assert!(!parsed.source_changed);
            assert_eq!(serde_json::to_vec(&parsed).unwrap(), original);
        }
        let bytes = serde_json::to_vec(&StopRequest {
            cancel: CancelRequest {
                discard_partial: false,
            },
            source_changed: true,
        })
        .unwrap();
        assert!(
            !serde_json::from_slice::<CancelRequest>(&bytes)
                .unwrap()
                .discard_partial
        );
        assert!(
            serde_json::from_slice::<StopRequest>(&bytes)
                .unwrap()
                .source_changed
        );
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured error code transmitted over the ztransfer/1 HTTP API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidPath,
    InvalidChunkBounds,
    AuthInvalidOrExpired,
    TransferRejected,
    TransferNotFound,
    SourceFileChanged,
    ChunkConflict,
    TempFileCorrupted,
    ChecksumMismatch,
    InsufficientStorage,
    InvalidState,
    InternalError,
}

impl ErrorCode {
    pub fn http_status(self) -> StatusCode {
        match self {
            Self::InvalidPath | Self::InvalidChunkBounds => StatusCode::BAD_REQUEST,
            Self::AuthInvalidOrExpired => StatusCode::UNAUTHORIZED,
            Self::TransferRejected => StatusCode::FORBIDDEN,
            Self::TransferNotFound => StatusCode::NOT_FOUND,
            Self::SourceFileChanged
            | Self::ChunkConflict
            | Self::TempFileCorrupted
            | Self::InvalidState => StatusCode::CONFLICT,
            Self::ChecksumMismatch => StatusCode::UNPROCESSABLE_ENTITY,
            Self::InsufficientStorage => StatusCode::INSUFFICIENT_STORAGE,
            Self::InternalError => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Optional detail for peers that can show the actual space deficit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageNeeded {
    pub needed_bytes: u64,
    pub available_bytes: u64,
}

/// JSON error envelope returned by the ztransfer/1 HTTP API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error_code: ErrorCode,
    pub message: String,
    pub recoverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageNeeded>,
}

impl ApiError {
    pub fn new(error_code: ErrorCode, message: impl Into<String>, recoverable: bool) -> Self {
        Self {
            error_code,
            message: message.into(),
            recoverable,
            storage: None,
        }
    }
}

/// Core library error type.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("invalid chunk bounds: {0}")]
    InvalidChunkBounds(String),

    #[error("authentication failed or expired: {0}")]
    AuthInvalidOrExpired(String),

    #[error("transfer rejected: {0}")]
    TransferRejected(String),

    #[error("transfer not found: {0}")]
    TransferNotFound(String),

    #[error("source file changed during transfer: {0}")]
    SourceFileChanged(String),

    #[error("chunk conflict: {0}")]
    ChunkConflict(String),

    #[error("temporary file corrupted: {0}")]
    TempFileCorrupted(String),

    #[error("checksum mismatch: {0}")]
    ChecksumMismatch(String),

    #[error("insufficient storage: need {needed_bytes} bytes, available {available_bytes} bytes")]
    InsufficientStorage {
        needed_bytes: u64,
        available_bytes: u64,
    },

    #[error("invalid transfer state: {0}")]
    InvalidState(String),

    #[error("ble protocol error: {0}")]
    BleProtocol(String),

    #[error("tls/crypto error: {0}")]
    Crypto(String),

    #[error("network/transport error: {0}")]
    Transport(String),

    #[error("cancelled by user")]
    Cancelled,

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl CoreError {
    /// A volume may fill between the space check and a write, flush or
    /// SQLite commit. These failures do not include a reliable byte count.
    pub(crate) fn disk_full(&self) -> bool {
        match self {
            Self::InsufficientStorage { .. } => true,
            Self::Io(err) => err.kind() == std::io::ErrorKind::StorageFull,
            Self::Sqlite(err) => err.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull),
            _ => false,
        }
    }

    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::InvalidPath(m) => ApiError::new(ErrorCode::InvalidPath, m, false),
            Self::InvalidChunkBounds(m) => ApiError::new(ErrorCode::InvalidChunkBounds, m, false),
            Self::AuthInvalidOrExpired(m) => {
                ApiError::new(ErrorCode::AuthInvalidOrExpired, m, true)
            }
            Self::TransferRejected(m) => ApiError::new(ErrorCode::TransferRejected, m, false),
            Self::TransferNotFound(m) => ApiError::new(ErrorCode::TransferNotFound, m, false),
            Self::SourceFileChanged(m) => ApiError::new(ErrorCode::SourceFileChanged, m, false),
            Self::ChunkConflict(m) => ApiError::new(ErrorCode::ChunkConflict, m, false),
            Self::TempFileCorrupted(m) => ApiError::new(ErrorCode::TempFileCorrupted, m, true),
            Self::ChecksumMismatch(m) => ApiError::new(ErrorCode::ChecksumMismatch, m, true),
            Self::InsufficientStorage {
                needed_bytes,
                available_bytes,
            } => {
                let mut error =
                    ApiError::new(ErrorCode::InsufficientStorage, self.to_string(), true);
                error.storage = Some(StorageNeeded {
                    needed_bytes: *needed_bytes,
                    available_bytes: *available_bytes,
                });
                error
            }
            other if other.disk_full() => ApiError::new(
                ErrorCode::InsufficientStorage,
                "接收端空间不足，请清理空间后继续",
                true,
            ),
            Self::InvalidState(m) => ApiError::new(ErrorCode::InvalidState, m, true),
            _ => ApiError::new(ErrorCode::InternalError, self.to_string(), true),
        }
    }

    pub fn from_api_error(err: ApiError) -> Self {
        match err.error_code {
            ErrorCode::InvalidPath => Self::InvalidPath(err.message),
            ErrorCode::InvalidChunkBounds => Self::InvalidChunkBounds(err.message),
            ErrorCode::AuthInvalidOrExpired => Self::AuthInvalidOrExpired(err.message),
            ErrorCode::TransferRejected => Self::TransferRejected(err.message),
            ErrorCode::TransferNotFound => Self::TransferNotFound(err.message),
            ErrorCode::SourceFileChanged => Self::SourceFileChanged(err.message),
            ErrorCode::ChunkConflict => Self::ChunkConflict(err.message),
            ErrorCode::TempFileCorrupted => Self::TempFileCorrupted(err.message),
            ErrorCode::ChecksumMismatch => Self::ChecksumMismatch(err.message),
            ErrorCode::InsufficientStorage => {
                let info = err
                    .storage
                    .or_else(|| legacy_space(&err.message))
                    .unwrap_or(StorageNeeded {
                        needed_bytes: 0,
                        available_bytes: 0,
                    });
                Self::InsufficientStorage {
                    needed_bytes: info.needed_bytes,
                    available_bytes: info.available_bytes,
                }
            }
            ErrorCode::InvalidState => Self::InvalidState(err.message),
            ErrorCode::InternalError => Self::Transport(err.message),
        }
    }
}

pub type Result<T> = std::result::Result<T, CoreError>;

// v0.6 transmitted only the display string. Accept its exact format.
fn legacy_space(message: &str) -> Option<StorageNeeded> {
    let (need, available) = message
        .strip_prefix("insufficient storage: need ")?
        .strip_suffix(" bytes")?
        .split_once(" bytes, available ")?;
    Some(StorageNeeded {
        needed_bytes: need.parse().ok()?,
        available_bytes: available.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_round_trip_and_legacy_peer() {
        let local = CoreError::InsufficientStorage {
            needed_bytes: 8_589_934_592,
            available_bytes: 342_881_280,
        };
        let mut json = serde_json::to_value(local.to_api_error()).unwrap();
        assert_eq!(json["storage"]["needed_bytes"], 8_589_934_592u64);
        for _ in 0..2 {
            let incoming: ApiError = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(
                CoreError::from_api_error(incoming).to_string(),
                local.to_string()
            );
            json.as_object_mut().unwrap().remove("storage");
        }
        let other = serde_json::to_value(CoreError::Cancelled.to_api_error()).unwrap();
        assert!(other.get("storage").is_none());
    }
}

#[cfg(test)]
mod write_errors {
    use super::*;
    #[test]
    fn write_failure_no_space_on_flush_or_database_reaches_sender_as_507() {
        for e in [
            CoreError::Io(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            CoreError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                None,
            )),
        ] {
            let api = e.to_api_error();
            assert_eq!(api.error_code.http_status().as_u16(), 507);
            assert!(matches!(
                CoreError::from_api_error(api),
                CoreError::InsufficientStorage { .. }
            ));
        }
    }
}

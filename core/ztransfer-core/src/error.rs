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

/// JSON error envelope returned by the ztransfer/1 HTTP API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub error_code: ErrorCode,
    pub message: String,
    pub recoverable: bool,
}

impl ApiError {
    pub fn new(error_code: ErrorCode, message: impl Into<String>, recoverable: bool) -> Self {
        Self {
            error_code,
            message: message.into(),
            recoverable,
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
            Self::InsufficientStorage { .. } => {
                ApiError::new(ErrorCode::InsufficientStorage, self.to_string(), true)
            }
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
            ErrorCode::InsufficientStorage => Self::InsufficientStorage {
                needed_bytes: 0,
                available_bytes: 0,
            },
            ErrorCode::InvalidState => Self::InvalidState(err.message),
            ErrorCode::InternalError => Self::Transport(err.message),
        }
    }
}

pub type Result<T> = std::result::Result<T, CoreError>;

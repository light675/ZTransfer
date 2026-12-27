// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Three-tier adaptive compression & folder tree / small-file batch engine.
//!
//! Compression policy (benefit depends on CPU and link throughput):
//! 1. Tier 1 (Fast-Skip): Known pre-compressed extensions skip compression with 0 CPU overhead.
//! 2. Tier 2 (Probe + Throughput Guard): First chunk is probed with Zstd level 1; compression
//!    is enabled ONLY if ratio <= 0.85 AND compression throughput >= 2x network throughput.
//!    Later chunks dynamically drop back to Raw if ratio or speed degrades.
//! 3. Tier 3 (Small-File Batching): Continuous small files (< 1 MiB) inside folders are grouped
//!    into <= 8 MiB streaming bundles, adaptively compressed once, and unpacked atomically.
//!    Empty directories are preserved verbatim.

use crate::error::{CoreError, Result};
use crate::path_safety::validate_relative_path;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

/// Files strictly smaller than 1 MiB inside a folder/batch are candidates for small-file bundling.
pub const SMALL_FILE_THRESHOLD_BYTES: u64 = 1024 * 1024;

/// Maximum uncompressed raw payload per small-file bundle (8 MiB).
pub const MAX_BUNDLE_RAW_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum number of small files per bundle.
pub const MAX_BUNDLE_FILES: usize = 500;

/// Zstd level 1 offers the best speed/ratio balance (typically 350-600 MB/s per core).
pub const ZSTD_FAST_LEVEL: i32 = 1;

/// Minimum compression savings required (compressed <= 85% of raw).
pub const MAX_WORTHWHILE_RATIO: f64 = 0.85;

/// Wire header values for chunk/bundle compression.
pub const HDR_COMPRESSION: &str = "x-ztransfer-compression";
pub const HDR_RAW_LENGTH: &str = "x-ztransfer-raw-length";

/// Known pre-compressed / high-entropy file extensions that skip compression immediately.
const PRECOMPRESSED_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "webm", "m4v", "ts", "flv", "wmv", "jpg", "jpeg", "heic", "heif",
    "png", "webp", "gif", "avif", "jxl", "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst",
    "lz4", "br", "mp3", "aac", "m4a", "flac", "ogg", "opus", "wma", "apk", "hap", "ipa", "dmg",
    "iso", "deb", "rpm", "pdf", "docx", "xlsx", "pptx", "woff2",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionAlgo {
    #[default]
    None,
    Zstd,
}

impl CompressionAlgo {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Zstd => "zstd",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "none" | "" => Ok(Self::None),
            "zstd" => Ok(Self::Zstd),
            other => Err(CoreError::InvalidChunkBounds(format!(
                "unsupported compression algorithm: {other}"
            ))),
        }
    }
}

/// Tier 1 check: returns true if the filename extension is already compressed.
pub fn is_precompressed_extension(relative_path: &str) -> bool {
    Path::new(relative_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| PRECOMPRESSED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Output of compressing (or skipping) a single chunk/bundle.
#[derive(Debug, Clone)]
pub struct EncodedPayload {
    pub algo: CompressionAlgo,
    pub wire_bytes: Vec<u8>,
    pub raw_len: usize,
    pub compress_duration_ms: u128,
}

/// Tier 1 + Tier 2 per-transfer adaptive compressor.
#[derive(Debug, Clone)]
pub struct AdaptiveCompressor {
    enabled: bool,
    probed: bool,
    bytes_raw_total: u64,
    bytes_wire_total: u64,
}

impl AdaptiveCompressor {
    pub fn for_path(relative_path: &str) -> Self {
        Self {
            enabled: !is_precompressed_extension(relative_path),
            probed: false,
            bytes_raw_total: 0,
            bytes_wire_total: 0,
        }
    }

    pub fn for_bundle() -> Self {
        Self {
            enabled: true,
            probed: false,
            bytes_raw_total: 0,
            bytes_wire_total: 0,
        }
    }

    pub fn is_compression_active(&self) -> bool {
        self.enabled
    }

    pub fn saved_bytes(&self) -> u64 {
        self.bytes_raw_total.saturating_sub(self.bytes_wire_total)
    }

    /// Adaptively compress `raw` given the currently observed network throughput (`observed_net_bps`).
    /// Never emits compressed bytes larger than 85% of raw, and auto-disables compression if
    /// CPU speed would bottleneck the Wi-Fi link.
    pub fn encode(&mut self, raw: &[u8], observed_net_bps: Option<f64>) -> EncodedPayload {
        self.encode_owned(raw.to_vec(), observed_net_bps)
    }

    /// Transfer ownership to the wire on a raw fallback, without copying the whole chunk.
    pub fn encode_owned(
        &mut self,
        mut raw: Vec<u8>,
        observed_net_bps: Option<f64>,
    ) -> EncodedPayload {
        self.encode_reusing(&mut raw, observed_net_bps)
    }

    /// Compression leaves the source buffer available for the next read.
    /// Sending raw bytes moves it to the HTTP request until the last retry.
    pub(crate) fn encode_reusing(
        &mut self,
        raw: &mut Vec<u8>,
        observed_net_bps: Option<f64>,
    ) -> EncodedPayload {
        let raw_len = raw.len();
        self.bytes_raw_total += raw_len as u64;

        if !self.enabled || raw_len < 4096 {
            self.bytes_wire_total += raw_len as u64;
            return EncodedPayload {
                algo: CompressionAlgo::None,
                wire_bytes: std::mem::take(raw),
                raw_len,
                compress_duration_ms: 0,
            };
        }

        let started = Instant::now();
        let compressed = match zstd::bulk::compress(raw, ZSTD_FAST_LEVEL) {
            Ok(c) => c,
            Err(_) => {
                self.enabled = false;
                self.bytes_wire_total += raw_len as u64;
                return EncodedPayload {
                    algo: CompressionAlgo::None,
                    wire_bytes: std::mem::take(raw),
                    raw_len,
                    compress_duration_ms: started.elapsed().as_millis(),
                };
            }
        };
        let elapsed_secs = started.elapsed().as_secs_f64().max(1e-6);
        let ratio = compressed.len() as f64 / raw_len as f64;
        let compress_bps = raw_len as f64 / elapsed_secs;

        // Require >= 15% savings AND CPU compression speed >= 2x Wi-Fi speed (min 30 MB/s floor).
        let min_required_bps = observed_net_bps
            .map(|net| (net * 2.0).max(30_000_000.0))
            .unwrap_or(30_000_000.0);

        let worthwhile = ratio <= MAX_WORTHWHILE_RATIO && compress_bps >= min_required_bps;
        self.probed = true;

        if worthwhile {
            self.bytes_wire_total += compressed.len() as u64;
            EncodedPayload {
                algo: CompressionAlgo::Zstd,
                wire_bytes: compressed,
                raw_len,
                compress_duration_ms: started.elapsed().as_millis(),
            }
        } else {
            // Dynamically downgrade remaining chunks to Raw so we never slow down total time!
            self.enabled = false;
            self.bytes_wire_total += raw_len as u64;
            EncodedPayload {
                algo: CompressionAlgo::None,
                wire_bytes: std::mem::take(raw),
                raw_len,
                compress_duration_ms: started.elapsed().as_millis(),
            }
        }
    }
}

/// Decompress a received chunk/bundle payload with strict exact-size bomb protection.
pub fn decode_payload(
    algo: CompressionAlgo,
    wire_bytes: &[u8],
    expected_raw_len: usize,
) -> Result<Vec<u8>> {
    match algo {
        CompressionAlgo::None => {
            if wire_bytes.len() != expected_raw_len {
                return Err(CoreError::InvalidChunkBounds(format!(
                    "raw payload length {} != expected {}",
                    wire_bytes.len(),
                    expected_raw_len
                )));
            }
            Ok(wire_bytes.to_vec())
        }
        CompressionAlgo::Zstd => {
            // Guard against decompression bombs: never allocate beyond expected_raw_len + 1.
            let decoded = zstd::bulk::decompress(wire_bytes, expected_raw_len).map_err(|e| {
                CoreError::ChecksumMismatch(format!("zstd decompression failed: {e}"))
            })?;
            if decoded.len() != expected_raw_len {
                return Err(CoreError::InvalidChunkBounds(format!(
                    "decompressed length {} != expected {}",
                    decoded.len(),
                    expected_raw_len
                )));
            }
            Ok(decoded)
        }
    }
}

mod scan;
pub use scan::{scan_transfer_inputs, ScannedBatch, ScannedFile};

mod bundle;
pub(crate) use bundle::{pack_cancellable, recheck_bundle, unpack_view};
pub use bundle::{pack_small_file_bundle, unpack_small_file_bundle, BundleFileEntry};

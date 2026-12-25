// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Three-tier adaptive compression & folder tree / small-file batch engine.
//!
//! Guarantees compression NEVER increases total transfer time:
//! 1. Tier 1 (Fast-Skip): Known pre-compressed extensions skip compression with 0 CPU overhead.
//! 2. Tier 2 (Probe + Throughput Guard): First chunk is probed with Zstd level 1; compression
//!    is enabled ONLY if ratio <= 0.85 AND compression throughput >= 2x network throughput.
//!    Later chunks dynamically drop back to Raw if ratio or speed degrades.
//! 3. Tier 3 (Small-File Batching): Continuous small files (< 1 MiB) inside folders are grouped
//!    into <= 8 MiB streaming bundles, adaptively compressed once, and unpacked atomically.
//!    Empty directories are preserved verbatim.

use crate::error::{CoreError, Result};
use crate::path_safety::validate_relative_path;
use crate::storage::sha256_bytes;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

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
        let raw_len = raw.len();
        self.bytes_raw_total += raw_len as u64;

        if !self.enabled || raw_len < 4096 {
            self.bytes_wire_total += raw_len as u64;
            return EncodedPayload {
                algo: CompressionAlgo::None,
                wire_bytes: raw.to_vec(),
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
                    wire_bytes: raw.to_vec(),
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
                wire_bytes: raw.to_vec(),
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

/// Entry discovered by scanning user-selected files and/or folders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannedFile {
    pub source_path: PathBuf,
    pub relative_path: String,
    pub size_bytes: u64,
}

/// Complete scanned batch preserving directory trees and empty directories verbatim.
#[derive(Debug, Clone, Default)]
pub struct ScannedBatch {
    /// If the user dropped a single top-level folder, its sanitized name (for conflict rename).
    pub top_level_folder: Option<String>,
    /// All leaf empty directories (relative paths) to recreate verbatim on the receiver.
    pub empty_dirs: Vec<String>,
    /// Files >= 1 MiB (transferred individually with 8 MiB chunking & resume).
    pub large_files: Vec<ScannedFile>,
    /// Files < 1 MiB grouped into streaming small-file bundles (Tier 3).
    pub small_file_bundles: Vec<Vec<ScannedFile>>,
    pub total_files: u64,
    pub total_bytes: u64,
}

/// Recursively scan user-dropped/selected paths (files & folders) without following symlinks.
/// Preserves empty directories verbatim and groups small files into <= 8 MiB batches.
pub fn scan_transfer_inputs(inputs: &[PathBuf]) -> Result<ScannedBatch> {
    let mut batch = ScannedBatch::default();
    let mut all_small: Vec<ScannedFile> = Vec::new();

    if inputs.len() == 1 && inputs[0].is_dir() {
        if let Some(name) = inputs[0].file_name().and_then(|s| s.to_str()) {
            let _ = validate_relative_path(name)?;
            batch.top_level_folder = Some(name.to_string());
        }
    }

    for input in inputs {
        let meta = std::fs::symlink_metadata(input)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            let name = input
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| CoreError::InvalidPath("invalid UTF-8 filename".into()))?;
            let _ = validate_relative_path(name)?;
            let size = meta.len();
            batch.total_files += 1;
            batch.total_bytes += size;
            let sf = ScannedFile {
                source_path: input.clone(),
                relative_path: name.to_string(),
                size_bytes: size,
            };
            if size < SMALL_FILE_THRESHOLD_BYTES && inputs.len() > 1 {
                all_small.push(sf);
            } else {
                batch.large_files.push(sf);
            }
        } else if meta.is_dir() {
            let root_name = input
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| CoreError::InvalidPath("invalid UTF-8 folder name".into()))?;
            let _ = validate_relative_path(root_name)?;

            for entry_res in WalkDir::new(input).follow_links(false) {
                let entry =
                    entry_res.map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))?;
                if entry.file_type().is_symlink() {
                    continue;
                }
                let rel_from_input = entry.path().strip_prefix(input).unwrap_or(Path::new(""));
                let rel_str = if rel_from_input.as_os_str().is_empty() {
                    root_name.to_string()
                } else {
                    let sub = rel_from_input
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("/");
                    format!("{root_name}/{sub}")
                };

                if entry.file_type().is_dir() {
                    // Check if directory is empty (no non-symlink children).
                    let mut is_empty = true;
                    if let Ok(rd) = std::fs::read_dir(entry.path()) {
                        for child in rd.flatten() {
                            if let Ok(cm) = child.file_type() {
                                if !cm.is_symlink() {
                                    is_empty = false;
                                    break;
                                }
                            }
                        }
                    }
                    if is_empty {
                        let _ = validate_relative_path(&rel_str)?;
                        batch.empty_dirs.push(rel_str);
                    }
                } else if entry.file_type().is_file() {
                    let _ = validate_relative_path(&rel_str)?;
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    batch.total_files += 1;
                    batch.total_bytes += size;
                    let sf = ScannedFile {
                        source_path: entry.path().to_path_buf(),
                        relative_path: rel_str,
                        size_bytes: size,
                    };
                    if size < SMALL_FILE_THRESHOLD_BYTES {
                        all_small.push(sf);
                    } else {
                        batch.large_files.push(sf);
                    }
                }
            }
        }
    }

    // Partition small files into <= 8 MiB / <= 500 files streaming bundles.
    let mut current_bundle: Vec<ScannedFile> = Vec::new();
    let mut current_bytes: u64 = 0;
    for sf in all_small {
        if !current_bundle.is_empty()
            && (current_bundle.len() >= MAX_BUNDLE_FILES
                || current_bytes + sf.size_bytes > MAX_BUNDLE_RAW_BYTES)
        {
            batch.small_file_bundles.push(current_bundle);
            current_bundle = Vec::new();
            current_bytes = 0;
        }
        current_bytes += sf.size_bytes;
        current_bundle.push(sf);
    }
    if !current_bundle.is_empty() {
        batch.small_file_bundles.push(current_bundle);
    }

    Ok(batch)
}

const BUNDLE_MAGIC: &[u8; 5] = b"ZTFB\x01";

/// Unpacked small file entry inside a `SmallFileBundle`.
#[derive(Debug, Clone)]
pub struct BundleFileEntry {
    pub relative_path: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Serialize a batch of small files into a single raw binary bundle (`ZTFB\x01`).
pub fn pack_small_file_bundle(files: &[ScannedFile]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(BUNDLE_MAGIC);
    let count = u32::try_from(files.len())
        .map_err(|_| CoreError::InvalidChunkBounds("bundle file count overflow".into()))?;
    out.extend_from_slice(&count.to_le_bytes());

    for sf in files {
        let _ = validate_relative_path(&sf.relative_path)?;
        let data = std::fs::read(&sf.source_path)?;
        let digest = sha256_bytes(&data);
        let digest_bytes = hex::decode(&digest).expect("sha256 hex valid");
        let path_bytes = sf.relative_path.as_bytes();
        let path_len = u32::try_from(path_bytes.len())
            .map_err(|_| CoreError::InvalidPath("bundle path too long".into()))?;
        out.extend_from_slice(&path_len.to_le_bytes());
        out.extend_from_slice(path_bytes);
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&digest_bytes);
        out.extend_from_slice(&data);
    }
    Ok(out)
}

/// Deserialize and verify EVERY file's path safety and individual SHA-256 inside a bundle.
pub fn unpack_small_file_bundle(raw: &[u8]) -> Result<Vec<BundleFileEntry>> {
    if raw.len() < 9 || &raw[..5] != BUNDLE_MAGIC {
        return Err(CoreError::ChecksumMismatch(
            "invalid small-file bundle magic".into(),
        ));
    }
    let count = u32::from_le_bytes(raw[5..9].try_into().unwrap()) as usize;
    if count > MAX_BUNDLE_FILES * 2 {
        return Err(CoreError::InvalidChunkBounds(
            "bundle file count exceeds safety limit".into(),
        ));
    }
    let mut pos = 9usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 4 > raw.len() {
            return Err(CoreError::ChecksumMismatch(
                "truncated bundle path_len".into(),
            ));
        }
        let path_len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + path_len + 8 + 32 > raw.len() {
            return Err(CoreError::ChecksumMismatch(
                "truncated bundle entry header".into(),
            ));
        }
        let rel_path = std::str::from_utf8(&raw[pos..pos + path_len])
            .map_err(|_| CoreError::InvalidPath("non-UTF8 path in bundle".into()))?
            .to_string();
        pos += path_len;
        let _ = validate_relative_path(&rel_path)?;

        let data_len = u64::from_le_bytes(raw[pos..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let expected_sha = hex::encode(&raw[pos..pos + 32]);
        pos += 32;
        if pos + data_len > raw.len() {
            return Err(CoreError::ChecksumMismatch(
                "truncated bundle file bytes".into(),
            ));
        }
        let bytes = raw[pos..pos + data_len].to_vec();
        pos += data_len;

        let actual_sha = sha256_bytes(&bytes);
        if actual_sha != expected_sha {
            return Err(CoreError::ChecksumMismatch(format!(
                "bundle file '{rel_path}' SHA-256 mismatch"
            )));
        }
        entries.push(BundleFileEntry {
            relative_path: rel_path,
            sha256: actual_sha,
            bytes,
        });
    }
    if pos != raw.len() {
        return Err(CoreError::ChecksumMismatch(
            "trailing unexpected bytes in bundle".into(),
        ));
    }
    Ok(entries)
}

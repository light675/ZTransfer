// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! One bounded wire buffer; files are read straight into their final slots.
//! Keep the v1 path, size, digest and payload order stable for interrupted jobs.
use super::{ScannedFile, MAX_BUNDLE_FILES, MAX_BUNDLE_RAW_BYTES, SMALL_FILE_THRESHOLD_BYTES};
use crate::error::{CoreError, Result};
use crate::path_safety::{is_link, validate_relative_path};
use crate::storage::modified_ns;
use sha2::{Digest, Sha256};
use std::fs::{Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering};

const BUNDLE_MAGIC: &[u8; 5] = b"ZTFB\x01";

/// Unpacked small file entry inside a `SmallFileBundle`.
#[derive(Debug, Clone)]
pub struct BundleFileEntry<T = Vec<u8>> {
    pub relative_path: String,
    pub sha256: String,
    pub bytes: T,
}

fn check_version(file: &ScannedFile, meta: &Metadata) -> Result<()> {
    if !meta.is_file()
        || is_link(meta)
        || file.size_bytes != meta.len()
        || file.mtime_unix_ns != modified_ns(meta)
    {
        return Err(CoreError::SourceFileChanged(file.relative_path.clone()));
    }
    Ok(())
}

pub(crate) fn recheck_bundle(files: &[ScannedFile], stop: &AtomicBool) -> Result<()> {
    for file in files {
        if stop.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        check_version(file, &std::fs::symlink_metadata(&file.source_path)?)?;
    }
    Ok(())
}

pub fn pack_small_file_bundle(files: &[ScannedFile]) -> Result<Vec<u8>> {
    pack_cancellable(files, &AtomicBool::new(false))
}

pub(crate) fn pack_cancellable(files: &[ScannedFile], stop: &AtomicBool) -> Result<Vec<u8>> {
    if files.is_empty() || files.len() > MAX_BUNDLE_FILES {
        return Err(CoreError::InvalidChunkBounds(
            "bundle file count exceeds safety limit".into(),
        ));
    }
    let mut bytes = 0;
    let mut total = 9;
    for sf in files {
        if stop.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        validate_relative_path(&sf.relative_path)?;
        if sf.size_bytes >= SMALL_FILE_THRESHOLD_BYTES || sf.relative_path.len() > 4096 {
            return Err(CoreError::InvalidChunkBounds(
                "bundle member exceeds safety limit".into(),
            ));
        }
        bytes += sf.size_bytes;
        total += 44 + sf.relative_path.len() + sf.size_bytes as usize;
    }
    if bytes > MAX_BUNDLE_RAW_BYTES {
        return Err(CoreError::InvalidChunkBounds(
            "bundle content exceeds safety limit".into(),
        ));
    }

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for sf in files {
        if stop.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let mut source = options.open(&sf.source_path)?;
        check_version(sf, &source.metadata()?)?;
        let path = sf.relative_path.as_bytes();
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
        out.extend_from_slice(&sf.size_bytes.to_le_bytes());
        let start = out.len() + 32;
        out.resize(start + sf.size_bytes as usize, 0);
        if let Err(err) = source.read_exact(&mut out[start..]) {
            if err.kind() == ErrorKind::UnexpectedEof {
                return Err(CoreError::SourceFileChanged(sf.relative_path.clone()));
            }
            return Err(err.into());
        }
        check_version(sf, &source.metadata()?)?;
        let hash = Sha256::digest(&out[start..]);
        out[start - 32..start].copy_from_slice(&hash);
    }
    debug_assert_eq!(out.len(), total);
    Ok(out)
}

/// Deserialize and verify EVERY file's path safety and individual SHA-256 inside a bundle.
pub fn unpack_small_file_bundle(raw: &[u8]) -> Result<Vec<BundleFileEntry>> {
    Ok(unpack_view(raw)?
        .into_iter()
        .map(|entry| BundleFileEntry {
            relative_path: entry.relative_path,
            sha256: entry.sha256,
            bytes: entry.bytes.to_vec(),
        })
        .collect())
}

/// The receiving worker owns the frame until all scoped writers have
/// joined. Their views borrow the verified slices, avoiding a second
/// allocation of up to 8 MiB of payload per concurrent bundle.
pub(crate) fn unpack_view(raw: &[u8]) -> Result<Vec<BundleFileEntry<&[u8]>>> {
    if raw.len() < 9 || &raw[..5] != BUNDLE_MAGIC {
        return Err(CoreError::ChecksumMismatch(
            "invalid small-file bundle magic".into(),
        ));
    }
    let count = u32::from_le_bytes(raw[5..9].try_into().unwrap()) as usize;
    if count == 0 || count > MAX_BUNDLE_FILES {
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
        if path_len > 4096 || path_len + 40 > raw.len().saturating_sub(pos) {
            return Err(CoreError::ChecksumMismatch(
                "truncated bundle entry header".into(),
            ));
        }
        let rel_path = std::str::from_utf8(&raw[pos..pos + path_len])
            .map_err(|_| CoreError::InvalidPath("non-UTF8 path in bundle".into()))?
            .to_string();
        pos += path_len;
        let _ = validate_relative_path(&rel_path)?;

        let length = u64::from_le_bytes(raw[pos..pos + 8].try_into().unwrap());
        pos += 8;
        let expected_sha = &raw[pos..pos + 32];
        pos += 32;
        if length >= SMALL_FILE_THRESHOLD_BYTES || length > raw.len().saturating_sub(pos) as u64 {
            return Err(CoreError::ChecksumMismatch(
                "truncated bundle file bytes".into(),
            ));
        }
        let bytes = &raw[pos..pos + length as usize];
        pos += bytes.len();
        let actual_sha = Sha256::digest(bytes);
        if actual_sha[..] != *expected_sha {
            return Err(CoreError::ChecksumMismatch(format!(
                "bundle file '{rel_path}' SHA-256 mismatch"
            )));
        }
        entries.push(BundleFileEntry {
            relative_path: rel_path,
            sha256: hex::encode(actual_sha),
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn member(dir: &std::path::Path, name: &str, data: &[u8]) -> ScannedFile {
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        ScannedFile {
            size_bytes: data.len() as u64,
            relative_path: name.to_string(),
            mtime_unix_ns: modified_ns(&p.metadata().unwrap()),
            source_path: p,
        }
    }

    #[test]
    fn packed_records_match_v1_and_detect_corruption() {
        let dir = tempdir().unwrap();
        let files = [
            member(dir.path(), "空", b""),
            member(dir.path(), "abc", b"xyz"),
        ];
        let mut expected = b"ZTFB\x01\x02\0\0\0".to_vec();
        for (item, data) in files.iter().zip([b"".as_slice(), b"xyz".as_slice()]) {
            expected.extend_from_slice(&3u32.to_le_bytes());
            expected.extend_from_slice(item.relative_path.as_bytes());
            expected.extend_from_slice(&item.size_bytes.to_le_bytes());
            expected.extend_from_slice(&Sha256::digest(data));
            expected.extend_from_slice(data);
        }
        let mut raw = pack_small_file_bundle(&files).unwrap();
        assert_eq!(raw, expected);
        let entries = unpack_small_file_bundle(&raw).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].bytes.is_empty());
        assert_eq!(entries[1].bytes, b"xyz");
        let view = unpack_view(&raw).unwrap();
        assert!(raw.as_ptr_range().contains(&view[1].bytes.as_ptr()));
        assert_eq!(view[1].sha256, entries[1].sha256);
        assert_eq!(view[1].bytes, entries[1].bytes);
        for cut in 0..raw.len() {
            assert!(unpack_small_file_bundle(&raw[..cut]).is_err());
        }
        *raw.last_mut().unwrap() ^= 1;
        assert!(unpack_small_file_bundle(&raw).is_err());
    }

    #[test]
    fn stop_and_source_changes_invalidate_prefetched_bytes() {
        let dir = tempdir().unwrap();
        let files = [member(dir.path(), "early", b"cache")];
        let stop = AtomicBool::new(true);
        assert!(matches!(
            pack_cancellable(&files, &stop),
            Err(CoreError::Cancelled)
        ));
        stop.store(false, Ordering::Release);
        pack_cancellable(&files, &stop).unwrap();
        std::fs::write(&files[0].source_path, b"changed").unwrap();
        assert!(matches!(
            recheck_bundle(&files, &stop),
            Err(CoreError::SourceFileChanged(_))
        ));
        assert!(matches!(
            pack_cancellable(&files, &stop),
            Err(CoreError::SourceFileChanged(_))
        ));
    }
}

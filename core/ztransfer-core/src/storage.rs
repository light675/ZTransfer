// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use crate::path_safety::validate_relative_path;
use crate::protocol::{FileManifest, VERSION_SAMPLE_BYTES};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Streaming buffer size for full-file SHA-256 verification (1 MiB, bounded memory).
const STREAM_HASH_BUF_SIZE: usize = 1024 * 1024;

/// Safety margin kept free on target filesystem (4 MiB).
pub const DISK_SPACE_SAFETY_MARGIN: u64 = 4 * 1024 * 1024;

/// Staging subdirectory inside the approved receive directory.
pub const STAGING_DIR_NAME: &str = ".ztransfer-staging";

/// Compute SHA-256 hex digest of an in-memory slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Compute SHA-256 hex digest of a file using bounded streaming reads.
pub fn compute_file_sha256(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_HASH_BUF_SIZE];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| CoreError::InvalidChunkBounds("file length overflow".into()))?;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// Build a `FileManifest` without loading the full file into memory.
pub fn build_file_manifest(
    source_path: &Path,
    relative_path: &str,
    chunk_size: u32,
) -> Result<FileManifest> {
    let _ = validate_relative_path(relative_path)?;
    let meta = std::fs::metadata(source_path)?;
    if !meta.is_file() {
        return Err(CoreError::InvalidPath(format!(
            "source is not a regular file: {}",
            source_path.display()
        )));
    }
    let size_bytes = meta.len();
    let total_chunks = FileManifest::compute_total_chunks(size_bytes, chunk_size)?;
    let mtime_unix_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);

    let file = File::open(source_path)?;
    let head_len = size_bytes.min(VERSION_SAMPLE_BYTES) as usize;
    let head_bytes = if head_len == 0 {
        Vec::new()
    } else {
        read_exact_at(&file, 0, head_len)?
    };
    let head_sha256 = sha256_bytes(&head_bytes);

    let tail_len = size_bytes.min(VERSION_SAMPLE_BYTES) as usize;
    let tail_bytes = if tail_len == 0 {
        Vec::new()
    } else {
        let tail_offset = size_bytes - tail_len as u64;
        read_exact_at(&file, tail_offset, tail_len)?
    };
    let tail_sha256 = sha256_bytes(&tail_bytes);

    let file_version_hash = FileManifest::compute_version_hash(
        size_bytes,
        mtime_unix_ns,
        chunk_size,
        &head_sha256,
        &tail_sha256,
    );

    Ok(FileManifest {
        relative_path: relative_path.to_string(),
        size_bytes,
        mtime_unix_ns,
        chunk_size,
        total_chunks,
        head_sha256,
        tail_sha256,
        file_version_hash,
    })
}

/// Read an exact chunk at a 64-bit byte offset without mutating file seek cursor.
pub fn read_chunk_at(path: &Path, offset: u64, len: usize) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    read_exact_at(&file, offset, len)
}

#[cfg(unix)]
pub fn read_exact_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let mut buf = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        let n = file.read_at(&mut buf[filled..], offset + filled as u64)?;
        if n == 0 {
            return Err(CoreError::SourceFileChanged(format!(
                "unexpected EOF reading offset {offset} len {len} (got {filled})"
            )));
        }
        filled += n;
    }
    Ok(buf)
}

#[cfg(windows)]
pub fn read_exact_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>> {
    use std::os::windows::fs::FileExt;
    let mut buf = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        let n = file.seek_read(&mut buf[filled..], offset + filled as u64)?;
        if n == 0 {
            return Err(CoreError::SourceFileChanged(format!(
                "unexpected EOF reading offset {offset} len {len} (got {filled})"
            )));
        }
        filled += n;
    }
    Ok(buf)
}

/// Write an exact slice at a 64-bit byte offset without mutating file seek cursor.
#[cfg(unix)]
pub fn write_all_at(file: &File, offset: u64, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::FileExt;
    let mut written = 0usize;
    while written < data.len() {
        let n = file.write_at(&data[written..], offset + written as u64)?;
        if n == 0 {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write chunk data at offset",
            )));
        }
        written += n;
    }
    Ok(())
}

#[cfg(windows)]
pub fn write_all_at(file: &File, offset: u64, data: &[u8]) -> Result<()> {
    use std::os::windows::fs::FileExt;
    let mut written = 0usize;
    while written < data.len() {
        let n = file.seek_write(&data[written..], offset + written as u64)?;
        if n == 0 {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write chunk data at offset",
            )));
        }
        written += n;
    }
    Ok(())
}

/// Compute controlled staging temp file path for a transfer ID.
pub fn staging_temp_path(target_dir: &Path, transfer_id: &str) -> Result<PathBuf> {
    if transfer_id.is_empty()
        || transfer_id.len() > 128
        || !transfer_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CoreError::InvalidPath(format!(
            "invalid transfer_id for staging path: '{transfer_id}'"
        )));
    }
    let dir = target_dir.join(STAGING_DIR_NAME);
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(format!(".ztransfer.part.{transfer_id}")))
}

/// Open or create the staging temp file for random-access chunk writes.
pub fn open_staging_file(temp_path: &Path) -> Result<File> {
    if let Some(parent) = temp_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(temp_path)?;
    Ok(file)
}

/// Sync temp file and atomically move it into its approved destination path.
pub fn atomic_commit_file(temp_path: &Path, dest_path: &Path) -> Result<()> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    {
        let f = OpenOptions::new().read(true).write(true).open(temp_path)?;
        f.sync_all()?;
    }
    match std::fs::rename(temp_path, dest_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {
            std::fs::copy(temp_path, dest_path)?;
            let dest_f = OpenOptions::new().read(true).write(true).open(dest_path)?;
            dest_f.sync_all()?;
            std::fs::remove_file(temp_path)?;
        }
        Err(err) => return Err(CoreError::Io(err)),
    }
    sync_parent_dir(dest_path);
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) {}

/// Query available free bytes on the filesystem hosting `path`.
#[cfg(unix)]
pub fn available_disk_space(path: &Path) -> Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    std::fs::create_dir_all(path)?;
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| CoreError::InvalidPath("null byte in target directory path".into()))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(CoreError::Io(std::io::Error::last_os_error()));
    }
    let avail = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
    Ok(avail)
}

#[cfg(windows)]
pub fn available_disk_space(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    std::fs::create_dir_all(path)?;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_bytes_available: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(CoreError::Io(std::io::Error::last_os_error()));
    }
    Ok(free_bytes_available)
}

/// Ensure the destination filesystem has enough room for `remaining_bytes`.
pub fn check_disk_space(target_dir: &Path, remaining_bytes: u64) -> Result<()> {
    let available = available_disk_space(target_dir)?;
    let needed = remaining_bytes.saturating_add(DISK_SPACE_SAFETY_MARGIN);
    if available < needed {
        return Err(CoreError::InsufficientStorage {
            needed_bytes: needed,
            available_bytes: available,
        });
    }
    Ok(())
}

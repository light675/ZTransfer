// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

mod bundle;
mod commit;
mod source;
pub(crate) use bundle::BundleIo;
pub use commit::{atomic_commit_file, commit_verified_file};
pub(crate) use commit::{commit_tracked, resume_export};
pub(crate) use source::SourceFile;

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
    hash_until_cancelled(path, None)
}

pub(crate) fn hash_until_cancelled(
    path: &Path,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(u64, String)> {
    hash_handle(File::open(path)?, stop)
}

/// Hash the very same open file whose ownership or directory was checked.
pub(crate) fn hash_handle(
    file: File,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(u64, String)> {
    hash_with_progress(file, stop, |_| {})
}

pub(crate) fn hash_with_progress(
    mut file: File,
    stop: Option<&std::sync::atomic::AtomicBool>,
    read: impl Fn(u64),
) -> Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let size = file
        .metadata()?
        .len()
        .clamp(4096, STREAM_HASH_BUF_SIZE as u64) as usize;
    let mut buf = vec![0u8; size];
    let mut total: u64 = 0;
    loop {
        if stop.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(CoreError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| CoreError::InvalidChunkBounds("file length overflow".into()))?;
        read(total);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

pub(crate) fn modified_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Build a `FileManifest` without loading the full file into memory.
pub fn build_file_manifest(
    source_path: &Path,
    relative_path: &str,
    chunk_size: u32,
) -> Result<FileManifest> {
    open_manifest(source_path, relative_path, chunk_size).map(|(manifest, _)| manifest)
}

// Keep the sampled handle available to callers that send from it. This
// prevents a path swap between sampling, receipt verification and reading.
fn open_manifest(
    source_path: &Path,
    relative_path: &str,
    chunk_size: u32,
) -> Result<(FileManifest, File)> {
    let _ = validate_relative_path(relative_path)?;
    let meta = std::fs::symlink_metadata(source_path)?;
    if crate::path_safety::is_link(&meta) || !meta.is_file() {
        return Err(CoreError::InvalidPath(format!(
            "source is not a regular file: {}",
            source_path.display()
        )));
    }
    let size_bytes = meta.len();
    let total_chunks = FileManifest::compute_total_chunks(size_bytes, chunk_size)?;
    let mtime_unix_ns = modified_ns(&meta);

    let file = File::open(source_path)?;
    let head_len = size_bytes.min(VERSION_SAMPLE_BYTES) as usize;
    let head_bytes = if head_len == 0 {
        Vec::new()
    } else {
        read_exact_at(&file, 0, head_len)?
    };
    let head_sha256 = sha256_bytes(&head_bytes);

    let tail_sha256 = if size_bytes <= VERSION_SAMPLE_BYTES {
        head_sha256.clone()
    } else {
        let offset = size_bytes - VERSION_SAMPLE_BYTES;
        sha256_bytes(&read_exact_at(
            &file,
            offset,
            VERSION_SAMPLE_BYTES as usize,
        )?)
    };

    let file_version_hash = FileManifest::compute_version_hash(
        size_bytes,
        mtime_unix_ns,
        chunk_size,
        &head_sha256,
        &tail_sha256,
    );

    Ok((
        FileManifest {
            relative_path: relative_path.to_string(),
            size_bytes,
            mtime_unix_ns,
            chunk_size,
            total_chunks,
            head_sha256,
            tail_sha256,
            file_version_hash,
        },
        file,
    ))
}

/// Per-chunk cheap check. The final full digest and final manifest check still
/// gate publication, including changes that leave the file length unchanged.
pub(crate) fn check_source_version(path: &Path, manifest: &FileManifest) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file()
        || crate::path_safety::is_link(&meta)
        || meta.len() != manifest.size_bytes
        || modified_ns(&meta) != manifest.mtime_unix_ns
    {
        return Err(CoreError::SourceFileChanged(
            "源文件已变更，请重新发送".into(),
        ));
    }
    Ok(())
}

/// Read an exact chunk at a 64-bit byte offset.
pub fn read_chunk_at(path: &Path, offset: u64, len: usize) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    read_exact_at(&file, offset, len)
}

pub fn read_exact_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    read_reusing(file, offset, len, &mut buf)?;
    Ok(buf)
}

/// Reuse storage only within one transfer. The length is always adjusted to
/// the requested range, even at a short final chunk or after an I/O error.
pub(crate) fn read_reusing(file: &File, offset: u64, len: usize, buf: &mut Vec<u8>) -> Result<()> {
    buf.resize(len, 0);
    if let Err(err) = fill_at(file, offset, buf) {
        buf.clear();
        return Err(err);
    }
    Ok(())
}

fn fill_at(file: &File, offset: u64, buf: &mut [u8]) -> Result<()> {
    let len = buf.len();
    let mut filled = 0;
    while filled < len {
        let pos = offset
            .checked_add(filled as u64)
            .ok_or_else(|| CoreError::InvalidChunkBounds("读取位置超出范围".into()))?;
        #[cfg(unix)]
        let next = std::os::unix::fs::FileExt::read_at(file, &mut buf[filled..], pos);
        #[cfg(windows)]
        let next = std::os::windows::fs::FileExt::seek_read(file, &mut buf[filled..], pos);
        match next {
            Ok(0) => {
                return Err(CoreError::SourceFileChanged(format!(
                    "unexpected EOF reading offset {offset} len {len} (got {filled})"
                )))
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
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
    Ok(StageDirectory::new(target_dir)?.for_id(transfer_id))
}

/// Reuse the directory preparation, never a staging handle or its validation.
/// Each subsequent open still rejects linked files and linked directories.
pub(crate) struct StageDirectory(PathBuf);
impl StageDirectory {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        let dir = root.join(STAGING_DIR_NAME);
        std::fs::create_dir_all(&dir)?;
        check_staging_dir(&dir)?;
        Ok(Self(dir))
    }
    fn for_id(&self, id: &str) -> PathBuf {
        self.0.join(format!(".ztransfer.part.{id}"))
    }
    pub(crate) fn fresh(&self) -> PathBuf {
        self.for_id(&uuid::Uuid::new_v4().simple().to_string())
    }
}

fn check_staging_dir(dir: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() || crate::path_safety::is_link(&meta) {
        return Err(CoreError::InvalidPath(
            "staging directory must not be a link".into(),
        ));
    }
    Ok(())
}

/// Open a staging file without following a swapped symlink or writing to a hard-linked file.
pub fn open_staging_file(temp_path: &Path) -> Result<File> {
    open_part(temp_path, true, false)
}

pub(crate) fn create_stage(path: &Path) -> Result<File> {
    let file = open_part(path, false, true)?;
    file.sync_all()?;
    sync_parent_dir(path);
    Ok(file)
}

pub(crate) fn existing_stage(path: &Path) -> Result<File> {
    open_part(path, false, false)
}

fn open_part(temp_path: &Path, create: bool, exclusive: bool) -> Result<File> {
    let dir = temp_path
        .parent()
        .ok_or_else(|| CoreError::InvalidPath("missing staging directory".into()))?;
    check_staging_dir(dir)?;
    let mut options = OpenOptions::new();
    options
        .create(create)
        .create_new(exclusive)
        .read(true)
        .write(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(temp_path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || crate::path_safety::is_link(&meta) || has_multiple_links(&file)? {
        return Err(CoreError::InvalidPath(
            "invalid or linked staging file".into(),
        ));
    }
    Ok(file)
}

// Paths alone do not prove ownership. Persist stable file identity across
// restarts and compare the opened handle before any write or cleanup.
#[cfg(unix)]
pub(crate) fn file_key(file: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn file_key(file: &File) -> Result<String> {
    let m = win_file_info(file)?;
    Ok(format!(
        "{}:{}:{}:{}:{}",
        m.dwVolumeSerialNumber,
        m.nFileIndexHigh,
        m.nFileIndexLow,
        m.ftCreationTime.dwHighDateTime,
        m.ftCreationTime.dwLowDateTime
    ))
}

#[cfg(unix)]
fn has_multiple_links(file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() > 1)
}

#[cfg(windows)]
fn has_multiple_links(file: &File) -> Result<bool> {
    Ok(win_file_info(file)?.nNumberOfLinks > 1)
}

#[cfg(windows)]
fn win_file_info(
    file: &File,
) -> Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: file is borrowed across the call; Windows initializes info on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { info.assume_init() })
}

#[cfg(unix)]
pub(crate) fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_path: &Path) {}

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

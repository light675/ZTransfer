// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Publish without replacing a file created after conflict resolution.
//! HarmonyOS user-authorized Download grants creation but can deny rename/link.
//! On such volumes we create exclusively and verify a durable second copy.

use super::{check_disk_space, compute_file_sha256, existing_stage, file_key, sync_parent_dir};
use crate::error::{CoreError, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

#[cfg(windows)]
fn publish_without_replace(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let terminated = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let a = terminated(src);
    let b = terminated(dst);
    if a[..a.len() - 1].contains(&0) || b[..b.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: two live, NUL-terminated buffers. No REPLACE_EXISTING flag.
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// HarmonyOS can deny hard links even in the private files directory.
// Prefer the SDK's no-replace rename on that filesystem. Resolve the API
// lazily so earlier runtimes without renameat2 can still start the app.
#[cfg(target_env = "ohos")]
fn try_rename_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, sync::OnceLock};
    type RenameAt2 = unsafe extern "C" fn(
        libc::c_int,
        *const libc::c_char,
        libc::c_int,
        *const libc::c_char,
        libc::c_uint,
    ) -> libc::c_int;
    static API: OnceLock<Option<RenameAt2>> = OnceLock::new();
    let rename = API
        .get_or_init(|| {
            // SAFETY: the name is terminated. The ABI matches OHOS stdio.h
            // and libc stays loaded for the lifetime of the process.
            unsafe {
                let address = libc::dlsym(libc::RTLD_DEFAULT, c"renameat2".as_ptr());
                if address.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut libc::c_void, RenameAt2>(address))
                }
            }
        })
        .ok_or(io::ErrorKind::Unsupported)?;
    let from = CString::new(src.as_os_str().as_bytes())?;
    let to = CString::new(dst.as_os_str().as_bytes())?;
    const RENAME_NOREPLACE: libc::c_uint = 1;
    // SAFETY: both buffers are live and terminated until the call returns.
    if unsafe {
        rename(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            RENAME_NOREPLACE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn publish_without_replace(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_env = "ohos")]
    match try_rename_exclusive(src, dst) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::PermissionDenied
            ) || e.raw_os_error() == Some(libc::ENOSYS) => {}
        other => return other,
    }
    // link(2) refuses any existing file atomically.
    fs::hard_link(src, dst)?;
    sync_parent_dir(dst);
    fs::remove_file(src)
}

pub fn atomic_commit_file(src: &Path, dst: &Path) -> Result<()> {
    let (_, sha) = compute_file_sha256(src)?;
    commit_verified_file(src, dst, &sha)
}

pub fn commit_verified_file(src: &Path, dst: &Path, expected_sha: &str) -> Result<()> {
    commit_tracked(src, dst, expected_sha, &|_| Ok(()))
}

pub(crate) fn commit_tracked(
    src: &Path,
    dst: &Path,
    expected_sha: &str,
    on_create: &dyn Fn(&File) -> Result<()>,
) -> Result<()> {
    commit_part(src, dst, expected_sha, None, on_create)
}

pub(super) fn commit_part(
    src: &Path,
    dst: &Path,
    expected_sha: &str,
    group: Option<(&super::BundleIo, &str)>,
    on_create: &dyn Fn(&File) -> Result<()>,
) -> Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| CoreError::InvalidPath("missing destination parent".into()))?;
    // A group has already prepared and revalidated each parent. A removed
    // one must not be recreated underneath a replaced directory.
    if group.is_none() {
        fs::create_dir_all(parent)?;
    }
    let file = existing_stage(src)?;
    if let Some((_, expected)) = group {
        if file_key(&file)? != expected {
            return Err(CoreError::InvalidPath("临时文件已被替换，未交付".into()));
        }
    }
    file.sync_all()?;
    drop(file);
    match publish_without_replace(src, dst) {
        Ok(()) => {
            if let Some((batch, _)) = group {
                batch.published(src, dst);
                return Ok(());
            }
        }
        Err(e)
            if e.kind() == io::ErrorKind::CrossesDevices
                || (cfg!(unix)
                    && matches!(
                        e.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                    )) =>
        {
            copy_with_receipt(src, dst, expected_sha, on_create)?;
            if let Some((batch, _)) = group {
                // The fallback already synced dst before removing src.
                batch.removed_stage(src);
                return Ok(());
            }
        }
        Err(e) => return Err(e.into()),
    }
    sync_parent_dir(dst);
    sync_parent_dir(src);
    Ok(())
}

#[cfg(test)]
fn copy_verified(src: &Path, dst: &Path, expected_sha: &str) -> Result<()> {
    copy_with_receipt(src, dst, expected_sha, &|_| Ok(()))
}

pub(crate) fn resume_export(src: &Path, dst: &Path, expected_sha: &str, key: &str) -> Result<()> {
    let mut input = existing_stage(src)?;
    let mut output = existing_stage(dst)?;
    if file_key(&output)? != key {
        return Err(CoreError::InvalidPath("导出文件已被换掉".into()));
    }
    let len = input.metadata()?.len();
    let from = output.metadata()?.len();
    if from >= len {
        return Err(CoreError::InvalidState("导出文件大小异常".into()));
    }
    let mut a = vec![0; 1024 * 1024];
    let mut b = vec![0; 1024 * 1024];
    let mut left = from;
    while left > 0 {
        let n = left.min(a.len() as u64) as usize;
        input.read_exact(&mut a[..n])?;
        output.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            return Err(CoreError::TempFileCorrupted(
                "未完成的导出文件已改变，请先将它移走".into(),
            ));
        }
        left -= n as u64;
    }
    check_disk_space(dst.parent().unwrap(), len - from)?;
    if output.metadata()?.len() != from {
        return Err(CoreError::InvalidState("导出文件正在使用中".into()));
    }
    io::copy(&mut input.take(len - from), &mut output)?;
    output.sync_all()?;
    let (stored, hash) = compute_file_sha256(dst)?;
    if stored != len || hash != expected_sha || file_key(&File::open(dst)?)? != key {
        return Err(CoreError::TempFileCorrupted("导出文件校验失败".into()));
    }
    sync_parent_dir(dst);
    Ok(())
}

pub(crate) fn copy_with_receipt(
    src: &Path,
    dst: &Path,
    expected_sha: &str,
    on_create: &dyn Fn(&File) -> Result<()>,
) -> Result<()> {
    let mut input = File::open(src)?;
    let size = input.metadata()?.len();
    check_disk_space(dst.parent().unwrap(), size)?;
    let mut output = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(dst)?;
    let result = (|| {
        on_create(&output)?;
        let mut buf = vec![0u8; size.clamp(4096, 1024 * 1024) as usize];
        let mut copied = 0u64;
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            copied += n as u64;
            if copied > size {
                return Err(CoreError::SourceFileChanged(
                    "staging file grew during export".into(),
                ));
            }
            output.write_all(&buf[..n])?;
        }
        output.sync_all()?;
        let (stored, sha) = compute_file_sha256(dst)?;
        if copied != size
            || stored != size
            || sha != expected_sha
            || file_key(&File::open(dst)?)? != file_key(&output)?
        {
            return Err(CoreError::TempFileCorrupted(
                "exported file failed verification".into(),
            ));
        }
        Ok(())
    })();
    // Keep errors recoverable without touching unrelated destination files.
    result.inspect_err(|_| {
        if let (Ok(own), Ok(other)) = (
            file_key(&output),
            File::open(dst)
                .map_err(CoreError::from)
                .and_then(|f| file_key(&f)),
        ) {
            if own == other
                && fs::symlink_metadata(dst)
                    .is_ok_and(|m| m.is_file() && !crate::path_safety::is_link(&m))
            {
                let _ = fs::remove_file(dst);
            }
        }
    })?;
    drop(output);
    drop(input);
    sync_parent_dir(dst);
    fs::remove_file(src)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_publish_and_copy_never_overwrite_racing_user_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("user");
        fs::write(&src, b"payload").unwrap();
        fs::write(&dst, b"user").unwrap();
        let sha = compute_file_sha256(&src).unwrap().1;
        assert!(commit_verified_file(&src, &dst, &sha).is_err());
        assert!(copy_verified(&src, &dst, &sha).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"user");
        assert_eq!(fs::read(&src).unwrap(), b"payload");
        let dest = dir.path().join("new");
        copy_verified(&src, &dest, &sha).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"payload");
        assert!(!src.exists());
    }
}

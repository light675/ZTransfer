// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Stable source handle for an upload. The change indicator is deliberately
//! local: it is not a portable file version, nor proof of remote data.

use super::*;

#[derive(PartialEq)]
struct Stamp {
    identity: String,
    changed: i128,
}

impl Stamp {
    fn read(file: &File) -> Option<Self> {
        Some(Self {
            identity: file_key(file).ok()?,
            changed: change_time(file)?,
        })
    }
}

#[cfg(unix)]
fn change_time(file: &File) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    let time = i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
    (time > 0).then_some(time)
}

#[cfg(windows)]
fn change_time(file: &File) -> Option<i128> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    };
    let mut info = std::mem::MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: the handle remains borrowed; the buffer and size correspond to FileBasicInfo.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: success initializes the FILE_BASIC_INFO buffer.
    let time = unsafe { info.assume_init() }.ChangeTime;
    (time > 0).then_some(i128::from(time))
}

pub(crate) struct SourceFile {
    file: File,
    stamp: Option<Stamp>,
}

impl SourceFile {
    pub(crate) fn open(path: &Path, relative: &str, chunk: u32) -> Result<(FileManifest, Self)> {
        let (manifest, file) = open_manifest(path, relative, chunk)?;
        let stamp = Stamp::read(&file);
        Ok((manifest, Self { file, stamp }))
    }

    pub(crate) fn has_change_time(&self) -> bool {
        self.stamp.is_some()
    }

    pub(crate) fn read_into(&self, offset: u64, len: usize, buf: &mut Vec<u8>) -> Result<()> {
        read_reusing(&self.file, offset, len, buf)
    }

    /// Run after the last receipt, including retries, just before finalization.
    pub(crate) fn verify(self, path: &Path, manifest: &FileManifest) -> Result<()> {
        let (current, file) = open_manifest(path, &manifest.relative_path, manifest.chunk_size)?;
        if current != *manifest
            || self.stamp.as_ref().is_some_and(|original| {
                Stamp::read(&self.file).as_ref() != Some(original)
                    || Stamp::read(&file).as_ref() != Some(original)
            })
        {
            return Err(CoreError::SourceFileChanged(
                "传输期间源文件发生改变，请重新发送".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::*;

    #[test]
    fn short_tail_and_unexpected_eof_never_send_previous_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source");
        let bytes: Vec<_> = (0..9301).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let f = File::open(&path).unwrap();
        let mut buf = vec![0xff; 8192];
        let original = buf.as_ptr();
        read_reusing(&f, 0, 8192, &mut buf).unwrap();
        assert_eq!(buf, &bytes[..8192]);
        read_reusing(&f, 8192, bytes.len() - 8192, &mut buf).unwrap();
        assert_eq!(buf, &bytes[8192..]);
        assert_eq!(buf.as_ptr(), original);
        assert!(matches!(
            read_reusing(&f, 9300, 2, &mut buf),
            Err(CoreError::SourceFileChanged(_))
        ));
        assert!(buf.is_empty());
        read_reusing(&f, 17, 200, &mut buf).unwrap();
        assert_eq!(buf, &bytes[17..217]);
        assert_eq!(buf.as_ptr(), original);
        read_reusing(&f, 32, 0, &mut buf).unwrap();
        assert!(buf.is_empty());
    }
}

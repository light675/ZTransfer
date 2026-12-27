// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! An interactive profile owns its temporary pairings and resumable jobs.
//! Only one process may recover that profile. The OS releases the lease
//! even after a crash. A second launch signals the active window by
//! changing metadata on the application-owned lock, without another port.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::time::SystemTime;

pub(crate) struct Profile {
    file: File,
    observed: SystemTime,
}

impl Profile {
    pub(crate) fn acquire(home: &Path) -> io::Result<Option<Self>> {
        std::fs::create_dir_all(home)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_WRITE, FILE_FLAG_OPEN_REPARSE_POINT.
            options.share_mode(3).custom_flags(0x0020_0000);
        }
        let path = home.join(".ztransfer-window.lock");
        let file = options.open(path)?;
        let meta = file.metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        if !meta.is_file() || meta.len() != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                file,
                observed: meta.modified()?,
            })),
            Err(TryLockError::WouldBlock) => {
                file.set_modified(SystemTime::now())?;
                Ok(None)
            }
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    pub(crate) fn requested(&mut self) -> bool {
        let Ok(new) = self.file.metadata().and_then(|m| m.modified()) else {
            return false;
        };
        let changed = self.observed != new;
        self.observed = new;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    struct Root(std::path::PathBuf);
    impl Root {
        fn create(label: &str) -> Self {
            let mut name = std::env::temp_dir();
            let time = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            name.push(format!("zt-{label}-{}-{time}", std::process::id()));
            std::fs::create_dir(&name).unwrap();
            Self(name)
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join(".ztransfer-window.lock"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    #[test]
    fn second_launch_requests_focus_and_release_allows_restart() {
        let base = Root::create("lease");
        let mut active = Profile::acquire(&base.0).unwrap().unwrap();
        assert!(!active.requested());
        std::thread::sleep(Duration::from_millis(32));
        assert!(Profile::acquire(&base.0).unwrap().is_none());
        assert!(active.requested());
        assert!(!active.requested());
        drop(active);
        assert!(Profile::acquire(&base.0).unwrap().is_some());
    }
    #[test]
    fn never_truncates_different_content() {
        let base = Root::create("protected");
        let path = base.0.join(".ztransfer-window.lock");
        std::fs::write(&path, b"unrelated").unwrap();
        assert!(Profile::acquire(&base.0).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"unrelated");
    }
}

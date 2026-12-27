// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Keep per-file durability, but flush each affected directory once at the
//! group boundary. Destination directories go first. Database progress must
//! only advance once finish() has returned successfully.

use crate::error::Result;
use std::fs::File;
use std::path::Path;
#[cfg(unix)]
use std::{collections::BTreeSet, path::PathBuf, sync::Mutex};

#[derive(Default)]
struct Parents {
    #[cfg(unix)]
    dirs: Mutex<BTreeSet<PathBuf>>,
}

impl Parents {
    #[cfg(unix)]
    fn remember(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            self.dirs.lock().unwrap().insert(parent.to_owned());
        }
    }

    // MoveFileExW already uses MOVEFILE_WRITE_THROUGH.
    #[cfg(not(unix))]
    fn remember(&self, _path: &Path) {}

    fn flush(self) -> Result<()> {
        #[cfg(unix)]
        for path in self.dirs.into_inner().unwrap() {
            // Some user-granted volumes expose no directory fd or do
            // not support fsync on it. File sync remains mandatory.
            match File::open(path).and_then(|dir| dir.sync_all()) {
                Ok(()) => {}
                #[cfg(target_env = "ohos")]
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::InvalidInput
                            | std::io::ErrorKind::Unsupported
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct BundleIo {
    stage: Parents,
    destination: Parents,
}

impl BundleIo {
    pub(crate) fn reserve(&self, path: &Path) -> Result<File> {
        let file = super::open_part(path, false, true)?;
        file.sync_all()?;
        self.stage.remember(path);
        Ok(file)
    }

    pub(super) fn published(&self, src: &Path, dst: &Path) {
        self.destination.remember(dst);
        self.removed_stage(src);
    }

    pub(crate) fn removed_stage(&self, src: &Path) {
        self.stage.remember(src);
    }

    pub(crate) fn publish(
        &self,
        src: &Path,
        dst: &Path,
        sha: &str,
        key: &str,
        on_create: &dyn Fn(&File) -> Result<()>,
    ) -> Result<()> {
        super::commit::commit_part(src, dst, sha, Some((self, key)), on_create)
    }

    pub(crate) fn finish(self, workers: Result<()>) -> Result<()> {
        // All scoped workers have joined. Flush even after an injected
        // failure, and never hide the original worker error.
        let sync = self.destination.flush().and_then(|()| self.stage.flush());
        workers.and(sync)
    }
}

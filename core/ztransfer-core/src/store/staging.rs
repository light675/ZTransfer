// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Exclusive staging for both upload and pull receipts. A crash between
//! creating the file and committing its identity must not block the next
//! proposal. Files without SQLite ownership are never adopted or removed.
use super::*;
use crate::storage::{create_stage, existing_stage, file_key, staging_temp_path};

impl TransferRecord {
    pub(crate) fn stage_root(&self) -> Result<&Path> {
        validated_root(Path::new(&self.temp_path), &self.transfer_id)
    }
}

pub(super) fn validated_root<'a>(path: &'a Path, id: &str) -> Result<&'a Path> {
    crate::batch::validate_id(id)?;
    let expected = format!(".ztransfer.part.{id}");
    let root = path
        .parent()
        .filter(|dir| dir.file_name().is_some_and(|n| n == STAGING_DIR_NAME))
        .and_then(Path::parent)
        .ok_or_else(|| CoreError::InvalidPath("临时目录位置异常".into()))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let valid = name == expected
        || name
            .strip_prefix(&expected)
            .and_then(|s| s.strip_prefix('.'))
            .is_some_and(|suffix| {
                suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            });
    if !valid || path != root.join(STAGING_DIR_NAME).join(name) {
        return Err(CoreError::InvalidPath("临时文件不属于当前任务".into()));
    }
    Ok(root)
}

impl StateStore {
    pub(crate) fn begin_receive(
        &self,
        mut record: TransferRecord,
        batch: Option<&str>,
        destination: &Path,
    ) -> Result<TransferRecord> {
        let id = &record.transfer_id;
        let mut path = staging_temp_path(self.staging_root(destination), id)?;
        let file = match create_stage(&path) {
            Err(CoreError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let suffix = uuid::Uuid::new_v4().simple();
                path.set_file_name(format!(".ztransfer.part.{id}.{suffix}"));
                create_stage(&path)?
            }
            result => result?,
        };
        let key = file_key(&file)?;
        record.temp_path = path.to_string_lossy().into_owned();
        self.insert_member(&record, batch, Some(destination), Some(&key))
            .inspect_err(|_| {
                // Undo an ordinary rollback only while the allocated slot still
                // points at our own empty, unlinked file. Leave ambiguous paths.
                if let Ok(current) = existing_stage(&path) {
                    if file_key(&current).as_ref().ok() == Some(&key)
                        && current.metadata().is_ok_and(|m| m.len() == 0)
                    {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            })?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn staging_suffix_must_be_a_complete_fresh_slot_under_the_private_directory() {
        let file = |name: &str| Path::new("root").join(STAGING_DIR_NAME).join(name);
        for name in [
            ".ztransfer.part.file",
            ".ztransfer.part.file.abc",
            ".ztransfer.part.file-1",
            ".ztransfer.part.file.0123456789abcdef0123456789abcdeg",
            ".ztransfer.part.file.0123456789abcdef0123456789abcdef.1",
        ] {
            if name == ".ztransfer.part.file" {
                assert_eq!(
                    validated_root(&file(name), "file").unwrap(),
                    Path::new("root")
                );
            } else {
                assert!(validated_root(&file(name), "file").is_err());
            }
        }
        assert!(validated_root(
            &file(".ztransfer.part.file.0123456789abcdef0123456789abcdef"),
            "file"
        )
        .is_ok());
        assert!(validated_root(Path::new("root/.ztransfer.part.file"), "file").is_err());
        assert!(validated_root(&file(".ztransfer.part.file"), "../file").is_err());
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! The approved manifest binds files and bundle positions to their names,
//! sizes and source versions. A batch ID alone never authorizes a file.
use crate::compression::{
    ScannedBatch, ScannedFile, MAX_BUNDLE_FILES, MAX_BUNDLE_RAW_BYTES, SMALL_FILE_THRESHOLD_BYTES,
};
use crate::error::{CoreError, Result};
use crate::path_safety::validate_relative_path;
use crate::protocol::{ProposeBatchRequest, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub path: String,
    pub bytes: u64,
    pub modified: i64,
}

impl From<&ScannedFile> for Member {
    fn from(file: &ScannedFile) -> Self {
        Self {
            path: file.relative_path.clone(),
            bytes: file.size_bytes,
            modified: file.mtime_unix_ns,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchPlan {
    pub large: Vec<Member>,
    pub bundles: Vec<Vec<Member>>,
}

impl From<&ScannedBatch> for BatchPlan {
    fn from(scan: &ScannedBatch) -> Self {
        Self {
            large: scan.large_files.iter().map(Member::from).collect(),
            bundles: scan
                .small_file_bundles
                .iter()
                .map(|b| b.iter().map(Member::from).collect())
                .collect(),
        }
    }
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(CoreError::InvalidPath("无效传输编号".into()));
    }
    Ok(())
}

impl ProposeBatchRequest {
    pub(crate) fn validate_plan(&self) -> Result<()> {
        validate_id(&self.batch_id)?;
        if self.batch_id.len() > 100
            || self.protocol_version != PROTOCOL_VERSION
            || self.total_bytes > i64::MAX as u64
            || self.total_files > 100_000
            || self.empty_dirs.len() > 50_000
        {
            return Err(CoreError::InvalidChunkBounds("文件清单超出限制".into()));
        }
        if let Some(root) = &self.top_level_folder {
            if validate_relative_path(root)?.components().count() != 1 {
                return Err(CoreError::InvalidPath("文件夹名称不合法".into()));
            }
        }
        let validate_path = |path: &str| -> Result<()> {
            validate_relative_path(path)?;
            if path.contains('\\')
                || self
                    .top_level_folder
                    .as_ref()
                    .is_some_and(|r| path != r && !path.starts_with(&format!("{r}/")))
            {
                return Err(CoreError::InvalidPath("文件不在已确认目录内".into()));
            }
            Ok(())
        };
        // Files and empty directories are both leaves. Sorting a trailing
        // separator with each name keeps all its possible children next to
        // it, without misclassifying e.g. photos/ and photos-2026/.
        let mut leaves = Vec::new();
        for path in &self.empty_dirs {
            validate_path(path)?;
            leaves.push(format!("{}/", path.to_lowercase()));
        }
        let plan = self.plan.as_ref().ok_or_else(|| {
            CoreError::InvalidState("请更新发送端后重试，当前版本缺少文件清单".into())
        })?;
        if plan.bundles.len() as u64 != self.total_bundles {
            return Err(CoreError::InvalidChunkBounds("小文件组数不一致".into()));
        }
        for group in &plan.bundles {
            if group.is_empty()
                || group.len() > MAX_BUNDLE_FILES
                || group.iter().any(|m| m.bytes >= SMALL_FILE_THRESHOLD_BYTES)
                || group.iter().map(|m| m.bytes).sum::<u64>() > MAX_BUNDLE_RAW_BYTES
            {
                return Err(CoreError::InvalidChunkBounds("小文件组超出限制".into()));
            }
        }
        let mut count = 0u64;
        let mut bytes = 0u64;
        for m in plan.large.iter().chain(plan.bundles.iter().flatten()) {
            validate_path(&m.path)?;
            if self.top_level_folder.as_deref() == Some(&m.path) {
                return Err(CoreError::InvalidPath("文件与所选文件夹同名".into()));
            }
            leaves.push(format!("{}/", m.path.to_lowercase()));
            bytes = bytes
                .checked_add(m.bytes)
                .ok_or_else(|| CoreError::InvalidChunkBounds("文件大小溢出".into()))?;
            count += 1;
        }
        leaves.sort_unstable();
        if leaves.windows(2).any(|p| p[1].starts_with(&p[0])) {
            return Err(CoreError::InvalidPath(
                "清单中有重复或互相冲突的文件路径，请重新选择".into(),
            ));
        }
        if count != self.total_files
            || bytes != self.total_bytes
            || (count == 0 && self.empty_dirs.is_empty())
        {
            return Err(CoreError::InvalidChunkBounds(
                "文件数量或大小与清单不符".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn preview_title(&self) -> String {
        if self.total_files == 0 && !self.empty_dirs.is_empty() {
            let count = self.empty_dirs.len();
            let title = self.top_level_folder.clone().unwrap_or_else(|| {
                let more = if count > 3 { "…" } else { "" };
                format!("{}{more}", self.empty_dirs[..count.min(3)].join("、"))
            });
            return if count == 1 {
                format!("{title}（空文件夹）")
            } else {
                format!("{title}（{count} 个空文件夹）")
            };
        }
        if let Some(root) = &self.top_level_folder {
            return format!("{root}（{} 个文件）", self.total_files);
        }
        let names: Vec<_> = self
            .plan
            .iter()
            .flat_map(|p| p.large.iter().chain(p.bundles.iter().flatten()))
            .take(3)
            .map(|f| f.path.as_str())
            .collect();
        if names.is_empty() {
            return format!("{} 个文件", self.total_files);
        }
        let more = if (names.len() as u64) < self.total_files {
            "…"
        } else {
            ""
        };
        format!("{}{more}（{} 个文件）", names.join("、"), self.total_files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ConflictPolicy;

    fn directories() -> ProposeBatchRequest {
        ProposeBatchRequest {
            batch_id: "dirs".into(),
            protocol_version: PROTOCOL_VERSION,
            plan: Some(BatchPlan {
                large: Vec::new(),
                bundles: Vec::new(),
            }),
            top_level_folder: None,
            empty_dirs: vec!["照片".into(), "收据".into()],
            total_files: 0,
            total_bytes: 0,
            total_bundles: 0,
            conflict_policy: ConflictPolicy::Rename,
        }
    }

    #[test]
    fn folder_rules_empty_directories_are_visible_in_consent() {
        let mut p = directories();
        p.validate_plan().unwrap();
        assert_eq!(p.preview_title(), "照片、收据（2 个空文件夹）");
        p.empty_dirs = vec!["照片/春".into(), "照片/秋".into()];
        p.top_level_folder = Some("照片".into());
        assert_eq!(p.preview_title(), "照片（2 个空文件夹）");
        p.empty_dirs = vec!["照片".into()];
        assert_eq!(p.preview_title(), "照片（空文件夹）");
    }

    #[test]
    fn folder_rules_reject_ambiguous_paths_before_prompting() {
        let mut p = directories();
        let member = |path: &str| Member {
            path: path.to_owned(),
            bytes: 0,
            modified: 1,
        };
        p.total_files = 1;
        for label in ["照片", "收据/扫描.png"] {
            p.plan.as_mut().unwrap().large = vec![member(label)];
            assert!(p.validate_plan().is_err());
        }
        p.empty_dirs = vec!["照片/春".into()];
        p.plan.as_mut().unwrap().large = vec![member("照片/春天/影像")];
        p.validate_plan().unwrap();
        p.empty_dirs.clear();
        p.top_level_folder = Some("照片".into());
        p.plan.as_mut().unwrap().large = vec![member("照片")];
        assert!(p.validate_plan().is_err());
        p.top_level_folder = None;
        p.total_files = 2;
        for duplicate in ["FILE", "FILE/1"] {
            p.plan.as_mut().unwrap().large = vec![member("file"), member(duplicate)];
            assert!(p.validate_plan().is_err());
        }
        p.plan = None;
        assert!(p.validate_plan().is_err());
    }
}

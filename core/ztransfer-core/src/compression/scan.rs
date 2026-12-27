// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Build one deterministic relative tree. Only the transmitted names are
//! disambiguated. Source paths stay exactly as the user selected them.
use super::*;
use crate::path_safety::{is_link, numbered_name};
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::path::PathBuf;
use walkdir::WalkDir;

/// Entry discovered by scanning user-selected files and/or folders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScannedFile {
    pub source_path: PathBuf,
    pub mtime_unix_ns: i64,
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

fn name(path: &Path) -> Result<&str> {
    let result = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| CoreError::InvalidPath("请选择名称有效的文件或文件夹".into()))?;
    if result.contains(['/', '\\']) {
        return Err(CoreError::InvalidPath("文件名不能含有路径分隔符".into()));
    }
    validate_relative_path(result)?;
    Ok(result)
}

#[derive(Default)]
struct Names {
    reserved: HashSet<String>,
    used: HashMap<String, u32>,
}

impl Names {
    fn claim(&mut self, label: &str, folder: bool) -> Result<String> {
        let key = label.to_lowercase();
        let Some(mut counter) = self.used.get(&key).copied() else {
            self.used.insert(key, 1);
            return Ok(label.into());
        };
        while counter <= 10_000 {
            let next = numbered_name(label, counter, folder)?;
            counter += 1;
            let alias = next.to_lowercase();
            if !self.reserved.contains(&alias) && !self.used.contains_key(&alias) {
                self.used.insert(key, counter);
                self.used.insert(alias, 1);
                return Ok(next);
            }
        }
        Err(CoreError::InvalidPath("同名文件过多，请分批发送".into()))
    }
}

struct Folder {
    path: String,
    children: Names,
}

#[derive(Default)]
struct Scanner {
    batch: ScannedBatch,
    current_bytes: u64,
    path_bytes: usize,
}

impl Scanner {
    fn count_path(&mut self, path: &str) -> Result<()> {
        self.path_bytes = self.path_bytes.saturating_add(path.len());
        if self.path_bytes > 7 * 1024 * 1024 || self.batch.total_files > 100_000 {
            return Err(CoreError::InvalidPath("清单过大，请分成几次发送".into()));
        }
        Ok(())
    }

    fn file(
        &mut self,
        source: &Path,
        relative: String,
        meta: &Metadata,
        force_single: bool,
    ) -> Result<()> {
        let size = meta.len();
        self.batch.total_files += 1;
        self.count_path(&relative)?;
        self.batch.total_bytes = self
            .batch
            .total_bytes
            .checked_add(size)
            .ok_or_else(|| CoreError::InvalidChunkBounds("总文件大小溢出".into()))?;
        let file = ScannedFile {
            source_path: source.into(),
            relative_path: relative,
            size_bytes: size,
            mtime_unix_ns: crate::storage::modified_ns(meta),
        };
        if force_single || size >= SMALL_FILE_THRESHOLD_BYTES {
            self.batch.large_files.push(file);
            return Ok(());
        }
        let groups = &mut self.batch.small_file_bundles;
        if groups.last().is_none_or(|g| {
            g.len() >= MAX_BUNDLE_FILES || self.current_bytes + size > MAX_BUNDLE_RAW_BYTES
        }) {
            groups.push(Vec::new());
            self.current_bytes = 0;
        }
        self.current_bytes += size;
        groups.last_mut().unwrap().push(file);
        Ok(())
    }

    fn close_folders(&mut self, stack: &mut Vec<Folder>, depth: usize) -> Result<()> {
        while stack.len() > depth {
            let current = stack.pop().unwrap();
            if current.children.used.is_empty() {
                if self.batch.empty_dirs.len() >= 50_000 {
                    return Err(CoreError::InvalidPath(
                        "空文件夹过多，请分成几次发送".into(),
                    ));
                }
                self.count_path(&current.path)?;
                self.batch.empty_dirs.push(current.path);
            }
        }
        Ok(())
    }

    fn folder(&mut self, path: &Path, root: String) -> Result<()> {
        // Walk once. Deciding whether a directory is empty when leaving it
        // avoids a second enumeration and preserves directories of links.
        let mut stack = vec![Folder {
            path: root,
            children: Names::default(),
        }];
        let mut entries = WalkDir::new(path)
            .min_depth(1)
            .follow_links(false)
            .follow_root_links(false)
            .sort_by_file_name()
            .into_iter();
        while let Some(next) = entries.next() {
            let item = next.map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))?;
            self.close_folders(&mut stack, item.depth())?;
            let meta = fs::symlink_metadata(item.path())?;
            if is_link(&meta) || (!meta.is_dir() && !meta.is_file()) {
                if item.file_type().is_dir() {
                    entries.skip_current_dir();
                }
                continue;
            }
            if item.file_type().is_dir() != meta.is_dir() || stack.len() != item.depth() {
                return Err(CoreError::SourceFileChanged("目录结构发生变化".into()));
            }
            let parent = stack
                .last_mut()
                .expect("walk starts below the selected folder");
            let leaf = parent.children.claim(name(item.path())?, meta.is_dir())?;
            let rel = format!("{}/{leaf}", parent.path);
            if rel.len() > 4096 {
                return Err(CoreError::InvalidPath("文件夹层级或路径过长".into()));
            }
            if meta.is_dir() {
                stack.push(Folder {
                    path: rel,
                    children: Names::default(),
                });
            } else {
                self.file(item.path(), rel, &meta, false)?;
            }
        }
        self.close_folders(&mut stack, 0)
    }
}

/// Preserve input order and reserve names explicitly present in the
/// selection before numbering duplicates from different source folders.
pub fn scan_transfer_inputs(inputs: &[PathBuf]) -> Result<ScannedBatch> {
    if inputs.is_empty() {
        return Err(CoreError::InvalidPath("未选择文件".into()));
    }
    let mut roots = Names::default();
    for path in inputs {
        roots.reserved.insert(name(path)?.to_lowercase());
    }
    let mut scanner = Scanner::default();
    for path in inputs {
        let meta = fs::symlink_metadata(path)?;
        if is_link(&meta) || !(meta.is_file() || meta.is_dir()) {
            return Err(CoreError::InvalidPath("不能发送链接或特殊文件".into()));
        }
        let label = roots.claim(name(path)?, meta.is_dir())?;
        if meta.is_file() {
            scanner.file(path, label, &meta, inputs.len() == 1)?;
        } else {
            if inputs.len() == 1 {
                scanner.batch.top_level_folder = Some(label.clone());
            }
            scanner.folder(path, label)?;
        }
    }
    Ok(scanner.batch)
}

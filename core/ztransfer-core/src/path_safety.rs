// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use crate::protocol::ConflictPolicy;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Windows reserved device basenames (case-insensitive, with or without extension).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a sender-supplied relative path against traversal, absolute paths,
/// Windows drive/UNC prefixes, null/control chars, and reserved device names.
/// Returns a normalized relative `PathBuf`.
pub fn validate_relative_path(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() {
        return Err(CoreError::InvalidPath("empty path".into()));
    }
    if raw.len() > 4096 {
        return Err(CoreError::InvalidPath("path exceeds 4096 bytes".into()));
    }
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(CoreError::InvalidPath(
            "path contains null or control characters".into(),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(CoreError::InvalidPath("absolute path rejected".into()));
    }
    // Reject Windows drive letter prefixes like C:foo or C:\foo
    if raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':' {
        return Err(CoreError::InvalidPath(
            "drive-prefixed path rejected".into(),
        ));
    }

    // Split on both '/' and '\' to prevent cross-platform separator smuggling.
    let mut normalized = PathBuf::new();
    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CoreError::InvalidPath(format!(
                "invalid path segment '{segment}' in '{raw}'"
            )));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(CoreError::InvalidPath(format!(
                "trailing dot or space rejected in segment '{segment}'"
            )));
        }
        if segment.contains([':', '*', '?', '"', '<', '>', '|']) {
            return Err(CoreError::InvalidPath(format!(
                "forbidden filename character in segment '{segment}'"
            )));
        }
        if is_windows_reserved_name(segment) {
            return Err(CoreError::InvalidPath(format!(
                "reserved device name '{segment}' rejected"
            )));
        }
        normalized.push(segment);
    }

    // Double-check parsed components.
    if normalized.as_os_str().is_empty() {
        return Err(CoreError::InvalidPath("path resolved to empty".into()));
    }
    for comp in normalized.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(CoreError::InvalidPath(
                "non-normal path component rejected".into(),
            ));
        }
    }

    Ok(normalized)
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    let upper = stem.to_ascii_uppercase();
    WINDOWS_RESERVED_NAMES.contains(&upper.as_str())
}

/// Verify that `target_dir` exists, resolve its canonical path, check that no
/// intermediate directory along `rel_path` is a symlink escaping `target_dir`,
/// and resolve filename conflicts (including case-insensitive collisions).
pub fn resolve_safe_destination(
    target_dir: &Path,
    raw_relative_path: &str,
    policy: ConflictPolicy,
) -> Result<PathBuf> {
    let rel_path = validate_relative_path(raw_relative_path)?;
    std::fs::create_dir_all(target_dir)?;
    let canonical_root = std::fs::canonicalize(target_dir)?;

    let parent_rel = rel_path.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| CoreError::InvalidPath("missing valid UTF-8 filename".into()))?;

    // Walk and verify every intermediate directory component for symlink escape.
    let mut current = canonical_root.clone();
    for comp in parent_rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(CoreError::InvalidPath("invalid parent component".into()));
        };
        current.push(seg);
        if current.exists() {
            let meta = std::fs::symlink_metadata(&current)?;
            if meta.file_type().is_symlink() {
                return Err(CoreError::InvalidPath(format!(
                    "symlink directory escape rejected: {}",
                    current.display()
                )));
            }
            let canon = std::fs::canonicalize(&current)?;
            if !canon.starts_with(&canonical_root) {
                return Err(CoreError::InvalidPath(
                    "path escapes approved target directory".into(),
                ));
            }
        } else {
            std::fs::create_dir(&current)?;
        }
    }

    // Check existing entries in destination directory case-insensitively so
    // Windows & macOS case-folding collisions never silently overwrite.
    let existing_lower: HashSet<String> = std::fs::read_dir(&current)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let candidate_path = current.join(file_name);
    if candidate_path.exists() {
        let meta = std::fs::symlink_metadata(&candidate_path)?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::InvalidPath(
                "destination symlink rejected".into(),
            ));
        }
    }

    let collides = |name: &str| -> bool {
        existing_lower.contains(&name.to_ascii_lowercase()) || current.join(name).exists()
    };

    if !collides(file_name) {
        return Ok(candidate_path);
    }

    match policy {
        ConflictPolicy::Reject => Err(CoreError::InvalidPath(format!(
            "destination file already exists (case-insensitive match): {file_name}"
        ))),
        ConflictPolicy::Rename => {
            let (stem, ext) = split_stem_ext(file_name);
            for counter in 1u32..=10_000 {
                let candidate_name = if let Some(ext) = ext {
                    format!("{stem} ({counter}).{ext}")
                } else {
                    format!("{stem} ({counter})")
                };
                if !collides(&candidate_name) {
                    return Ok(current.join(candidate_name));
                }
            }
            Err(CoreError::InvalidPath(
                "unable to allocate non-colliding filename".into(),
            ))
        }
    }
}

fn split_stem_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(idx) = name.rfind('.') {
        if idx > 0 && idx + 1 < name.len() {
            return (&name[..idx], Some(&name[idx + 1..]));
        }
    }
    (name, None)
}

/// Resolve a conflict-safe top-level folder name inside `target_dir` so dropping a folder
/// named `Photos` when `Photos` (or `photos`) already exists produces `Photos (1)` without
/// merging or overwriting existing user folders.
pub fn resolve_safe_folder_root(
    target_dir: &Path,
    folder_name: &str,
    policy: ConflictPolicy,
) -> Result<(String, PathBuf)> {
    let rel = validate_relative_path(folder_name)?;
    if rel.components().count() != 1 {
        return Err(CoreError::InvalidPath(
            "top-level folder name must be a single path segment".into(),
        ));
    }
    std::fs::create_dir_all(target_dir)?;
    let canonical_root = std::fs::canonicalize(target_dir)?;
    let existing_lower: HashSet<String> = std::fs::read_dir(&canonical_root)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let collides = |name: &str| -> bool {
        existing_lower.contains(&name.to_ascii_lowercase()) || canonical_root.join(name).exists()
    };

    if !collides(folder_name) {
        let dir_path = canonical_root.join(folder_name);
        std::fs::create_dir_all(&dir_path)?;
        return Ok((folder_name.to_string(), dir_path));
    }

    match policy {
        ConflictPolicy::Reject => Err(CoreError::InvalidPath(format!(
            "destination folder already exists: {folder_name}"
        ))),
        ConflictPolicy::Rename => {
            for counter in 1u32..=10_000 {
                let candidate = format!("{folder_name} ({counter})");
                if !collides(&candidate) {
                    let dir_path = canonical_root.join(&candidate);
                    std::fs::create_dir_all(&dir_path)?;
                    return Ok((candidate, dir_path));
                }
            }
            Err(CoreError::InvalidPath(
                "unable to allocate non-colliding folder name".into(),
            ))
        }
    }
}

/// Safely create an empty directory strictly inside `target_dir` without symlink escapes.
pub fn create_safe_empty_dir(target_dir: &Path, raw_relative_dir: &str) -> Result<PathBuf> {
    let rel = validate_relative_path(raw_relative_dir)?;
    std::fs::create_dir_all(target_dir)?;
    let canonical_root = std::fs::canonicalize(target_dir)?;

    let mut current = canonical_root.clone();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(CoreError::InvalidPath("invalid directory component".into()));
        };
        current.push(seg);
        if current.exists() {
            let meta = std::fs::symlink_metadata(&current)?;
            if meta.file_type().is_symlink() {
                return Err(CoreError::InvalidPath(format!(
                    "symlink directory escape rejected: {}",
                    current.display()
                )));
            }
            let canon = std::fs::canonicalize(&current)?;
            if !canon.starts_with(&canonical_root) {
                return Err(CoreError::InvalidPath(
                    "directory escapes approved target root".into(),
                ));
            }
        } else {
            std::fs::create_dir(&current)?;
        }
    }
    Ok(current)
}

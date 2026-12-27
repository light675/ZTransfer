// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use crate::protocol::ConflictPolicy;
mod roots;
pub(crate) use roots::RootNames;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Reject all directory junctions and reparse points, including non-symlink ones on Windows.
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Windows reserved device basenames (case-insensitive, with or without extension).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CONIN$", "CONOUT$", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³", "CON", "PRN", "AUX",
    "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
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
    // Keep natural right-to-left text and emoji. Explicit direction
    // overrides could disguise the real extension in the consent UI.
    if raw.chars().any(|c| c.is_control() || matches!(c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )) {
        return Err(CoreError::InvalidPath(
            "名称含有控制字符或不可见的文字方向标记，请重命名后再试".into(),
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
        if segment.eq_ignore_ascii_case(crate::storage::STAGING_DIR_NAME)
            || segment.to_ascii_lowercase().starts_with(".ztransfer.part.")
            || segment.len() > 255
        {
            return Err(CoreError::InvalidPath(
                "reserved staging name or oversized path component".into(),
            ));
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
    let upper = stem.trim_end().to_ascii_uppercase();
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
    DestinationPlanner::new(target_dir)?.allocate(raw_relative_path, policy)
}

/// One directory listing per parent and bundle. The final exclusive create
/// still protects against names added by another process after this scan.
pub(crate) struct DestinationPlanner {
    root: PathBuf,
    names: HashMap<PathBuf, HashSet<String>>,
}
impl DestinationPlanner {
    /// Pin the selected root once for the batch. User-controlled children
    /// are still checked on every allocation and again before publication.
    pub(crate) fn new(target_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(target_dir)?;
        Ok(Self {
            root: std::fs::canonicalize(target_dir)?,
            names: HashMap::new(),
        })
    }

    pub(crate) fn allocate(
        &mut self,
        raw_relative_path: &str,
        policy: ConflictPolicy,
    ) -> Result<PathBuf> {
        let rel_path = validate_relative_path(raw_relative_path)?;
        let canonical_root = &self.root;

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
            let meta = match std::fs::symlink_metadata(&current) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if let Err(error) = std::fs::create_dir(&current) {
                        if error.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(error.into());
                        }
                    }
                    std::fs::symlink_metadata(&current)?
                }
                Err(e) => return Err(e.into()),
            };
            if !meta.is_dir() || is_link(&meta) {
                return Err(CoreError::InvalidPath(format!(
                    "expected a real directory: {}",
                    current.display()
                )));
            }
            // Confirm containment before descending into the next component.
            if !std::fs::canonicalize(&current)?.starts_with(canonical_root) {
                return Err(CoreError::InvalidPath(
                    "path escapes approved target directory".into(),
                ));
            }
        }

        // Check existing entries in destination directory case-insensitively so
        // Windows & macOS case-folding collisions never silently overwrite.
        let existing_lower = match self.names.entry(current.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let mut names = HashSet::new();
                for item in std::fs::read_dir(&current)? {
                    names.insert(item?.file_name().to_string_lossy().to_lowercase());
                }
                e.insert(names)
            }
        };
        let candidate_path = current.join(file_name);
        let occupied = match std::fs::symlink_metadata(&candidate_path) {
            Ok(meta) if is_link(&meta) => {
                return Err(CoreError::InvalidPath(
                    "destination symlink rejected".into(),
                ))
            }
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let folded = file_name.to_lowercase();
        if !occupied && !existing_lower.contains(&folded) {
            existing_lower.insert(folded);
            return Ok(candidate_path);
        }

        match policy {
            ConflictPolicy::Reject => Err(CoreError::InvalidPath(format!(
                "destination file already exists (case-insensitive match): {file_name}"
            ))),
            ConflictPolicy::Rename => {
                for counter in 1u32..=10_000 {
                    let candidate_name = numbered_name(file_name, counter, false)?;
                    if !existing_lower.contains(&candidate_name.to_lowercase())
                        && !current.join(&candidate_name).try_exists()?
                    {
                        existing_lower.insert(candidate_name.to_lowercase());
                        return Ok(current.join(candidate_name));
                    }
                }
                Err(CoreError::InvalidPath(
                    "unable to allocate non-colliding filename".into(),
                ))
            }
        }
    }
}

/// Verify a stored publication candidate without creating directories or
/// choosing a fresh collision suffix. Older receipts have no file ID for
/// the destination, so neither an arbitrary path nor a matching size suffices.
pub(crate) fn check_candidate(
    target: &Path,
    relative: &str,
    policy: ConflictPolicy,
    candidate: &Path,
) -> Result<()> {
    let rel = validate_relative_path(relative)?;
    let mut parent = std::fs::canonicalize(target)?;
    for component in rel.parent().unwrap_or(Path::new("")).components() {
        parent.push(component);
        let meta = std::fs::symlink_metadata(&parent)?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(CoreError::InvalidPath("接收目录已变化".into()));
        }
    }
    let bad = || CoreError::InvalidPath("交付位置与原任务不匹配".into());
    let actual_parent = candidate.parent().ok_or_else(bad)?;
    if std::fs::canonicalize(actual_parent)? != parent {
        return Err(bad());
    }
    let actual = candidate
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(bad)?;
    let original = rel.file_name().and_then(|s| s.to_str()).ok_or_else(bad)?;
    if actual != original {
        let body = if let Some(ext) = split_stem_ext(original).1 {
            actual.strip_suffix(&format!(".{ext}")).ok_or_else(bad)?
        } else {
            actual
        };
        let counter = body
            .rsplit_once(" (")
            .and_then(|(_, part)| part.split_once(')'))
            .map(|(number, _)| number)
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|v| (1..=10_000).contains(v))
            .ok_or_else(bad)?;
        if policy != ConflictPolicy::Rename || actual != numbered_name(original, counter, false)? {
            return Err(bad());
        }
    }
    let meta = std::fs::symlink_metadata(candidate)?;
    if is_link(&meta) || !meta.is_file() || std::fs::canonicalize(candidate)? != parent.join(actual)
    {
        return Err(bad());
    }
    Ok(())
}

/// Fit the collision suffix within the byte limit of the receiving volume.
/// Keep extensions and never split the UTF-8 encoding of a character.
pub(crate) fn numbered_name(name: &str, counter: u32, folder: bool) -> Result<String> {
    let (stem, ext) = if folder {
        (name, None)
    } else {
        split_stem_ext(name)
    };
    let tail = match ext {
        Some(ext) => format!(" ({counter}).{ext}"),
        None => format!(" ({counter})"),
    };
    let mut n = stem.len().min(255usize.saturating_sub(tail.len()));
    while !stem.is_char_boundary(n) {
        n -= 1;
    }
    if n == 0 {
        return Err(CoreError::InvalidPath(
            "同名文件的扩展名过长，请缩短名称".into(),
        ));
    }
    let result = format!("{}{tail}", &stem[..n]);
    validate_relative_path(&result)?;
    Ok(result)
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
        .map(|s| s.to_lowercase())
        .collect();

    let collides = |name: &str| -> bool {
        existing_lower.contains(&name.to_lowercase()) || canonical_root.join(name).exists()
    };

    if !collides(folder_name) {
        let dir_path = canonical_root.join(folder_name);
        std::fs::create_dir(&dir_path)?;
        return Ok((folder_name.to_string(), dir_path));
    }

    match policy {
        ConflictPolicy::Reject => Err(CoreError::InvalidPath(format!(
            "destination folder already exists: {folder_name}"
        ))),
        ConflictPolicy::Rename => {
            for counter in 1u32..=10_000 {
                let candidate = numbered_name(folder_name, counter, true)?;
                if !collides(&candidate) {
                    let dir_path = canonical_root.join(&candidate);
                    std::fs::create_dir(&dir_path)?;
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
            if !meta.is_dir() || is_link(&meta) {
                return Err(CoreError::InvalidPath(format!(
                    "expected a real directory: {}",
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

#[cfg(test)]
mod name_tests {
    use super::*;
    #[test]
    fn folder_rules_long_names_are_valid_on_recovery() {
        let t = tempfile::TempDir::new().unwrap();
        let photo = format!("{}图.png", "照".repeat(82));
        assert_eq!(photo.len(), 253);
        let next = numbered_name(&photo, 632, false).unwrap();
        assert!(next.ends_with(" (632).png") && next.len() <= 255);
        let path = t.path().join(&next);
        std::fs::write(&path, [42]).unwrap();
        check_candidate(t.path(), &photo, ConflictPolicy::Rename, &path).unwrap();
        assert!(check_candidate(t.path(), &photo, ConflictPolicy::Reject, &path).is_err());
        let forged = t.path().join("照 (632).png");
        std::fs::write(&forged, [42]).unwrap();
        assert!(check_candidate(t.path(), &photo, ConflictPolicy::Rename, &forged).is_err());
        let folder = numbered_name(&"影".repeat(85), 123, true).unwrap();
        assert!(folder.ends_with(" (123)") && folder.len() <= 255);
    }

    #[test]
    fn folder_rules_preserve_normal_unicode_and_filter_misleading_names() {
        for path in [
            "CONIN$.txt",
            "conout$",
            "设备/com¹",
            "lpt².doc",
            "Com³.log",
            "photo\u{202e}gpj.exe",
            "财务\u{2067}.pdf",
            "test\u{85}doc",
        ] {
            assert!(validate_relative_path(path).is_err(), "{path:?}");
        }
        for path in [
            "三月/文件📄.jpg",
            "Céleste/عربي",
            "ניסיון.txt",
            "color👨‍👩‍👦.png",
            "LPT12.log",
        ] {
            assert!(validate_relative_path(path).is_ok());
        }
    }
}

#[cfg(test)]
mod planning_tests {
    use super::*;
    #[test]
    fn reused_planner_still_checks_changed_parents_and_late_collisions() {
        let d = tempfile::tempdir().unwrap();
        let mut planner = DestinationPlanner::new(d.path()).unwrap();
        let first = planner.allocate("dir/x", ConflictPolicy::Rename).unwrap();
        let second = planner.allocate("dir/X", ConflictPolicy::Rename).unwrap();
        assert_ne!(
            first.file_name().unwrap().to_string_lossy().to_lowercase(),
            second.file_name().unwrap().to_string_lossy().to_lowercase()
        );
        let sub = d.path().join("dir");
        std::fs::write(sub.join("late"), b"existing").unwrap();
        assert!(planner
            .allocate("dir/late", ConflictPolicy::Reject)
            .is_err());
        std::fs::rename(&sub, d.path().join("old")).unwrap();
        std::fs::write(&sub, b"replaced").unwrap();
        assert!(planner
            .allocate("dir/next", ConflictPolicy::Rename)
            .is_err());
        assert_eq!(std::fs::read(sub).unwrap(), b"replaced");
    }
}

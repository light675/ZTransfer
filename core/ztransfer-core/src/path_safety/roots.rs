// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Multiple selected directories need independent names in the destination.
//! Reserve each root once after consent. Store any local renaming so resume
//! cannot allocate another directory or mix with pre-existing files.
use super::*;
use crate::protocol::ProposeBatchRequest;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

#[derive(Default)]
pub(crate) struct RootNames(pub BTreeMap<String, String>);
impl RootNames {
    pub(crate) fn allocate(dir: &Path, plan: &ProposeBatchRequest) -> Result<Self> {
        // Single-folder transfers already negotiate their top-level name.
        if plan.top_level_folder.is_some() {
            return Ok(Self::default());
        }
        let mut roots = BTreeSet::new();
        let mut reserved = HashSet::new();
        for empty in &plan.empty_dirs {
            roots.insert(empty.split('/').next().unwrap_or_default());
        }
        if let Some(files) = &plan.plan {
            for entry in files.large.iter().chain(files.bundles.iter().flatten()) {
                if let Some((name, _)) = entry.path.split_once('/') {
                    roots.insert(name);
                } else {
                    reserved.insert(entry.path.to_lowercase());
                }
            }
        }
        if roots.is_empty() {
            return Ok(Self::default());
        }
        let root = fs::canonicalize(dir)?;
        let mut used = HashSet::new();
        for entry in fs::read_dir(&root)? {
            used.insert(entry?.file_name().to_string_lossy().to_lowercase());
        }
        // Reserve even those originals that have not yet been processed.
        // Renaming "A" should not take a selected "A (1)" away from it.
        let originals: HashSet<_> = roots.iter().map(|s| s.to_lowercase()).collect();
        let mut aliases = BTreeMap::new();
        for name in roots {
            if validate_relative_path(name)?.components().count() != 1 {
                return Err(CoreError::InvalidPath("接收文件夹名称不合法".into()));
            }
            let key = name.to_lowercase();
            let target = if !used.contains(&key)
                && !reserved.contains(&key)
                && !root.join(name).try_exists()?
            {
                name.to_owned()
            } else {
                if plan.conflict_policy == ConflictPolicy::Reject {
                    return Err(CoreError::InvalidPath("接收目录中已有同名项目".into()));
                }
                let mut found = None;
                for i in 1..=10_000 {
                    let next = numbered_name(name, i, true)?;
                    let alias = next.to_lowercase();
                    if !used.contains(&alias)
                        && !reserved.contains(&alias)
                        && !originals.contains(&alias)
                        && !root.join(&next).try_exists()?
                    {
                        found = Some(next);
                        break;
                    }
                }
                found.ok_or_else(|| CoreError::InvalidPath("同名文件夹过多".into()))?
            };
            used.insert(target.to_lowercase());
            aliases.insert(name.to_owned(), target);
        }
        // Use exclusive mkdir. A competing app creating a name between
        // allocation and creation must never cause a merge.
        for name in aliases.values() {
            fs::create_dir(root.join(name))?;
        }
        aliases.retain(|before, after| before != after);
        Ok(Self(aliases))
    }

    pub(crate) fn translate(&self, path: &str, directory: bool) -> String {
        let Some((root, rest)) = path.split_once('/') else {
            if directory {
                return self.0.get(path).cloned().unwrap_or_else(|| path.into());
            }
            return path.to_owned();
        };
        self.0
            .get(root)
            .map(|name| format!("{name}/{rest}"))
            .unwrap_or_else(|| path.into())
    }
}

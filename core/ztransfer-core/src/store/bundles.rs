// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Journal a bounded group of output names and file IDs in one transaction.
//! Replays use those exact names. A partially published bundle does not
//! allocate duplicate user files after restart or a lost HTTP response.
mod workers;
use super::*;
use crate::compression::BundleFileEntry;
use crate::fault::{FaultInjector, FaultPoint};
use crate::path_safety::{is_link, DestinationPlanner};
use crate::server::rewrite_batch_rel_path;
use crate::storage::{self, compute_file_sha256, file_key};
use std::fs::{self, File};

struct Export {
    dest: PathBuf,
    stage: PathBuf,
    stage_key: String,
    output_key: String,
    sha: String,
}

impl StateStore {
    fn exports(&self, id: &str, group: u64) -> Result<Vec<Export>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT m.candidate,m.sha256,e.stage,e.stage_key,e.output_key
            FROM batch_members m JOIN bundle_exports e USING(batch_id,group_id,position)
            WHERE m.batch_id=?1 AND m.group_id=?2 ORDER BY m.position",
        )?;
        let rows = stmt.query_map(params![id, group as i64], |r| {
            Ok(Export {
                dest: PathBuf::from(r.get::<_, String>(0)?),
                sha: r.get(1)?,
                stage: PathBuf::from(r.get::<_, String>(2)?),
                stage_key: r.get(3)?,
                output_key: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
    fn plan_exports(
        &self,
        batch: &BatchRecord,
        group: u64,
        files: &[BundleFileEntry<&[u8]>],
        root: &Path,
        policy: ConflictPolicy,
    ) -> Result<Vec<Export>> {
        let mut planner = DestinationPlanner::new(root)?;
        let staging = storage::StageDirectory::new(self.staging_root(root))?;
        let mut rows: Vec<Export> = Vec::with_capacity(files.len());
        let id = &batch.batch_id;
        let aliases = self.root_names(id)?;
        let result = (|| -> Result<()> {
            for entry in files {
                let mapped = rewrite_batch_rel_path(
                    &entry.relative_path,
                    batch.original_root_folder.as_deref(),
                    batch.resolved_root_folder.as_deref(),
                );
                let local = aliases.translate(&mapped, false);
                let dest = planner.allocate(&local, policy)?;
                let stage = staging.fresh();
                rows.push(Export {
                    dest,
                    stage,
                    stage_key: String::new(),
                    output_key: String::new(),
                    sha: entry.sha256.clone(),
                });
            }
            // Name allocation stays deterministic and single-threaded.
            // Create each exclusive stage and flush it before journaling.
            let reservations = storage::BundleIo::default();
            let result = workers::visit(&mut rows, |_, row| {
                let part = reservations.reserve(&row.stage)?;
                row.stage_key = file_key(&part)?;
                row.output_key.clone_from(&row.stage_key);
                Ok(())
            });
            reservations.finish(result)?;
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            {
                let mut name=tx.prepare("UPDATE batch_members SET candidate=?1,sha256=?2 WHERE batch_id=?3 AND group_id=?4 AND position=?5")?;
                let mut stage=tx.prepare("INSERT INTO bundle_exports(batch_id,group_id,position,stage,stage_key,output_key) VALUES(?1,?2,?3,?4,?5,?6)")?;
                for (index, e) in rows.iter().enumerate() {
                    name.execute(params![
                        e.dest.to_string_lossy(),
                        e.sha,
                        id,
                        group as i64,
                        index as i64
                    ])?;
                    stage.execute(params![
                        id,
                        group as i64,
                        index as i64,
                        e.stage.to_string_lossy(),
                        e.stage_key,
                        e.output_key
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })();
        if let Err(error) = result {
            for row in &rows {
                if !row.stage_key.is_empty()
                    && storage::existing_stage(&row.stage)
                        .and_then(|file| file_key(&file))
                        .ok()
                        .as_ref()
                        == Some(&row.stage_key)
                {
                    let _ = fs::remove_file(&row.stage);
                }
            }
            return Err(error);
        }
        Ok(rows)
    }
    pub(crate) fn publish_bundle(
        &self,
        batch: &BatchRecord,
        group: u64,
        files: &[BundleFileEntry<&[u8]>],
        fi: &FaultInjector,
        wrote: &(dyn Fn() + Sync),
    ) -> Result<()> {
        let id = &batch.batch_id;
        let members = self.bundle_members(id, group)?;
        if members.len() != files.len()
            || members
                .iter()
                .zip(files)
                .any(|((rel, size), f)| *rel != f.relative_path || *size != f.bytes.len() as u64)
        {
            return Err(CoreError::InvalidState("小文件与已确认的清单不符".into()));
        }
        let (dir, policy) = self.batch_destination(id)?;
        let canonical = fs::canonicalize(&dir)?;
        let mut rows = self.exports(id, group)?;
        let fresh = rows.is_empty();
        if fresh {
            self.check_receive_space(
                &dir,
                files.iter().map(|f| f.bytes.len() as u64).sum(),
                files
                    .iter()
                    .map(|f| f.bytes.len() as u64)
                    .max()
                    .unwrap_or(0),
            )?;
            rows = self.plan_exports(batch, group, files, &dir, policy)?;
        }
        if rows.len() != files.len() || rows.iter().zip(files).any(|(row, f)| row.sha != f.sha256) {
            return Err(CoreError::SourceFileChanged(
                "中断后小文件内容已改变，请重新选择".into(),
            ));
        }
        let publication = storage::BundleIo::default();
        let result = workers::visit(&mut rows, |idx, row| {
            let entry = &files[idx];
            let parent = row
                .dest
                .parent()
                .ok_or_else(|| CoreError::InvalidPath("缺少接收目录".into()))?;
            if !fs::canonicalize(parent)?.starts_with(&canonical)
                || !(row.stage.parent() == Some(dir.join(STAGING_DIR_NAME).as_path())
                    || row.stage.parent()
                        == Some(self.staging_root(&dir).join(STAGING_DIR_NAME).as_path()))
            {
                return Err(CoreError::InvalidPath("文件夹目标位置已改变".into()));
            }
            if row.dest.try_exists()? {
                let meta = fs::symlink_metadata(&row.dest)?;
                if !meta.is_file()
                    || is_link(&meta)
                    || file_key(&File::open(&row.dest)?)? != row.output_key
                {
                    return Err(CoreError::InvalidPath(
                        "交付期间出现同名文件，请先移走该文件".into(),
                    ));
                }
                if meta.len() < entry.bytes.len() as u64 && row.stage.try_exists()? {
                    let part = storage::existing_stage(&row.stage)?;
                    if file_key(&part)? != row.stage_key {
                        return Err(CoreError::InvalidPath("临时文件已替换".into()));
                    }
                    storage::resume_export(&row.stage, &row.dest, &entry.sha256, &row.output_key)?;
                } else if meta.len() != entry.bytes.len() as u64
                    || compute_file_sha256(&row.dest)?.1 != entry.sha256
                {
                    return Err(CoreError::TempFileCorrupted(
                        "已接收的文件发生变化，无法安全继续".into(),
                    ));
                }
                if row.stage.try_exists()?
                    && !is_link(&fs::symlink_metadata(&row.stage)?)
                    && file_key(&File::open(&row.stage)?)? == row.stage_key
                {
                    fs::remove_file(&row.stage)?;
                    publication.removed_stage(&row.stage);
                }
                wrote();
                return Ok(());
            }
            let part = storage::existing_stage(&row.stage)?;
            if file_key(&part)? != row.stage_key {
                return Err(CoreError::InvalidPath("临时文件已替换，未写入".into()));
            }
            storage::write_all_at(&part, 0, entry.bytes)?;
            // A new exclusive reservation already has length zero. Trim an
            // interrupted larger write, and detect unexpected extra bytes.
            if !fresh && part.metadata()?.len() > entry.bytes.len() as u64 {
                part.set_len(entry.bytes.len() as u64)?;
            }
            if part.metadata()?.len() != entry.bytes.len() as u64 {
                return Err(CoreError::TempFileCorrupted(
                    "临时文件大小已改变，未交付".into(),
                ));
            }
            // commit_part flushes the verified stage exactly once before
            // publishing. Recheck file identity after closing this handle.
            drop(part);
            publication.publish(
                &row.stage,
                &row.dest,
                &entry.sha256,
                &row.stage_key,
                &|output| {
                    let key = file_key(output)?;
                    self.conn.lock().unwrap().execute("UPDATE bundle_exports SET output_key=?1 WHERE batch_id=?2 AND group_id=?3 AND position=?4",
                    params![key,id,group as i64,idx as i64])?;
                    Ok(())
                },
            )?;
            wrote();
            fi.trigger(
                FaultPoint::AfterFileCommitBeforeFinalizeDb,
                Some(idx as u64),
            )
        });
        publication.finish(result)
    }
}

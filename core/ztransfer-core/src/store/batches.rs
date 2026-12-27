// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::path_safety::RootNames;
use crate::protocol::{ProposeBatchRequest, ProposeTransferRequest};
use crate::server::rewrite_batch_rel_path;
use crate::storage::sha256_bytes;

impl StateStore {
    pub(crate) fn create_batch(
        &self,
        batch: &BatchRecord,
        req: &ProposeBatchRequest,
        dest: &Path,
        aliases: &RootNames,
    ) -> Result<()> {
        let digest = sha256_bytes(&serde_json::to_vec(req)?);
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO batches (
                batch_id, peer_fingerprint, original_root_folder, resolved_root_folder,
                total_files, total_bytes, total_bundles, status, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                batch.batch_id,
                batch.peer_fingerprint,
                batch.original_root_folder,
                batch.resolved_root_folder,
                batch.total_files as i64,
                batch.total_bytes as i64,
                batch.total_bundles as i64,
                batch.status.as_str(),
                now,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO batch_plans VALUES(?1,?2,?3,?4)",
            params![
                batch.batch_id,
                dest.to_string_lossy(),
                digest,
                serde_json::to_string(&req.conflict_policy)?
            ],
        )?;
        if !aliases.0.is_empty() {
            let mut insert =
                tx.prepare("INSERT INTO batch_roots(batch_id,original,resolved) VALUES(?1,?2,?3)")?;
            for (name, target) in &aliases.0 {
                insert.execute(params![batch.batch_id, name, target])?;
            }
        }
        if let Some(plan) = &req.plan {
            let mut insert=tx.prepare("INSERT INTO batch_members(batch_id,group_id,position,relative_path,size_bytes,modified) VALUES(?1,?2,?3,?4,?5,?6)")?;
            for (i, group) in std::iter::once(&plan.large)
                .chain(plan.bundles.iter())
                .enumerate()
            {
                for (j, m) in group.iter().enumerate() {
                    insert.execute(params![
                        batch.batch_id,
                        i as i64 - 1,
                        j as i64,
                        m.path,
                        m.bytes as i64,
                        m.modified
                    ])?;
                }
            }
        }
        tx.execute(
            "INSERT INTO batch_stats(batch_id) VALUES(?1)",
            [&batch.batch_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_batch(&self, batch_id: &str) -> Result<Option<BatchRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            "SELECT batch_id, peer_fingerprint, original_root_folder, resolved_root_folder,
                    total_files, total_bytes, total_bundles, status
             FROM batches WHERE batch_id = ?1",
            params![batch_id],
            |r| {
                let st_s: String = r.get(7)?;
                Ok(BatchRecord {
                    batch_id: r.get(0)?,
                    peer_fingerprint: r.get(1)?,
                    original_root_folder: r.get(2)?,
                    resolved_root_folder: r.get(3)?,
                    total_files: r.get::<_, i64>(4)? as u64,
                    total_bytes: r.get::<_, i64>(5)? as u64,
                    total_bundles: r.get::<_, i64>(6)? as u64,
                    status: TransferStatus::parse(&st_s).unwrap_or(TransferStatus::InProgress),
                })
            },
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub(crate) fn verify_batch_resume(&self, req: &ProposeBatchRequest) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let digest: Option<String> = conn
            .query_row(
                "SELECT proposal_digest FROM batch_plans WHERE batch_id=?1",
                [&req.batch_id],
                |r| r.get(0),
            )
            .optional()?;
        drop(conn);
        if digest.as_deref() != Some(&sha256_bytes(&serde_json::to_vec(req)?)) {
            return Err(CoreError::SourceFileChanged(
                "文件清单已改变，请重新发送".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn batch_destination(&self, id: &str) -> Result<(PathBuf, ConflictPolicy)> {
        let conn = self.conn.lock().unwrap();
        let (dir, policy): (String, String) = conn.query_row(
            "SELECT destination,conflict_policy FROM batch_plans WHERE batch_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((PathBuf::from(dir), serde_json::from_str(&policy)?))
    }

    pub(crate) fn root_names(&self, id: &str) -> Result<RootNames> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT original,resolved FROM batch_roots WHERE batch_id=?1")?;
        let rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(RootNames(rows.collect::<rusqlite::Result<_>>()?))
    }

    pub(crate) fn approved_member(
        &self,
        bid: &str,
        peer: &str,
        req: &ProposeTransferRequest,
    ) -> Result<(PathBuf, String)> {
        let denied = || CoreError::AuthInvalidOrExpired("文件不属于已确认的批次".into());
        let batch = self.get_batch(bid)?.ok_or_else(denied)?;
        if batch.peer_fingerprint != peer
            || !matches!(
                batch.status,
                TransferStatus::InProgress | TransferStatus::Completed
            )
        {
            return Err(denied());
        }
        let index = req
            .transfer_id
            .strip_prefix(&format!("{bid}-f"))
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(denied)?;
        if index as u64 >= batch.total_files || req.transfer_id != format!("{bid}-f{index}") {
            return Err(denied());
        }
        let (dest, policy) = self.batch_destination(bid)?;
        let conn = self.conn.lock().unwrap();
        let (rel,size,modified):(String,i64,i64)=conn.query_row(
            "SELECT relative_path,size_bytes,modified FROM batch_members WHERE batch_id=?1 AND group_id=-1 AND position=?2",
            params![bid,index as i64], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or_else(denied)?;
        let mapped = rewrite_batch_rel_path(
            &rel,
            batch.original_root_folder.as_deref(),
            batch.resolved_root_folder.as_deref(),
        );
        if mapped != req.manifest.relative_path || policy != req.conflict_policy {
            return Err(denied());
        }
        if size as u64 != req.manifest.size_bytes || modified != req.manifest.mtime_unix_ns {
            return Err(CoreError::SourceFileChanged(rel));
        }
        // Compare the original wire path first. Local naming never grants
        // permission to submit a different member of the approved plan.
        let path = if let Some((root, rest)) = mapped.split_once('/') {
            let replacement: Option<String> = conn
                .query_row(
                    "SELECT resolved FROM batch_roots WHERE batch_id=?1 AND original=?2",
                    params![bid, root],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(name) = replacement {
                format!("{name}/{rest}")
            } else {
                mapped
            }
        } else {
            mapped
        };
        crate::path_safety::validate_relative_path(&path)?;
        Ok((dest, path))
    }

    pub(crate) fn bundle_members(&self, bid: &str, index: u64) -> Result<Vec<(String, u64)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt=conn.prepare("SELECT relative_path,size_bytes FROM batch_members WHERE batch_id=?1 AND group_id=?2 ORDER BY position")?;
        let rows = stmt.query_map(params![bid, index as i64], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub(crate) fn child_parent(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT batch_id FROM batch_children WHERE transfer_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(super) fn advance_batch(
        conn: &Connection,
        id: &str,
        files: i64,
        small_bytes: i64,
    ) -> Result<()> {
        // A different worker can finish after a sibling has failed. Its
        // durable bytes count, but only a new proposal can resume the job.
        conn.execute(
            "UPDATE batch_stats SET files_done=files_done+?1, bytes_small=bytes_small+?2
             WHERE batch_id=?3",
            params![files, small_bytes, id],
        )?;
        conn.execute(
            "UPDATE batches SET updated_at=?1, status=CASE
             WHEN total_files=(SELECT files_done FROM batch_stats WHERE batch_id=?2)
             THEN 'completed' ELSE status END WHERE batch_id=?2 AND status!='rejected'",
            params![now_unix_secs(), id],
        )?;
        Ok(())
    }
    // The protocol has a generic interrupted/paused state. Keep the cause
    // locally for the receiver until the peer makes a new proposal.
    pub(crate) fn receive_error_status(error: &CoreError) -> TransferStatus {
        match error {
            other if other.disk_full() => TransferStatus::PausedInsufficientStorage,
            CoreError::TempFileCorrupted(_) => TransferStatus::CorruptedTemp,
            CoreError::SourceFileChanged(_) => TransferStatus::SourceChanged,
            _ => TransferStatus::PausedCancelled,
        }
    }

    pub(crate) fn interrupt_batch(&self, id: &str, error: &CoreError) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        Self::note_batch_problem(
            &tx,
            id,
            Self::receive_error_status(error),
            Some(&error.to_string()),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn note_batch_problem(
        tx: &Connection,
        id: &str,
        status: TransferStatus,
        message: Option<&str>,
    ) -> Result<()> {
        let changed = tx.execute(
            "UPDATE batches SET updated_at=?1,status=?2 WHERE batch_id=?3 AND status IN ('proposed','in_progress')",
            params![now_unix_secs(), status.as_str(), id],
        )?;
        if changed == 1 {
            tx.execute(
                "UPDATE batch_stats SET last_error=?1 WHERE batch_id=?2",
                params![message, id],
            )?;
        }
        Ok(())
    }

    pub(crate) fn pause_batch(
        &self,
        id: &str,
        peer: &str,
        source_changed: bool,
    ) -> Result<TransferStatus> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM batches WHERE batch_id=?1 AND peer_fingerprint=?2",
                params![id, peer],
                |r| r.get(0),
            )
            .optional()?;
        let status =
            TransferStatus::parse(&status.ok_or_else(|| CoreError::TransferNotFound(id.into()))?)?;
        if !matches!(
            status,
            TransferStatus::InProgress | TransferStatus::Proposed
        ) {
            return Ok(status);
        }
        let (status, message) = if source_changed {
            (
                TransferStatus::SourceChanged,
                Some("源文件已改变，请让发送方重新发送"),
            )
        } else {
            (TransferStatus::PausedCancelled, None)
        };
        Self::note_batch_problem(&tx, id, status, message)?;
        tx.commit()?;
        Ok(status)
    }

    pub(crate) fn mark_batch_ready(&self, id: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("INSERT OR IGNORE INTO batch_stats(batch_id,files_done,bytes_small) SELECT ?1,
            COALESCE(SUM(file_count),0),COALESCE(SUM(raw_bytes),0) FROM committed_bundles WHERE batch_id=?1",[id])?;
        tx.execute(
            "UPDATE batches SET status='in_progress' WHERE batch_id=?1 AND status NOT IN ('completed','rejected')",
            [id],
        )?;
        tx.execute(
            "UPDATE batch_stats SET last_error=NULL WHERE batch_id=?1",
            [id],
        )?;
        Self::advance_batch(&tx, id, 0, 0)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn committed_bundle_hashes(&self, id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT raw_sha256 FROM committed_bundles WHERE batch_id=?1 ORDER BY bundle_index ASC",
        )?;
        let rows = stmt.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn write_failure_remains_visible_when_a_sibling_finishes() {
        let db = StateStore::open(Path::new(":memory:")).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch("INSERT INTO batches (batch_id,peer_fingerprint,total_files,total_bytes,total_bundles,status,created_at,updated_at)
            VALUES ('test','peer',3,300,2,'in_progress',1,1);
            INSERT INTO batch_stats(batch_id) VALUES ('test');").unwrap();
        StateStore::note_batch_problem(
            &conn,
            "test",
            TransferStatus::PausedInsufficientStorage,
            Some("space"),
        )
        .unwrap();
        StateStore::advance_batch(&conn, "test", 1, 100).unwrap();
        let read = |db: &Connection| {
            db.query_row("SELECT status,files_done,bytes_small,last_error FROM batches JOIN batch_stats USING (batch_id) WHERE batch_id='test'",[],|r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,Option<String>>(3)?))).unwrap()
        };
        assert_eq!(
            read(&conn),
            (
                "paused_insufficient_storage".into(),
                1,
                100,
                Some("space".into())
            )
        );
        drop(conn);
        db.mark_batch_ready("test").unwrap();
        let conn = db.conn.lock().unwrap();
        assert_eq!(read(&conn), ("in_progress".into(), 1, 100, None));
        StateStore::advance_batch(&conn, "test", 2, 100).unwrap();
        assert_eq!(read(&conn), ("completed".into(), 3, 200, None));
    }
}

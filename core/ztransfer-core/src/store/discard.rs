// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Local, explicit removal of undelivered parts. A cancelled receipt is a
//! tombstone: replaying an old proposal must not recreate an approved job.
//! Never remove a published path, even when its name looks like a part.

use super::*;

use crate::storage;
use std::fs;

fn changed() -> CoreError {
    CoreError::InvalidState("接收任务已经变化，请刷新后重试".into())
}

fn unverified() -> CoreError {
    CoreError::InvalidPath("临时文件或位置已改变，未清理无法核实的文件".into())
}

pub(crate) struct DiscardRequest {
    pub id: String,
    pub folder: bool,
    pub status: String,
    pub updated: i64,
    pub committed: u64,
}

struct Part {
    path: PathBuf,
    key: Option<String>,
}

impl Part {
    fn present(&self) -> Result<bool> {
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let file = storage::existing_stage(&self.path)?;
        if self.key.as_deref() != Some(&storage::file_key(&file)?) {
            return Err(unverified());
        }
        Ok(true)
    }
    fn unlink(&self) -> Result<()> {
        if self.present()? {
            fs::remove_file(&self.path)?;
            storage::sync_parent_dir(&self.path);
        }
        Ok(())
    }
}

impl StateStore {
    pub(crate) fn unfinished_members(&self, id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT t.transfer_id FROM batch_children c
             JOIN transfers t USING(transfer_id)
             WHERE c.batch_id=?1 AND t.status!='completed' ORDER BY t.transfer_id",
        )?;
        let rows = stmt.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn member_part(&self, id: &str, parent: Option<&str>) -> Result<Part> {
        crate::batch::validate_id(id)?;
        let file = self.get_transfer(id)?.ok_or_else(changed)?;
        if file.direction != TransferDirection::Upload
            || file.status == TransferStatus::Completed
            || self.child_parent(id)?.as_deref() != parent
        {
            return Err(changed());
        }
        self.destination(&file)?;
        let expected = PathBuf::from(&file.temp_path);
        let conn = self.conn.lock().unwrap();
        let key: Option<String> = conn.query_row(
            "SELECT p.file_key FROM owned_temp_files o JOIN part_identities p USING(transfer_id)
             WHERE o.transfer_id=?1 AND o.temp_path=?2",
            params![id,file.temp_path], |r| r.get(0),
        ).optional()?;
        Ok(Part {
            path: expected,
            key,
        })
    }

    fn pending_exports(&self, id: &str) -> Result<Vec<Part>> {
        let (dest, _) = self.batch_destination(id)?;
        let root = self.staging_root(&dest).join(STAGING_DIR_NAME);
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT stage,stage_key FROM bundle_exports WHERE batch_id=?1")?;
        let rows = stmt.query_map([id], |r| {
            Ok(Part {
                path: PathBuf::from(r.get::<_, String>(0)?),
                key: r.get(1)?,
            })
        })?;
        let mut parts = Vec::new();
        for row in rows {
            let part = row?;
            let leaf = part
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix(".ztransfer.part."))
                .ok_or_else(unverified)?;
            if part.path.parent() != Some(root.as_path())
                || leaf.len() != 32
                || !leaf.bytes().all(|v| v.is_ascii_hexdigit())
            {
                return Err(unverified());
            }
            parts.push(part);
        }
        Ok(parts)
    }

    pub(crate) fn discard_receipt(&self, view: &DiscardRequest, members: &[String]) -> Result<()> {
        let id = view.id.as_str();
        let folder = view.folder;
        let kind = if folder { "batch" } else { "receive" };
        let row = self
            .incoming_receipts()?
            .into_iter()
            .find(|r| r.id == id && r.is_folder == folder)
            .ok_or_else(changed)?;
        // A new PUT/finalize can race the confirmation dialog. Recheck
        // after acquiring the batch guard and all unfinished child guards.
        let expected = if view.status == "waiting_data" {
            "in_progress"
        } else {
            view.status.as_str()
        };
        if !row.upload
            || row.status != expected
            || row.updated != view.updated
            || row.committed != view.committed
            || !matches!(
                view.status.as_str(),
                "waiting_data"
                    | "cleanup_pending"
                    | "save_failed"
                    | "paused_cancelled"
                    | "paused_insufficient_storage"
                    | "corrupted_temp"
                    | "source_changed"
            )
        {
            return Err(changed());
        }
        let mut parts = if folder {
            self.pending_exports(id)?
        } else {
            Vec::new()
        };
        let single = [id.to_owned()];
        let files = if folder { members } else { &single };
        for file in files {
            parts.push(self.member_part(file, folder.then_some(id))?);
        }
        // Validate the complete set first. No unlink until the intention
        // to refuse future writes has also committed durably.
        for part in &parts {
            part.present()?;
        }
        let now = now_unix_secs();
        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT OR IGNORE INTO receive_discards(kind,item_id,done) VALUES(?1,?2,0)",
                params![kind, id],
            )?;
            if folder {
                tx.execute(
                    "UPDATE batches SET status='rejected',updated_at=?1
                    WHERE batch_id=?2 AND status!='completed'",
                    params![now, id],
                )?;
            }
            for file in files {
                let n = tx.execute(
                    "UPDATE transfers SET status='rejected',last_error=NULL,updated_at=?1
                  WHERE transfer_id=?2 AND status!='completed' AND direction='upload'",
                    params![now, file],
                )?;
                if n != 1 {
                    return Err(changed());
                }
            }
            tx.commit()?;
        }

        // If interrupted here, the UI keeps a retryable cleanup action.
        // Missing paths are idempotent; changed file IDs stop the retry.
        for part in &parts {
            part.unlink()?;
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for file in files {
            tx.execute("DELETE FROM received_chunks WHERE transfer_id=?1", [file])?;
            tx.execute("DELETE FROM owned_temp_files WHERE transfer_id=?1", [file])?;
            tx.execute("DELETE FROM part_identities WHERE transfer_id=?1", [file])?;
            tx.execute(
                "UPDATE transfers SET committed_bytes=0 WHERE transfer_id=?1",
                [file],
            )?;
        }
        if folder {
            tx.execute("DELETE FROM bundle_exports WHERE batch_id=?1", [id])?;
        }
        tx.execute(
            "UPDATE receive_discards SET done=1 WHERE kind=?1 AND item_id=?2",
            params![kind, id],
        )?;
        tx.commit()?;
        Ok(())
    }
}

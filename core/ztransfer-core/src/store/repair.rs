// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Reconcile durable bytes with their SQLite receipts under the transfer
//! lock. Never consider an unacknowledged region committed after a crash.
use super::*;
use crate::fault::{FaultInjector, FaultPoint};
use crate::storage::{self, existing_stage, file_key, sha256_bytes};
use std::fs::{self, File};

impl StateStore {
    // On Harmony the public Download provider may keep deleted files in
    // trash and deny link/rename. Private parts are disposable and never
    // shown in Files. Only the exclusive, verified export is public.
    pub(crate) fn staging_root<'a>(&'a self, dest: &'a Path) -> &'a Path {
        if cfg!(target_env = "ohos") && dest.starts_with("/storage/Users/currentUser") {
            &self.data_dir
        } else {
            dest
        }
    }

    pub(crate) fn check_receive_space(
        &self,
        dest: &Path,
        remaining: u64,
        largest: u64,
    ) -> Result<()> {
        // The app-private part and public export need space simultaneously
        // on the same user volume. Members are published one at a time.
        let stage = self.staging_root(dest);
        if stage != dest {
            let peak = remaining.saturating_add(largest);
            storage::check_disk_space(stage, peak)?;
            storage::check_disk_space(dest, peak)
        } else {
            storage::check_disk_space(dest, remaining)
        }
    }

    pub(super) fn destination(&self, rec: &TransferRecord) -> Result<PathBuf> {
        let root = rec.stage_root()?;
        let recorded: Option<String> = self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT directory FROM receive_locations WHERE transfer_id=?1",
                [&rec.transfer_id],
                |r| r.get(0),
            )
            .optional()?;
        // Before v0.7, all parts lived alongside their destination.
        let dest = recorded
            .map(PathBuf::from)
            .unwrap_or_else(|| root.to_owned());
        if root != dest && root != self.data_dir {
            return Err(CoreError::InvalidPath("临时文件不在已登记的目录".into()));
        }
        Ok(dest)
    }

    pub(super) fn part_key(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT file_key FROM part_identities WHERE transfer_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }
    fn register_part(&self, id: &str, file: &File) -> Result<()> {
        let key = file_key(file)?;
        self.conn.lock().unwrap().execute(
            "INSERT OR REPLACE INTO part_identities(transfer_id,file_key) VALUES(?1,?2)",
            params![id, key],
        )?;
        Ok(())
    }
    pub(crate) fn owned_stage(&self, id: &str, path: &Path) -> Result<File> {
        let file = existing_stage(path)?;
        if self.part_key(id)?.as_deref() != Some(file_key(&file)?.as_str()) {
            return Err(CoreError::InvalidPath(
                "临时文件已被替换，已停止写入".into(),
            ));
        }
        Ok(file)
    }

    fn publication(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT expected_sha,file_key FROM publication_log WHERE transfer_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
    fn intent(&self, id: &str, path: &Path, sha: &str, key: &str) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("INSERT OR REPLACE INTO publication_log(transfer_id,expected_sha,file_key) VALUES(?1,?2,?3)",
            params![id,sha,key])?;
        tx.execute(
            "UPDATE transfers SET candidate_final_path=?1,updated_at=?2 WHERE transfer_id=?3",
            params![path.to_string_lossy(), now_unix_secs(), id],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// An atomic move keeps the source file ID. The exclusive-copy backend
    /// checkpoints the destination ID before writing even the first byte.
    fn finish_publication(&self, rec: &TransferRecord) -> Result<bool> {
        let Some(name) = &rec.candidate_final_path else {
            return Ok(false);
        };
        let id = &rec.transfer_id;
        let Some((digest, key)) = self.publication(id)? else {
            return Ok(false);
        };
        let dest = Path::new(name);
        let temp = Path::new(&rec.temp_path);
        if !dest.try_exists()? {
            return Ok(false);
        }
        crate::path_safety::check_candidate(
            &self.destination(rec)?,
            &rec.manifest.relative_path,
            rec.conflict_policy,
            dest,
        )?;
        let candidate = File::open(dest)?;
        if file_key(&candidate)? != key {
            return Ok(false);
        }
        let size = candidate.metadata()?.len();
        if size < rec.manifest.size_bytes && temp.try_exists()? {
            drop(candidate);
            self.owned_stage(id, temp)?;
            storage::resume_export(temp, dest, &digest, &key)?;
        } else if size != rec.manifest.size_bytes
            || storage::hash_handle(candidate, None)?.1 != digest
        {
            return Err(CoreError::TempFileCorrupted(
                "已导出的文件内容发生变化，请移动该文件后继续".into(),
            ));
        }
        if file_key(&File::open(dest)?)? != key {
            return Err(CoreError::InvalidPath("交付文件已被替换".into()));
        }
        if temp.try_exists()? {
            // A POSIX link can survive a crash between link and unlink.
            let meta = fs::symlink_metadata(temp)?;
            if meta.is_file()
                && !crate::path_safety::is_link(&meta)
                && self.part_key(id)?.as_deref() == Some(file_key(&File::open(temp)?)?.as_str())
            {
                fs::remove_file(temp)?;
            }
        }
        self.mark_completed(id, dest, &digest)?;
        Ok(true)
    }

    fn legacy_candidate(&self, rec: &TransferRecord) -> Result<Option<PathBuf>> {
        let Some(name) = rec.candidate_final_path.as_deref() else {
            return Ok(None);
        };
        let candidate = Path::new(name);
        if !candidate.try_exists()? || self.publication(&rec.transfer_id)?.is_some() {
            return Ok(None);
        }
        crate::path_safety::check_candidate(
            &self.destination(rec)?,
            &rec.manifest.relative_path,
            rec.conflict_policy,
            candidate,
        )?;
        if rec.committed_bytes != rec.manifest.size_bytes
            || self.get_committed_chunks(&rec.transfer_id)?.len() as u64
                != rec.manifest.total_chunks
        {
            return Ok(None);
        }
        Ok(Some(candidate.to_owned()))
    }

    /// A lost finalize response may leave the durable move recorded but
    /// no staging file. Never authorize a fresh read by path alone.
    pub(crate) fn recover_moved(
        &self,
        rec: &TransferRecord,
        expected: &str,
    ) -> Result<Option<PathBuf>> {
        let id = &rec.transfer_id;
        if Path::new(&rec.temp_path).try_exists()? {
            return Ok(None);
        }
        if let Some((hash, _)) = self.publication(id)? {
            if hash != expected {
                return Err(CoreError::SourceFileChanged("交付摘要发生变化".into()));
            }
            return Ok(if self.finish_publication(rec)? {
                rec.candidate_final_path.as_deref().map(PathBuf::from)
            } else {
                None
            });
        }
        let Some(candidate) = self.legacy_candidate(rec)? else {
            return Ok(None);
        };
        let file = File::open(&candidate)?;
        let key = file_key(&file)?;
        if self
            .part_key(id)?
            .is_some_and(|registered| registered != key)
        {
            return Err(CoreError::InvalidPath("旧任务的交付文件已被替换".into()));
        }
        let (length, sha) = storage::hash_handle(file, None)?;
        if length != rec.manifest.size_bytes || sha != expected {
            // A changed user file must be left alone. Forget only the hint,
            // so a fresh proposal can rebuild the missing part safely.
            self.conn.lock().unwrap().execute(
                "UPDATE transfers SET candidate_final_path=NULL WHERE transfer_id=?1 AND status!='completed'",[id])?;
            return Ok(None);
        }
        if self.legacy_candidate(rec)?.as_deref() != Some(candidate.as_path())
            || file_key(&File::open(&candidate)?)? != key
        {
            return Err(CoreError::InvalidPath("交付文件正在变化".into()));
        }
        self.mark_completed(id, &candidate, &sha)?;
        Ok(Some(candidate))
    }

    pub(crate) fn checked_resume(&self, rec: TransferRecord) -> Result<TransferRecord> {
        self.inspect_resume(rec, |_| {})
    }

    pub(crate) fn inspect_resume(
        &self,
        rec: TransferRecord,
        read: impl Fn(u64),
    ) -> Result<TransferRecord> {
        let id = rec.transfer_id.clone();
        self.reconcile(rec, read)
            .inspect_err(|e| self.receive_failed(&id, e))
    }

    fn reconcile(&self, mut rec: TransferRecord, read: impl Fn(u64)) -> Result<TransferRecord> {
        if matches!(
            rec.status,
            TransferStatus::Completed | TransferStatus::Rejected
        ) {
            return Ok(rec);
        }
        let id = &rec.transfer_id;
        let dir = self.destination(&rec)?;
        if self.finish_publication(&rec)? {
            return self
                .get_transfer(id)?
                .ok_or_else(|| CoreError::TransferNotFound(id.clone()));
        }
        // Recreate and check the staging directory, preserving a collision
        // suffix recorded at creation. Never switch to the occupied slot.
        storage::staging_temp_path(rec.stage_root()?, id)?;
        let temp = PathBuf::from(&rec.temp_path);
        let newly_created = !temp.try_exists()?;
        let file = if newly_created {
            // Old receipts with a candidate but no ownership log came from a
            // previous version. Finalize can still verify the sender's hash.
            if self.legacy_candidate(&rec)?.is_some() {
                self.update_status(id, TransferStatus::InProgress, None)?;
                rec.status = TransferStatus::InProgress;
                rec.last_error = None;
                return Ok(rec);
            }
            let file = storage::create_stage(&temp)?;
            self.register_part(id, &file)?;
            file
        } else {
            if self.part_key(id)?.is_none() {
                let owned:bool=self.conn.lock().unwrap().query_row(
                    "SELECT EXISTS(SELECT 1 FROM owned_temp_files WHERE transfer_id=?1 AND temp_path=?2)",
                    params![id,rec.temp_path],|row|row.get(0))?;
                if !owned {
                    return Err(CoreError::InvalidPath(
                        "无法确认旧任务的临时文件归属".into(),
                    ));
                }
                // Migration from v0.6: validate the exact stage path and
                // regular file before adopting it. Recheck every receipt.
                self.register_part(id, &existing_stage(&temp)?)?;
            }
            self.owned_stage(id, &temp)?
        };
        let len = file.metadata()?.len();
        let digests = self.committed_hashes(id)?;
        let mut valid = 0u64;
        let mut bad = Vec::new();
        let mut inspected = 0u64;
        let mut scratch = Vec::new();
        for chunk in &digests {
            let (offset, bytes) = rec.manifest.chunk_bounds(chunk.chunk_index)?;
            let present = !newly_created && offset + u64::from(bytes) <= len;
            if present {
                storage::read_reusing(&file, offset, bytes as usize, &mut scratch)?;
                inspected += u64::from(bytes);
            }
            if !present || sha256_bytes(&scratch) != chunk.sha256 {
                bad.push(chunk.chunk_index);
            } else {
                valid += u64::from(bytes);
            }
            read(inspected);
        }
        if len > rec.manifest.size_bytes {
            file.set_len(rec.manifest.size_bytes)?;
            file.sync_all()?;
        }
        let damage =
            !bad.is_empty() || valid != rec.committed_bytes || len > rec.manifest.size_bytes;
        let status = if damage {
            TransferStatus::CorruptedTemp
        } else {
            TransferStatus::InProgress
        };
        let error =
            damage.then(|| format!("已隔离 {} 个损坏或缺失的分块，继续时会补传", bad.len()));
        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            for idx in bad {
                tx.execute(
                    "DELETE FROM received_chunks WHERE transfer_id=?1 AND chunk_index=?2",
                    params![id, idx as i64],
                )?;
            }
            tx.execute("UPDATE transfers SET committed_bytes=?1,status=?2,last_error=?3,updated_at=?4 WHERE transfer_id=?5",
                params![valid as i64,status.as_str(),error,now_unix_secs(),id])?;
            tx.commit()?;
        }
        if let Some(msg) = error {
            return Err(CoreError::TempFileCorrupted(msg));
        }
        rec.status = status;
        rec.committed_bytes = valid;
        rec.last_error = None;
        self.check_receive_space(
            &dir,
            rec.manifest.size_bytes.saturating_sub(valid),
            rec.manifest.size_bytes,
        )?;
        Ok(rec)
    }

    pub(crate) fn publish_transfer(
        &self,
        rec: &TransferRecord,
        expected: &str,
        fi: &FaultInjector,
    ) -> Result<PathBuf> {
        self.publish(rec, expected, fi)
            .inspect_err(|e| self.receive_failed(&rec.transfer_id, e))
    }

    fn publish(&self, rec: &TransferRecord, expected: &str, fi: &FaultInjector) -> Result<PathBuf> {
        let id = &rec.transfer_id;
        if self.finish_publication(rec)? {
            let (name, sha) = self
                .get_transfer(id)?
                .and_then(|r| Some((r.final_path?, r.final_sha256?)))
                .ok_or_else(|| CoreError::InvalidState("缺少交付记录".into()))?;
            if sha != expected {
                return Err(CoreError::SourceFileChanged("完成摘要不一致".into()));
            }
            return Ok(PathBuf::from(name));
        }
        let dir = self.destination(rec)?;
        let temp = Path::new(&rec.temp_path);
        let file = self.owned_stage(id, temp)?;
        let key = file_key(&file)?;
        drop(file);
        let dest = crate::path_safety::resolve_safe_destination(
            &dir,
            &rec.manifest.relative_path,
            rec.conflict_policy,
        )?;
        self.intent(id, &dest, expected, &key)?;
        let save_identity =
            |dest_file: &File| self.intent(id, &dest, expected, &file_key(dest_file)?);
        storage::commit_tracked(temp, &dest, expected, &save_identity)?;
        fi.trigger(FaultPoint::AfterFileCommitBeforeFinalizeDb, None)?;
        self.mark_completed(id, &dest, expected)?;
        fi.trigger(FaultPoint::AfterFinalizeDbBeforeAck, None)?;
        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{build_file_manifest, staging_temp_path};
    use std::io::Write;

    fn fixture(root: &Path) -> (StateStore, TransferRecord) {
        let db = StateStore::open(&root.join("db")).unwrap();
        let part = staging_temp_path(root, "entry").unwrap();
        fs::write(&part, b"complete export").unwrap();
        let manifest = build_file_manifest(&part, "result.txt", 4096).unwrap();
        let r = TransferRecord {
            transfer_id: "entry".into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: "a".repeat(64),
            manifest,
            conflict_policy: ConflictPolicy::Rename,
            status: TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: part.to_string_lossy().into_owned(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        };
        db.create_transfer(&r).unwrap();
        db.record_committed_chunk("entry", 0, 0, 15, &sha256_bytes(b"complete export"))
            .unwrap();
        (db, db_record(root))
    }
    fn db_record(dir: &Path) -> TransferRecord {
        StateStore::open(&dir.join("db"))
            .unwrap()
            .get_transfer("entry")
            .unwrap()
            .unwrap()
    }

    #[test]
    fn legacy_confirmation_requires_the_sender_digest_and_original_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("receive");
        fs::create_dir_all(&root).unwrap();
        let (store, r) = fixture(&root);
        let out = tmp.path().join("result.txt");
        fs::rename(&r.temp_path, &out).unwrap();
        store.set_candidate_final_path("entry", &out).unwrap();
        let digest = sha256_bytes(b"complete export");
        assert!(store.recover_moved(&db_record(&root), &digest).is_err());
        assert!(store.checked_resume(db_record(&root)).is_err());
        assert_eq!(fs::read(&out).unwrap(), b"complete export");
        let wrong = root.join("else.txt");
        fs::rename(out, &wrong).unwrap();
        store.set_candidate_final_path("entry", &wrong).unwrap();
        assert!(store.recover_moved(&db_record(&root), &digest).is_err());
        let valid = root.join("result (3).txt");
        fs::rename(wrong, &valid).unwrap();
        store.set_candidate_final_path("entry", &valid).unwrap();
        store
            .update_status("entry", TransferStatus::PausedCancelled, None)
            .unwrap();
        let target = store.checked_resume(db_record(&root)).unwrap();
        assert_eq!(target.status, TransferStatus::InProgress);
        assert_eq!(store.recover_moved(&target, &digest).unwrap(), Some(valid));
        assert_eq!(db_record(&root).status, TransferStatus::Completed);
    }

    #[test]
    fn changed_legacy_file_is_preserved_and_never_counted_as_delivered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (store, r) = fixture(root);
        let target = root.join("result.txt");
        fs::rename(&r.temp_path, &target).unwrap();
        fs::write(&target, b"some other text").unwrap();
        store.set_candidate_final_path("entry", &target).unwrap();
        let digest = sha256_bytes(b"complete export");
        assert!(store
            .recover_moved(&db_record(root), &digest)
            .unwrap()
            .is_none());
        let new = db_record(root);
        assert!(new.candidate_final_path.is_none());
        assert!(matches!(
            store.checked_resume(new),
            Err(CoreError::TempFileCorrupted(_))
        ));
        assert_eq!(db_record(root).committed_bytes, 0);
        assert_eq!(fs::read(&target).unwrap(), b"some other text");
    }

    #[test]
    fn new_receipt_never_falls_back_to_legacy_after_name_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (db, rec) = fixture(root);
        let dest = root.join("result.txt");
        let digest = sha256_bytes(b"complete export");
        let key = file_key(&File::open(&rec.temp_path).unwrap()).unwrap();
        db.intent("entry", &dest, &digest, &key).unwrap();
        fs::rename(&rec.temp_path, root.join("away.txt")).unwrap();
        fs::write(&dest, b"complete export").unwrap();
        assert!(db
            .recover_moved(&db_record(root), &digest)
            .unwrap()
            .is_none());
        assert_ne!(db_record(root).status, TransferStatus::Completed);
    }
    #[test]
    fn private_part_survives_restart_and_exports_to_original_public_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("app-private");
        let dest = tmp.path().join("public");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&dest).unwrap();
        let (_, mut rec) = fixture(tmp.path());
        let db = StateStore::open(&home.join("db")).unwrap();
        let part = staging_temp_path(&home, "entry").unwrap();
        fs::write(&part, b"complete export").unwrap();
        rec.temp_path = part.to_string_lossy().into_owned();
        rec.committed_bytes = 0;
        db.create_member(&rec, None, Some(&dest)).unwrap();
        let sum = sha256_bytes(b"complete export");
        db.record_committed_chunk("entry", 0, 0, 15, &sum).unwrap();
        drop(db);
        let restored = StateStore::open(&home.join("db")).unwrap();
        let found = restored.checked_resume(db_record(&home)).unwrap();
        assert_eq!(found.committed_bytes, 15);
        let output = restored
            .publish_transfer(&found, &sum, &FaultInjector::default())
            .unwrap();
        assert_eq!(
            fs::canonicalize(output).unwrap(),
            fs::canonicalize(dest.join("result.txt")).unwrap()
        );
        assert!(!part.exists() && !dest.join(STAGING_DIR_NAME).exists());
    }

    #[test]
    fn interrupted_exclusive_export_finishes_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let (db, rec) = fixture(dir.path());
        let dest = dir.path().join("result.txt");
        let mut output = File::create_new(&dest).unwrap();
        db.intent(
            &rec.transfer_id,
            &dest,
            &sha256_bytes(b"complete export"),
            &file_key(&output).unwrap(),
        )
        .unwrap();
        output.write_all(b"comple").unwrap();
        output.sync_all().unwrap();
        drop(output);
        drop(db);
        let restored = StateStore::open(&dir.path().join("db")).unwrap();
        let result = restored.checked_resume(db_record(dir.path())).unwrap();
        assert_eq!(result.status, TransferStatus::Completed);
        assert_eq!(fs::read(&dest).unwrap(), b"complete export");
        assert!(!dir.path().join("result (1).txt").exists());
        assert!(!Path::new(&rec.temp_path).exists());
    }
    #[test]
    fn changed_partial_export_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (db, rec) = fixture(dir.path());
        let dest = dir.path().join("result.txt");
        let mut output = File::create_new(&dest).unwrap();
        db.intent(
            &rec.transfer_id,
            &dest,
            &sha256_bytes(b"complete export"),
            &file_key(&output).unwrap(),
        )
        .unwrap();
        output.write_all(b"user text").unwrap();
        drop(output);
        assert!(db.checked_resume(db_record(dir.path())).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"user text");
        assert!(Path::new(&rec.temp_path).is_file());
    }

    #[test]
    fn replacing_staging_name_does_not_grant_write_or_delete() {
        let dir = tempfile::tempdir().unwrap();
        let (db, rec) = fixture(dir.path());
        let part = Path::new(&rec.temp_path);
        fs::rename(part, dir.path().join("old-part")).unwrap();
        fs::write(part, b"user file").unwrap();
        assert!(db.owned_stage("entry", part).is_err());
        assert!(!db.safe_cleanup_temp_file("entry", dir.path()).unwrap());
        assert!(db.checked_resume(rec.clone()).is_err());
        assert_eq!(fs::read(part).unwrap(), b"user file");
    }

    #[test]
    fn interrupted_discard_is_visible_on_restart_and_never_uses_a_replaced_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let (store, record) = fixture(dir.path());
        store
            .update_status("entry", TransferStatus::Rejected, None)
            .unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO receive_discards(kind,item_id,done) VALUES('receive','entry',0)",
                [],
            )
            .unwrap();
        drop(store);

        // Simulate a crash after recording intent and deleting the part.
        let original = std::path::Path::new(&record.temp_path);
        let reserved = dir.path().join("reserved");
        fs::rename(original, &reserved).unwrap();
        let db = StateStore::open(&dir.path().join("db")).unwrap();
        db.clear_history().unwrap();
        let row = db.incoming_receipts().unwrap().pop().unwrap();
        assert_eq!(row.status, "cleanup_pending");
        let req = DiscardRequest {
            id: row.id,
            folder: false,
            status: row.status,
            committed: row.committed,
            updated: row.updated,
        };
        fs::write(original, b"unrelated replacement").unwrap();
        assert!(db.discard_receipt(&req, &[]).is_err());
        assert_eq!(fs::read(original).unwrap(), b"unrelated replacement");
        fs::remove_file(original).unwrap();
        db.discard_receipt(&req, &[]).unwrap();
        assert_eq!(db.incoming_receipts().unwrap()[0].status, "cancelled");
        assert!(db.get_committed_chunks("entry").unwrap().is_empty());
        assert!(reserved.exists());
        db.clear_history().unwrap();
        assert!(db.incoming_receipts().unwrap().is_empty());
    }

    #[test]
    fn resume_failure_for_space_keeps_existing_receipt_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (db, mut record) = fixture(root);
        // A declared size above any test volume. Do not allocate that file.
        // Clear the tiny fixture's receipt so its last chunk is not reinterpreted.
        let manifest = &mut record.manifest;
        manifest.size_bytes = (1u64 << 58) + 1;
        manifest.total_chunks = manifest.size_bytes.div_ceil(manifest.chunk_size as u64);
        {
            let sql = db.conn.lock().unwrap();
            sql.execute("DELETE FROM received_chunks WHERE transfer_id='entry'", [])
                .unwrap();
            sql.execute(
                "UPDATE transfers SET committed_bytes=0,status='paused_insufficient_storage',
                size_bytes=?1,total_chunks=?2 WHERE transfer_id='entry'",
                params![manifest.size_bytes as i64, manifest.total_chunks as i64],
            )
            .unwrap();
        }
        let r = db.get_transfer("entry").unwrap().unwrap();
        assert!(matches!(
            db.checked_resume(r),
            Err(CoreError::InsufficientStorage { .. })
        ));
        let saved = db.get_transfer("entry").unwrap().unwrap();
        assert_eq!(saved.status, TransferStatus::PausedInsufficientStorage);
        assert!(saved
            .last_error
            .as_deref()
            .unwrap()
            .contains("insufficient storage"));
    }

    #[test]
    fn resume_failure_on_replaced_stage_is_not_reported_as_running() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, r) = fixture(tmp.path());
        fs::rename(&r.temp_path, tmp.path().join("old-part")).unwrap();
        fs::write(&r.temp_path, b"keep this replacement").unwrap();
        assert!(db.checked_resume(r.clone()).is_err());
        let saved = db.get_transfer("entry").unwrap().unwrap();
        assert_ne!(saved.status, TransferStatus::InProgress);
        assert!(saved.last_error.is_some());
        assert_eq!(fs::read(&r.temp_path).unwrap(), b"keep this replacement");
    }

    #[test]
    fn lost_reply_cannot_downgrade_terminal_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, receipt) = fixture(tmp.path());
        let digest = sha256_bytes(b"complete export");
        let fi = FaultInjector::with_rule(crate::fault::FaultRule::new(
            FaultPoint::AfterFinalizeDbBeforeAck,
            None,
            crate::fault::FaultAction::ReturnError,
        ));
        assert!(db.publish_transfer(&receipt, &digest, &fi).is_err());
        let done = db.get_transfer("entry").unwrap().unwrap();
        assert_eq!(done.status, TransferStatus::Completed);
        db.receive_failed("entry", &CoreError::Cancelled);
        assert_eq!(
            db.get_transfer("entry").unwrap().unwrap().status,
            TransferStatus::Completed
        );
        assert_eq!(
            fs::read(done.final_path.unwrap()).unwrap(),
            b"complete export"
        );
    }
}

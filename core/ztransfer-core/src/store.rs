// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

mod batches;
mod bundles;
mod chunks;
pub(crate) use chunks::VerifiedChunk;
mod discard;
pub(crate) use discard::DiscardRequest;
mod incoming;
pub(crate) use incoming::RECENT;
mod jobs;
mod repair;
mod staging;
mod tasks;
use crate::crypto::now_unix_secs;
use crate::error::{CoreError, Result};
use crate::protocol::{
    ChunkDigest, ConflictPolicy, FileManifest, PullOffer, TransferDirection, TransferStatus,
};
use crate::storage::STAGING_DIR_NAME;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Stored transfer record in SQLite.
#[derive(Debug, Clone)]
pub struct TransferRecord {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub peer_fingerprint: String,
    pub manifest: FileManifest,
    pub conflict_policy: ConflictPolicy,
    pub status: TransferStatus,
    pub committed_bytes: u64,
    pub temp_path: String,
    pub candidate_final_path: Option<String>,
    pub final_path: Option<String>,
    pub final_sha256: Option<String>,
    pub last_error: Option<String>,
}

/// Stored paired peer trust record.
#[derive(Debug, Clone)]
pub struct PairedPeer {
    pub peer_fingerprint: String,
    pub display_name: String,
    pub session_id: String,
    pub session_secret: [u8; 32],
    pub paired_at: i64,
    /// True when the user explicitly chose "长期信任该设备".
    pub trusted: bool,
    /// True when the user enabled per-device "免确认自动保存到默认目录".
    pub auto_accept: bool,
    /// Optional custom default save directory for this trusted device.
    pub default_save_dir: Option<String>,
}

/// Stored batch/folder transfer metadata for multi-file + empty-dir + bundle resume.
#[derive(Debug, Clone)]
pub struct BatchRecord {
    pub batch_id: String,
    pub peer_fingerprint: String,
    pub original_root_folder: Option<String>,
    pub resolved_root_folder: Option<String>,
    pub total_files: u64,
    pub total_bytes: u64,
    pub total_bundles: u64,
    pub status: TransferStatus,
}

/// Stored outgoing pull offer record (server-side PC -> phone).
#[derive(Debug, Clone)]
pub struct PullOfferRecord {
    pub transfer_id: String,
    pub sender_fingerprint: String,
    pub receiver_fingerprint: String,
    pub source_path: PathBuf,
    pub manifest: FileManifest,
    pub expected_file_sha256: String,
    pub status: TransferStatus,
}

/// Crash-safe SQLite WAL state store for ZTransfer.
#[derive(Clone)]
pub struct StateStore {
    data_dir: PathBuf,
    conn: Arc<Mutex<Connection>>,
    locks: tasks::TransferLocks,
}

impl StateStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = FULL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS paired_peers (
                peer_fingerprint TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                session_id TEXT NOT NULL,
                session_secret_hex TEXT NOT NULL,
                paired_at INTEGER NOT NULL,
                trusted INTEGER NOT NULL DEFAULT 0,
                auto_accept INTEGER NOT NULL DEFAULT 0,
                default_save_dir TEXT
            );

            CREATE TABLE IF NOT EXISTS batches (
                batch_id TEXT PRIMARY KEY,
                peer_fingerprint TEXT NOT NULL,
                original_root_folder TEXT,
                resolved_root_folder TEXT,
                total_files INTEGER NOT NULL,
                total_bytes INTEGER NOT NULL,
                total_bundles INTEGER NOT NULL,
                status TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS batch_plans (
                batch_id TEXT PRIMARY KEY REFERENCES batches(batch_id) ON DELETE CASCADE,
                destination TEXT NOT NULL,
                proposal_digest TEXT NOT NULL,
                conflict_policy TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS batch_roots (
                batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                original TEXT NOT NULL,
                resolved TEXT NOT NULL,
                PRIMARY KEY(batch_id,original)
            );
            CREATE TABLE IF NOT EXISTS batch_members (
                batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                group_id INTEGER NOT NULL,
                position INTEGER NOT NULL,
                relative_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                modified INTEGER NOT NULL,
                candidate TEXT,
                sha256 TEXT,
                PRIMARY KEY(batch_id,group_id,position)
            );

            CREATE TABLE IF NOT EXISTS batch_stats (
                batch_id TEXT PRIMARY KEY REFERENCES batches(batch_id) ON DELETE CASCADE,
                files_done INTEGER NOT NULL DEFAULT 0,
                bytes_small INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            CREATE TABLE IF NOT EXISTS batch_children (
                transfer_id TEXT PRIMARY KEY REFERENCES transfers(transfer_id) ON DELETE CASCADE,
                batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_batch_children ON batch_children(batch_id);
            CREATE TABLE IF NOT EXISTS bundle_exports (
                batch_id TEXT NOT NULL,
                group_id INTEGER NOT NULL,
                position INTEGER NOT NULL,
                stage TEXT NOT NULL,
                stage_key TEXT NOT NULL,
                output_key TEXT NOT NULL,
                PRIMARY KEY (batch_id,group_id,position),
                FOREIGN KEY (batch_id,group_id,position) REFERENCES batch_members(batch_id,group_id,position) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS committed_bundles (
                batch_id TEXT NOT NULL,
                bundle_index INTEGER NOT NULL,
                file_count INTEGER NOT NULL,
                raw_bytes INTEGER NOT NULL,
                raw_sha256 TEXT NOT NULL,
                committed_at INTEGER NOT NULL,
                PRIMARY KEY (batch_id, bundle_index),
                FOREIGN KEY (batch_id) REFERENCES batches(batch_id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS transfers (
                transfer_id TEXT PRIMARY KEY,
                direction TEXT NOT NULL,
                peer_fingerprint TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                mtime_unix_ns INTEGER NOT NULL,
                chunk_size INTEGER NOT NULL,
                total_chunks INTEGER NOT NULL,
                head_sha256 TEXT NOT NULL,
                tail_sha256 TEXT NOT NULL,
                file_version_hash TEXT NOT NULL,
                conflict_policy TEXT NOT NULL,
                status TEXT NOT NULL,
                committed_bytes INTEGER NOT NULL DEFAULT 0,
                temp_path TEXT NOT NULL,
                candidate_final_path TEXT,
                final_path TEXT,
                final_sha256 TEXT,
                last_error TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS received_chunks (
                transfer_id TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                offset INTEGER NOT NULL,
                length INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                committed_at INTEGER NOT NULL,
                PRIMARY KEY (transfer_id, chunk_index),
                FOREIGN KEY (transfer_id) REFERENCES transfers(transfer_id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS owned_temp_files (
                transfer_id TEXT PRIMARY KEY,
                temp_path TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS receive_locations (
                transfer_id TEXT PRIMARY KEY REFERENCES transfers(transfer_id) ON DELETE CASCADE,
                directory TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS part_identities (
                transfer_id TEXT PRIMARY KEY REFERENCES transfers(transfer_id) ON DELETE CASCADE,
                file_key TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS publication_log (
                transfer_id TEXT PRIMARY KEY REFERENCES transfers(transfer_id) ON DELETE CASCADE,
                expected_sha TEXT NOT NULL,
                file_key TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pull_offers (
                transfer_id TEXT PRIMARY KEY,
                sender_fingerprint TEXT NOT NULL,
                receiver_fingerprint TEXT NOT NULL,
                source_path TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                mtime_unix_ns INTEGER NOT NULL,
                chunk_size INTEGER NOT NULL,
                total_chunks INTEGER NOT NULL,
                head_sha256 TEXT NOT NULL,
                tail_sha256 TEXT NOT NULL,
                file_version_hash TEXT NOT NULL,
                expected_file_sha256 TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS outbound_jobs (
                job_id TEXT PRIMARY KEY,
                descriptor TEXT,
                view_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_job_time ON outbound_jobs(updated_at DESC);

            CREATE TABLE IF NOT EXISTS receive_discards (
                kind TEXT NOT NULL,
                item_id TEXT NOT NULL,
                done INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(kind,item_id)
            );

            CREATE TABLE IF NOT EXISTS hidden_history (
                kind TEXT NOT NULL,
                item_id TEXT NOT NULL,
                PRIMARY KEY(kind,item_id)
            );

            CREATE INDEX IF NOT EXISTS idx_transfer_open ON transfers(status)
                WHERE status NOT IN ('completed','rejected');
            CREATE INDEX IF NOT EXISTS idx_transfer_closed ON transfers(updated_at DESC,transfer_id)
                WHERE status IN ('completed','rejected');
            CREATE INDEX IF NOT EXISTS idx_batch_open ON batches(status)
                WHERE status NOT IN ('completed','rejected');
            CREATE INDEX IF NOT EXISTS idx_batch_closed ON batches(updated_at DESC,batch_id)
                WHERE status IN ('completed','rejected');
            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            ",
        )?;
        let _ = conn.execute(
            "ALTER TABLE paired_peers ADD COLUMN trusted INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE paired_peers ADD COLUMN auto_accept INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE paired_peers ADD COLUMN default_save_dir TEXT",
            [],
        );
        Ok(Self {
            data_dir: db_path.parent().unwrap_or(Path::new(".")).to_owned(),
            conn: Arc::new(Mutex::new(conn)),
            locks: Default::default(),
        })
    }

    /// Query only the session marker. Never export pair secrets to the UI.
    pub(crate) fn has_pairing_session(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_peers WHERE session_id = ?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn upsert_paired_peer(&self, peer: &PairedPeer) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "INSERT INTO paired_peers (peer_fingerprint, display_name, session_id, session_secret_hex, paired_at, trusted, auto_accept, default_save_dir)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(peer_fingerprint) DO UPDATE SET
               display_name = excluded.display_name,
               session_id = excluded.session_id,
               session_secret_hex = excluded.session_secret_hex,
               paired_at = excluded.paired_at,
               trusted = excluded.trusted,
               auto_accept = CASE WHEN excluded.trusted=0 THEN 0
                    WHEN excluded.auto_accept=1 THEN 1 ELSE paired_peers.auto_accept END,
               default_save_dir = CASE WHEN excluded.trusted=0 THEN NULL
                    ELSE COALESCE(excluded.default_save_dir,paired_peers.default_save_dir) END",
            params![
                peer.peer_fingerprint,
                peer.display_name,
                peer.session_id,
                hex::encode(peer.session_secret),
                peer.paired_at,
                if peer.trusted { 1i64 } else { 0i64 },
                if peer.trusted && peer.auto_accept { 1i64 } else { 0i64 },
                peer.default_save_dir,
            ],
        )?;
        Ok(())
    }

    pub fn set_peer_trust(&self, peer_fingerprint: &str, trusted: bool) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "UPDATE paired_peers SET trusted = ?1, auto_accept = CASE WHEN ?1 = 0 THEN 0 ELSE auto_accept END WHERE peer_fingerprint = ?2",
            params![if trusted { 1i64 } else { 0i64 }, peer_fingerprint],
        )?;
        Ok(())
    }

    pub fn set_peer_auto_accept(
        &self,
        peer_fingerprint: &str,
        auto_accept: bool,
        default_save_dir: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        // Auto-accept is ONLY permitted for long-term trusted peers.
        let changed=conn.execute(
            "UPDATE paired_peers SET auto_accept=?1, default_save_dir=?2 WHERE peer_fingerprint=?3 AND trusted=1",
            params![
                if auto_accept { 1i64 } else { 0i64 },
                default_save_dir,
                peer_fingerprint
            ],
        )?;
        if changed != 1 {
            return Err(CoreError::InvalidState(
                "仅长期信任的设备可设置自动接收".into(),
            ));
        }
        Ok(())
    }

    pub fn revoke_peer(&self, peer_fingerprint: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let rows = conn.execute(
            "DELETE FROM paired_peers WHERE peer_fingerprint = ?1",
            params![peer_fingerprint],
        )?;
        Ok(rows > 0)
    }

    pub fn get_paired_peer(&self, peer_fingerprint: &str) -> Result<Option<PairedPeer>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let row = conn
            .query_row(
                "SELECT peer_fingerprint, display_name, session_id, session_secret_hex, paired_at, trusted, auto_accept, default_save_dir
                 FROM paired_peers WHERE peer_fingerprint = ?1",
                params![peer_fingerprint],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?;
        if let Some((
            fp,
            display_name,
            session_id,
            secret_hex,
            paired_at,
            trusted,
            auto_accept,
            default_save_dir,
        )) = row
        {
            let bytes = hex::decode(secret_hex)
                .map_err(|e| CoreError::Crypto(format!("corrupt session secret hex: {e}")))?;
            if bytes.len() != 32 {
                return Err(CoreError::Crypto("invalid session secret length".into()));
            }
            let mut secret = [0u8; 32];
            secret.copy_from_slice(&bytes);
            Ok(Some(PairedPeer {
                peer_fingerprint: fp,
                display_name,
                session_id,
                session_secret: secret,
                paired_at,
                trusted: trusted != 0,
                auto_accept: auto_accept != 0,
                default_save_dir,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn list_paired_peers(&self) -> Result<Vec<PairedPeer>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT peer_fingerprint, display_name, session_id, session_secret_hex, paired_at, trusted, auto_accept, default_save_dir FROM paired_peers ORDER BY trusted DESC, paired_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut peers = Vec::new();
        for item in rows {
            let (
                fp,
                display_name,
                session_id,
                secret_hex,
                paired_at,
                trusted,
                auto_accept,
                default_save_dir,
            ) = item?;
            let bytes = hex::decode(secret_hex)
                .map_err(|e| CoreError::Crypto(format!("corrupt session secret hex: {e}")))?;
            if bytes.len() == 32 {
                let mut secret = [0u8; 32];
                secret.copy_from_slice(&bytes);
                peers.push(PairedPeer {
                    peer_fingerprint: fp,
                    display_name,
                    session_id,
                    session_secret: secret,
                    paired_at,
                    trusted: trusted != 0,
                    auto_accept: auto_accept != 0,
                    default_save_dir,
                });
            }
        }
        Ok(peers)
    }

    pub fn get_committed_bundle_sha(
        &self,
        batch_id: &str,
        bundle_index: u64,
    ) -> Result<Option<(String, u64)>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            "SELECT raw_sha256, file_count FROM committed_bundles WHERE batch_id = ?1 AND bundle_index = ?2",
            params![batch_id, bundle_index as i64],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)),
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn record_committed_bundle(
        &self,
        batch_id: &str,
        bundle_index: u64,
        file_count: u64,
        raw_bytes: u64,
        raw_sha256: &str,
    ) -> Result<bool> {
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT raw_sha256 FROM committed_bundles WHERE batch_id = ?1 AND bundle_index = ?2",
                params![batch_id, bundle_index as i64],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev) = existing {
            if prev != raw_sha256 {
                return Err(CoreError::ChunkConflict(format!(
                    "bundle {bundle_index} already committed with different digest"
                )));
            }
            tx.commit()?;
            return Ok(true);
        }
        tx.execute(
            "INSERT INTO committed_bundles (batch_id, bundle_index, file_count, raw_bytes, raw_sha256, committed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                batch_id,
                bundle_index as i64,
                file_count as i64,
                raw_bytes as i64,
                raw_sha256,
                now
            ],
        )?;
        let bytes: i64 = tx.query_row(
            "SELECT COALESCE(SUM(size_bytes),0) FROM batch_members
            WHERE batch_id=?1 AND group_id=?2",
            params![batch_id, bundle_index as i64],
            |r| r.get(0),
        )?;
        Self::advance_batch(&tx, batch_id, file_count as i64, bytes)?;
        tx.execute(
            "DELETE FROM bundle_exports WHERE batch_id=?1 AND group_id=?2",
            params![batch_id, bundle_index as i64],
        )?;
        tx.commit()?;
        Ok(false)
    }

    pub fn get_committed_bundles(&self, batch_id: &str) -> Result<Vec<u64>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT bundle_index FROM committed_bundles WHERE batch_id = ?1 ORDER BY bundle_index ASC",
        )?;
        let rows = stmt.query_map(params![batch_id], |r| Ok(r.get::<_, i64>(0)? as u64))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn create_transfer(&self, record: &TransferRecord) -> Result<()> {
        self.create_member(record, None, None)
    }
    pub(crate) fn create_member(
        &self,
        record: &TransferRecord,
        batch: Option<&str>,
        destination: Option<&Path>,
    ) -> Result<()> {
        let key = if Path::new(&record.temp_path).try_exists()? {
            Some(crate::storage::file_key(&crate::storage::existing_stage(
                Path::new(&record.temp_path),
            )?)?)
        } else {
            None
        };
        self.insert_member(record, batch, destination, key.as_deref())
    }

    fn insert_member(
        &self,
        record: &TransferRecord,
        batch: Option<&str>,
        destination: Option<&Path>,
        key: Option<&str>,
    ) -> Result<()> {
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;
        let policy_str = match record.conflict_policy {
            ConflictPolicy::Rename => "rename",
            ConflictPolicy::Reject => "reject",
        };
        tx.execute(
            "INSERT INTO transfers (
                transfer_id, direction, peer_fingerprint, relative_path,
                size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                head_sha256, tail_sha256, file_version_hash, conflict_policy,
                status, committed_bytes, temp_path, candidate_final_path,
                final_path, final_sha256, last_error, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21
             )",
            params![
                record.transfer_id,
                record.direction.as_str(),
                record.peer_fingerprint,
                record.manifest.relative_path,
                record.manifest.size_bytes as i64,
                record.manifest.mtime_unix_ns,
                record.manifest.chunk_size as i64,
                record.manifest.total_chunks as i64,
                record.manifest.head_sha256,
                record.manifest.tail_sha256,
                record.manifest.file_version_hash,
                policy_str,
                record.status.as_str(),
                record.committed_bytes as i64,
                record.temp_path,
                record.candidate_final_path,
                record.final_path,
                record.final_sha256,
                record.last_error,
                now,
                now,
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO owned_temp_files (transfer_id, temp_path, created_at)
             VALUES (?1, ?2, ?3)",
            params![record.transfer_id, record.temp_path, now],
        )?;
        if let Some(destination) = destination {
            tx.execute(
                "INSERT INTO receive_locations(transfer_id,directory) VALUES(?1,?2)",
                params![record.transfer_id, destination.to_string_lossy()],
            )?;
        }
        if let Some(parent) = batch {
            tx.execute(
                "INSERT INTO batch_children(transfer_id,batch_id) VALUES(?1,?2)",
                params![record.transfer_id, parent],
            )?;
        }
        if let Some(key) = key {
            tx.execute(
                "INSERT INTO part_identities(transfer_id,file_key) VALUES (?1,?2)",
                params![record.transfer_id, key],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_transfer(&self, transfer_id: &str) -> Result<Option<TransferRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            "SELECT transfer_id, direction, peer_fingerprint, relative_path,
                    size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                    head_sha256, tail_sha256, file_version_hash, conflict_policy,
                    status, committed_bytes, temp_path, candidate_final_path,
                    final_path, final_sha256, last_error
             FROM transfers WHERE transfer_id = ?1",
            params![transfer_id],
            Self::map_transfer_row,
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn list_transfers(&self) -> Result<Vec<TransferRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT transfer_id, direction, peer_fingerprint, relative_path,
                    size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                    head_sha256, tail_sha256, file_version_hash, conflict_policy,
                    status, committed_bytes, temp_path, candidate_final_path,
                    final_path, final_sha256, last_error
             FROM transfers WHERE NOT EXISTS(SELECT 1 FROM hidden_history WHERE kind='receive' AND item_id=transfer_id)
             ORDER BY updated_at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([], Self::map_transfer_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn map_transfer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TransferRecord> {
        let dir_s: String = r.get(1)?;
        let policy_s: String = r.get(11)?;
        let status_s: String = r.get(12)?;
        let direction = TransferDirection::parse(&dir_s).unwrap_or(TransferDirection::Upload);
        let conflict_policy = if policy_s == "reject" {
            ConflictPolicy::Reject
        } else {
            ConflictPolicy::Rename
        };
        let status = TransferStatus::parse(&status_s).unwrap_or(TransferStatus::Proposed);
        Ok(TransferRecord {
            transfer_id: r.get(0)?,
            direction,
            peer_fingerprint: r.get(2)?,
            manifest: FileManifest {
                relative_path: r.get(3)?,
                size_bytes: r.get::<_, i64>(4)? as u64,
                mtime_unix_ns: r.get(5)?,
                chunk_size: r.get::<_, i64>(6)? as u32,
                total_chunks: r.get::<_, i64>(7)? as u64,
                head_sha256: r.get(8)?,
                tail_sha256: r.get(9)?,
                file_version_hash: r.get(10)?,
            },
            conflict_policy,
            status,
            committed_bytes: r.get::<_, i64>(13)? as u64,
            temp_path: r.get(14)?,
            candidate_final_path: r.get(15)?,
            final_path: r.get(16)?,
            final_sha256: r.get(17)?,
            last_error: r.get(18)?,
        })
    }

    /// Query whether `(transfer_id, chunk_index)` is already committed in SQLite BEFORE
    /// writing to the staging temp file, preventing conflicting chunks from corrupting committed data.
    pub fn get_committed_chunk_sha(
        &self,
        transfer_id: &str,
        chunk_index: u64,
    ) -> Result<Option<(String, u64)>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let existing: Option<String> = conn
            .query_row(
                "SELECT sha256 FROM received_chunks WHERE transfer_id = ?1 AND chunk_index = ?2",
                params![transfer_id, chunk_index as i64],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            Some(sha) => {
                let committed_bytes: i64 = conn.query_row(
                    "SELECT committed_bytes FROM transfers WHERE transfer_id = ?1",
                    params![transfer_id],
                    |r| r.get(0),
                )?;
                Ok(Some((sha, committed_bytes as u64)))
            }
            None => Ok(None),
        }
    }

    /// Record a durable chunk commit AFTER chunk bytes were verified and fsynced.
    /// Returns `(already_committed, total_committed_bytes)`.
    pub fn record_committed_chunk(
        &self,
        transfer_id: &str,
        chunk_index: u64,
        offset: u64,
        length: u32,
        sha256: &str,
    ) -> Result<(bool, u64)> {
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;

        let existing: Option<String> = tx
            .query_row(
                "SELECT sha256 FROM received_chunks WHERE transfer_id = ?1 AND chunk_index = ?2",
                params![transfer_id, chunk_index as i64],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(prev_sha) = existing {
            if prev_sha != sha256 {
                return Err(CoreError::ChunkConflict(format!(
                    "chunk {chunk_index} already committed with different digest"
                )));
            }
            let committed_bytes: i64 = tx.query_row(
                "SELECT committed_bytes FROM transfers WHERE transfer_id = ?1",
                params![transfer_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            return Ok((true, committed_bytes as u64));
        }

        tx.execute(
            "INSERT INTO received_chunks (transfer_id, chunk_index, offset, length, sha256, committed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                transfer_id,
                chunk_index as i64,
                offset as i64,
                i64::from(length),
                sha256,
                now,
            ],
        )?;

        let committed_bytes: i64 = tx.query_row(
            "SELECT committed_bytes + ?2 FROM transfers WHERE transfer_id = ?1",
            params![transfer_id, i64::from(length)],
            |r| r.get(0),
        )?;

        tx.execute(
            "UPDATE transfers SET committed_bytes = ?1, status = ?2, last_error = NULL, updated_at = ?3
             WHERE transfer_id = ?4",
            params![
                committed_bytes,
                TransferStatus::InProgress.as_str(),
                now,
                transfer_id,
            ],
        )?;
        tx.commit()?;
        Ok((false, committed_bytes as u64))
    }

    pub fn get_committed_chunks(&self, transfer_id: &str) -> Result<Vec<u64>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT chunk_index FROM received_chunks WHERE transfer_id = ?1 ORDER BY chunk_index ASC",
        )?;
        let rows = stmt.query_map(params![transfer_id], |r| Ok(r.get::<_, i64>(0)? as u64))?;
        let mut indices = Vec::new();
        for row in rows {
            indices.push(row?);
        }
        Ok(indices)
    }

    /// Return up to 3 representative committed chunk digests (first, middle, last)
    /// so a resuming sender can verify source-file stability even against silent mid-file edits.
    pub(crate) fn committed_hashes(&self, transfer_id: &str) -> Result<Vec<ChunkDigest>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT chunk_index, sha256 FROM received_chunks WHERE transfer_id = ?1 ORDER BY chunk_index ASC",
        )?;
        let all: Vec<ChunkDigest> = stmt
            .query_map(params![transfer_id], |r| {
                Ok(ChunkDigest {
                    chunk_index: r.get::<_, i64>(0)? as u64,
                    sha256: r.get(1)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(all)
    }

    pub fn get_sample_committed_hashes(&self, transfer_id: &str) -> Result<Vec<ChunkDigest>> {
        let all = self.committed_hashes(transfer_id)?;
        if all.len() <= 3 {
            return Ok(all);
        }
        Ok(vec![
            all[0].clone(),
            all[all.len() / 2].clone(),
            all[all.len() - 1].clone(),
        ])
    }

    pub fn set_candidate_final_path(&self, transfer_id: &str, candidate: &Path) -> Result<()> {
        let now = now_unix_secs();
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "UPDATE transfers SET candidate_final_path = ?1, updated_at = ?2 WHERE transfer_id = ?3",
            params![candidate.to_string_lossy().to_string(), now, transfer_id],
        )?;
        Ok(())
    }

    pub fn mark_completed(
        &self,
        transfer_id: &str,
        final_path: &Path,
        final_sha256: &str,
    ) -> Result<()> {
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;
        let marked = tx.execute(
            "UPDATE transfers
             SET status = ?1, final_path = ?2, final_sha256 = ?3, last_error = NULL, updated_at = ?4
             WHERE transfer_id = ?5 AND status!='completed'",
            params![
                TransferStatus::Completed.as_str(),
                final_path.to_string_lossy().to_string(),
                final_sha256,
                now,
                transfer_id,
            ],
        )?;
        tx.execute(
            "DELETE FROM owned_temp_files WHERE transfer_id = ?1",
            params![transfer_id],
        )?;
        tx.execute(
            "DELETE FROM part_identities WHERE transfer_id=?1",
            [transfer_id],
        )?;
        tx.execute(
            "DELETE FROM publication_log WHERE transfer_id=?1",
            [transfer_id],
        )?;
        if marked != 0 {
            let parent: Option<String> = tx
                .query_row(
                    "SELECT batch_id FROM batch_children WHERE transfer_id=?1",
                    [transfer_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = parent {
                Self::advance_batch(&tx, &id, 1, 0)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_status(
        &self,
        transfer_id: &str,
        status: TransferStatus,
        last_error: Option<&str>,
    ) -> Result<()> {
        let now = now_unix_secs();
        let mut conn = self.conn.lock().expect("sqlite mutex poisoned");
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "UPDATE transfers SET status = ?1, last_error = ?2, updated_at = ?3
             WHERE transfer_id = ?4 AND status NOT IN ('completed','rejected')",
            params![status.as_str(), last_error, now, transfer_id],
        )?;
        if changed == 0 {
            return Ok(());
        }
        // A member normally has no row of its own on screen. Change its
        // parent in the same transaction, keeping committed receipts intact.
        if matches!(
            status,
            TransferStatus::PausedInsufficientStorage
                | TransferStatus::PausedCancelled
                | TransferStatus::SourceChanged
                | TransferStatus::CorruptedTemp
        ) {
            let parent: Option<String> = tx
                .query_row(
                    "SELECT batch_id FROM batch_children WHERE transfer_id=?1",
                    [transfer_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = parent {
                Self::note_batch_problem(&tx, &id, status, last_error)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Safely remove a temporary file ONLY if it is confirmed owned by ZTransfer in SQLite
    /// AND resides strictly inside `.ztransfer-staging/`.
    pub fn safe_cleanup_temp_file(&self, transfer_id: &str, target_dir: &Path) -> Result<bool> {
        let owned_path: Option<String> = {
            let conn = self.conn.lock().expect("sqlite mutex poisoned");
            conn.query_row(
                "SELECT temp_path FROM owned_temp_files WHERE transfer_id = ?1",
                params![transfer_id],
                |r| r.get(0),
            )
            .optional()?
        };

        let Some(path_str) = owned_path else {
            return Ok(false);
        };
        let path = PathBuf::from(&path_str);
        if staging::validated_root(&path, transfer_id).ok() != Some(target_dir) {
            return Ok(false);
        }
        let Some(key) = self.part_key(transfer_id)? else {
            return Ok(false);
        };
        if !path.try_exists()? {
            return Ok(false);
        }
        let Ok(file) = crate::storage::existing_stage(&path) else {
            return Ok(false);
        };
        if crate::storage::file_key(&file)? != key {
            return Ok(false);
        }
        std::fs::remove_file(&path)?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM owned_temp_files WHERE transfer_id=?1",
            [transfer_id],
        )?;
        tx.execute(
            "DELETE FROM part_identities WHERE transfer_id=?1",
            [transfer_id],
        )?;
        tx.execute(
            "DELETE FROM received_chunks WHERE transfer_id=?1",
            [transfer_id],
        )?;
        tx.execute("UPDATE transfers SET committed_bytes=0, status='rejected',last_error='已取消并丢弃临时数据' WHERE transfer_id=?1 AND status!='completed'",[transfer_id])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn create_pull_offer(&self, offer: &PullOfferRecord) -> Result<()> {
        let now = now_unix_secs();
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "INSERT OR REPLACE INTO pull_offers (
                transfer_id, sender_fingerprint, receiver_fingerprint, source_path,
                relative_path, size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                head_sha256, tail_sha256, file_version_hash, expected_file_sha256,
                status, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16
             )",
            params![
                offer.transfer_id,
                offer.sender_fingerprint,
                offer.receiver_fingerprint,
                offer.source_path.to_string_lossy().to_string(),
                offer.manifest.relative_path,
                offer.manifest.size_bytes as i64,
                offer.manifest.mtime_unix_ns,
                offer.manifest.chunk_size as i64,
                offer.manifest.total_chunks as i64,
                offer.manifest.head_sha256,
                offer.manifest.tail_sha256,
                offer.manifest.file_version_hash,
                offer.expected_file_sha256,
                offer.status.as_str(),
                now,
                now,
            ],
        )?;
        Ok(())
    }

    pub fn get_pull_offer(&self, transfer_id: &str) -> Result<Option<PullOfferRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            "SELECT transfer_id, sender_fingerprint, receiver_fingerprint, source_path,
                    relative_path, size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                    head_sha256, tail_sha256, file_version_hash, expected_file_sha256, status
             FROM pull_offers WHERE transfer_id = ?1",
            params![transfer_id],
            Self::map_offer_row,
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn list_pull_offers_for_peer(&self, receiver_fp: &str) -> Result<Vec<PullOffer>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT transfer_id, sender_fingerprint, receiver_fingerprint, source_path,
                    relative_path, size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                    head_sha256, tail_sha256, file_version_hash, expected_file_sha256, status
             FROM pull_offers WHERE receiver_fingerprint = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![receiver_fp], Self::map_offer_row)?;
        let mut out = Vec::new();
        for r in rows {
            let rec = r?;
            out.push(PullOffer {
                transfer_id: rec.transfer_id,
                sender_fingerprint: rec.sender_fingerprint,
                receiver_fingerprint: rec.receiver_fingerprint,
                manifest: rec.manifest,
                expected_file_sha256: rec.expected_file_sha256,
                status: rec.status,
            });
        }
        Ok(out)
    }

    pub fn update_pull_offer_status(
        &self,
        transfer_id: &str,
        status: TransferStatus,
    ) -> Result<()> {
        let now = now_unix_secs();
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "UPDATE pull_offers SET status = ?1, updated_at = ?2 WHERE transfer_id = ?3",
            params![status.as_str(), now, transfer_id],
        )?;
        Ok(())
    }

    pub fn list_all_pull_offers(&self) -> Result<Vec<PullOfferRecord>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT transfer_id, sender_fingerprint, receiver_fingerprint, source_path,
                    relative_path, size_bytes, mtime_unix_ns, chunk_size, total_chunks,
                    head_sha256, tail_sha256, file_version_hash, expected_file_sha256, status
             FROM pull_offers WHERE NOT EXISTS(SELECT 1 FROM hidden_history WHERE kind='offer' AND item_id=transfer_id)
             ORDER BY created_at DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([], Self::map_offer_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(CoreError::from)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let now = now_unix_secs();
        let conn = self.conn.lock().expect("sqlite mutex poisoned");
        conn.execute(
            "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
        Ok(())
    }

    fn map_offer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PullOfferRecord> {
        let status_s: String = r.get(13)?;
        Ok(PullOfferRecord {
            transfer_id: r.get(0)?,
            sender_fingerprint: r.get(1)?,
            receiver_fingerprint: r.get(2)?,
            source_path: PathBuf::from(r.get::<_, String>(3)?),
            manifest: FileManifest {
                relative_path: r.get(4)?,
                size_bytes: r.get::<_, i64>(5)? as u64,
                mtime_unix_ns: r.get(6)?,
                chunk_size: r.get::<_, i64>(7)? as u32,
                total_chunks: r.get::<_, i64>(8)? as u64,
                head_sha256: r.get(9)?,
                tail_sha256: r.get(10)?,
                file_version_hash: r.get(11)?,
            },
            expected_file_sha256: r.get(12)?,
            status: TransferStatus::parse(&status_s).unwrap_or(TransferStatus::Proposed),
        })
    }
}

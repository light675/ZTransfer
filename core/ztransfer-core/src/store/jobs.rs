// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Local history is separate from wire receipts. Hiding a row must not make
//! an old, authenticated retry deliver another copy of the same file.
use super::*;

impl StateStore {
    pub(crate) fn begin_interactive_session(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM paired_peers WHERE trusted=0", [])?;
        conn.execute("UPDATE transfers SET status='paused_cancelled',last_error='等待发送方继续' WHERE status='in_progress'",[])?;
        conn.execute(
            "UPDATE batches SET status='paused_cancelled' WHERE status='in_progress'",
            [],
        )?;
        Ok(())
    }
    pub(crate) fn end_temporary_session(&self, peer: &str) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "DELETE FROM paired_peers WHERE trusted=0 AND peer_fingerprint=?1",
            [peer],
        )?;
        Ok(())
    }
    pub(crate) fn checkpoint_job(
        &self,
        id: &str,
        descriptor: Option<&str>,
        view: &str,
    ) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO outbound_jobs(job_id, descriptor, view_json, updated_at) VALUES (?1,?2,?3,?4)
             ON CONFLICT(job_id) DO UPDATE SET descriptor=excluded.descriptor,
                view_json=excluded.view_json,updated_at=excluded.updated_at",
             params![id,descriptor,view,now_unix_secs()])?;
        Ok(())
    }
    pub(crate) fn job(&self, id: &str) -> Result<Option<(Option<String>, String)>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT descriptor,view_json FROM outbound_jobs WHERE job_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
    pub(crate) fn active_descriptors(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT descriptor FROM outbound_jobs WHERE descriptor IS NOT NULL")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub(crate) fn job_views(&self) -> Result<Vec<(Option<String>, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT descriptor,view_json FROM outbound_jobs ORDER BY updated_at DESC,rowid DESC",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
    pub(crate) fn clear_history(&self) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM outbound_jobs WHERE descriptor IS NULL", [])?;
        for (kind, table, id) in [
            ("receive", "transfers", "transfer_id"),
            ("offer", "pull_offers", "transfer_id"),
            ("batch", "batches", "batch_id"),
        ] {
            tx.execute(&format!("INSERT OR IGNORE INTO hidden_history(kind,item_id) SELECT ?1,{id} FROM {table} WHERE (status IN ('completed','rejected') OR (status='source_changed' AND ?1='offer'))
                AND NOT EXISTS(SELECT 1 FROM receive_discards WHERE kind=?1 AND item_id={table}.{id} AND done=0)"),[kind])?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! One row per user choice. Individual child receipts stay in SQLite for
//! recovery and are never expanded into thousands of UI rows per poll.
use super::*;
pub(crate) struct Receipt {
    pub id: String,
    pub name: String,
    pub peer_name: Option<String>,
    pub committed: u64,
    pub total: u64,
    pub status: String,
    pub error: Option<String>,
    pub destination: Option<String>,
    pub updated: i64,
    pub is_folder: bool,
    pub upload: bool,
    pub files_done: u64,
    pub total_files: u64,
}

pub(crate) const RECENT: usize = 3;

// Select primary keys before joining to plans, peer names and child sums.
// Include every unfinished item, even an old interrupted cleanup whose
// underlying transfer is marked rejected. All identifiers here are literals.
fn source(folder: bool, compact: bool) -> String {
    let (table, id, kind, skip_children) = if folder {
        ("batches", "batch_id", "batch", "")
    } else {
        (
            "transfers",
            "transfer_id",
            "receive",
            "AND NOT EXISTS(SELECT 1 FROM batch_children c WHERE c.transfer_id=h.transfer_id)",
        )
    };
    if !compact {
        return table.into();
    }
    format!("(SELECT * FROM {table} WHERE rowid IN (
        SELECT rowid FROM {table} WHERE status NOT IN ('completed','rejected')
        UNION ALL
        SELECT rowid FROM {table} WHERE {id} IN (
            SELECT item_id FROM receive_discards WHERE kind='{kind}' AND done=0)
        UNION ALL
        SELECT chosen FROM (
          SELECT h.rowid AS chosen FROM {table} h
          WHERE h.status IN ('completed','rejected') {skip_children}
            AND NOT EXISTS(SELECT 1 FROM hidden_history x WHERE x.kind='{kind}' AND x.item_id=h.{id})
            AND NOT EXISTS(SELECT 1 FROM receive_discards d WHERE d.kind='{kind}' AND d.item_id=h.{id} AND d.done=0)
          ORDER BY h.updated_at DESC,h.{id} LIMIT {RECENT})
        ))")
}

impl StateStore {
    pub(crate) fn incoming_receipts(&self) -> Result<Vec<Receipt>> {
        self.selected_receipts(false)
    }

    pub(crate) fn selected_receipts(&self, compact: bool) -> Result<Vec<Receipt>> {
        let files = source(false, compact);
        let batches = source(true, compact);
        let conn = self.conn.lock().unwrap();
        let mut stmt=conn.prepare_cached(&format!("
          SELECT t.transfer_id,t.relative_path,p.display_name,t.committed_bytes,t.size_bytes,
                 CASE d.done WHEN 0 THEN 'cleanup_pending' WHEN 1 THEN 'cancelled' ELSE
                   CASE WHEN t.direction='upload' AND t.status='paused_cancelled'
                             AND t.last_error IS NOT NULL AND t.last_error NOT IN ('等待发送方继续','cancelled by peer')
                        THEN 'save_failed' ELSE t.status END END,
                 CASE WHEN d.done IS NULL THEN t.last_error END,t.final_path,t.updated_at,0,NULL,
                 t.direction='upload',0,0
            FROM {files} t LEFT JOIN paired_peers p ON p.peer_fingerprint=t.peer_fingerprint
            LEFT JOIN receive_discards d ON d.kind='receive' AND d.item_id=t.transfer_id
           WHERE NOT EXISTS (SELECT 1 FROM batch_children WHERE transfer_id=t.transfer_id)
             AND NOT EXISTS (SELECT 1 FROM hidden_history WHERE kind='receive' AND item_id=t.transfer_id)
          UNION ALL
          SELECT b.batch_id,COALESCE(b.resolved_root_folder,CASE WHEN b.total_files=0 THEN '空文件夹' ELSE b.total_files || ' 个文件' END),p.display_name,
                 CASE WHEN b.status='completed' THEN b.total_bytes ELSE bs.bytes_small+
                   COALESCE((SELECT SUM(t.committed_bytes) FROM batch_children bc
                    JOIN transfers t ON t.transfer_id=bc.transfer_id WHERE bc.batch_id=b.batch_id),0) END,
                 b.total_bytes,CASE d.done WHEN 0 THEN 'cleanup_pending' WHEN 1 THEN 'cancelled' ELSE
                    CASE WHEN b.status='paused_cancelled' AND bs.last_error IS NOT NULL
                         THEN 'save_failed' ELSE b.status END END,
                 CASE WHEN d.done IS NULL THEN bs.last_error END,bp.destination,b.updated_at,1,b.resolved_root_folder,1,bs.files_done,b.total_files
            FROM {batches} b JOIN batch_plans bp ON bp.batch_id=b.batch_id
            JOIN batch_stats bs ON bs.batch_id=b.batch_id LEFT JOIN paired_peers p ON p.peer_fingerprint=b.peer_fingerprint
            LEFT JOIN receive_discards d ON d.kind='batch' AND d.item_id=b.batch_id
           WHERE NOT EXISTS(SELECT 1 FROM hidden_history WHERE kind='batch' AND item_id=b.batch_id)
           ORDER BY 9 DESC,1"))?;
        let rows = stmt.query_map([], |r| {
            let status: String = r.get(5)?;
            let mut destination: Option<String> = r.get(7)?;
            let is_folder: bool = r.get(9)?;
            if is_folder {
                if status != "completed" {
                    destination = None;
                } else if let Some(root) = r.get::<_, Option<String>>(10)? {
                    destination = destination
                        .map(|d| Path::new(&d).join(root).to_string_lossy().into_owned());
                }
            }
            Ok(Receipt {
                id: r.get(0)?,
                name: r.get(1)?,
                peer_name: r.get(2)?,
                committed: r.get(3)?,
                total: r.get(4)?,
                status,
                error: r.get(6)?,
                destination,
                updated: r.get(8)?,
                is_folder,
                upload: r.get(11)?,
                files_done: r.get(12)?,
                total_files: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

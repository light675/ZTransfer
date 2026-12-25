// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * RelationalStore (SQLite) durable progress persistence on HarmonyOS NEXT.
 * Enforces the same write-ahead invariant as Rust `ztransfer-core`:
 * chunk bytes are written & fsynced BEFORE calling `recordCommittedChunk`.
 */
import { relationalStore } from '@kit.ArkData';
import { common } from '@kit.AbilityKit';
import { TransferStatus } from '../protocol/WireProtocol';

export interface StoredTransferSummary {
  transferId: string;
  relativePath: string;
  sizeBytes: number;
  committedBytes: number;
  status: TransferStatus;
  peerFingerprint: string;
}

export class ResumeStore {
  private rdb: relationalStore.RdbStore | undefined = undefined;

  async init(context: common.Context): Promise<void> {
    if (this.rdb) {
      return;
    }
    const cfg: relationalStore.StoreConfig = {
      name: 'ztransfer_state.db',
      securityLevel: relationalStore.SecurityLevel.S2
    };
    this.rdb = await relationalStore.getRdbStore(context, cfg);
    await this.rdb.executeSql(
      `CREATE TABLE IF NOT EXISTS transfers (
        transfer_id TEXT PRIMARY KEY,
        direction TEXT NOT NULL,
        peer_fingerprint TEXT NOT NULL,
        relative_path TEXT NOT NULL,
        size_bytes INTEGER NOT NULL,
        chunk_size INTEGER NOT NULL,
        total_chunks INTEGER NOT NULL,
        file_version_hash TEXT NOT NULL,
        status TEXT NOT NULL,
        committed_bytes INTEGER NOT NULL DEFAULT 0,
        temp_path TEXT NOT NULL,
        final_path TEXT,
        final_sha256 TEXT,
        updated_at INTEGER NOT NULL
      )`
    );
    await this.rdb.executeSql(
      `CREATE TABLE IF NOT EXISTS received_chunks (
        transfer_id TEXT NOT NULL,
        chunk_index INTEGER NOT NULL,
        offset INTEGER NOT NULL,
        length INTEGER NOT NULL,
        sha256 TEXT NOT NULL,
        PRIMARY KEY (transfer_id, chunk_index)
      )`
    );
  }

  async upsertTransfer(
    transferId: string,
    direction: string,
    peerFingerprint: string,
    relativePath: string,
    sizeBytes: number,
    chunkSize: number,
    totalChunks: number,
    fileVersionHash: string,
    status: TransferStatus,
    tempPath: string
  ): Promise<void> {
    if (!this.rdb) {
      throw new Error('ResumeStore not initialized');
    }
    const now = Math.floor(Date.now() / 1000);
    await this.rdb.executeSql(
      `INSERT OR REPLACE INTO transfers (
        transfer_id, direction, peer_fingerprint, relative_path,
        size_bytes, chunk_size, total_chunks, file_version_hash,
        status, committed_bytes, temp_path, updated_at
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, COALESCE((SELECT committed_bytes FROM transfers WHERE transfer_id = ?), 0), ?, ?)`,
      [
        transferId,
        direction,
        peerFingerprint,
        relativePath,
        sizeBytes,
        chunkSize,
        totalChunks,
        fileVersionHash,
        status,
        transferId,
        tempPath,
        now
      ]
    );
  }

  async recordCommittedChunk(
    transferId: string,
    chunkIndex: number,
    offset: number,
    length: number,
    sha256: string
  ): Promise<void> {
    if (!this.rdb) {
      throw new Error('ResumeStore not initialized');
    }
    this.rdb.beginTransaction();
    try {
      await this.rdb.executeSql(
        `INSERT OR IGNORE INTO received_chunks (transfer_id, chunk_index, offset, length, sha256)
         VALUES (?, ?, ?, ?, ?)`,
        [transferId, chunkIndex, offset, length, sha256]
      );
      await this.rdb.executeSql(
        `UPDATE transfers
         SET committed_bytes = (SELECT COALESCE(SUM(length), 0) FROM received_chunks WHERE transfer_id = ?),
             status = 'in_progress',
             updated_at = ?
         WHERE transfer_id = ?`,
        [transferId, Math.floor(Date.now() / 1000), transferId]
      );
      this.rdb.commit();
    } catch (err) {
      this.rdb.rollBack();
      throw new Error(`提交分块进度事务失败: ${String(err)}`);
    }
  }

  async getCommittedChunks(transferId: string): Promise<Set<number>> {
    if (!this.rdb) {
      throw new Error('ResumeStore not initialized');
    }
    const rs = await this.rdb.querySql(
      'SELECT chunk_index FROM received_chunks WHERE transfer_id = ? ORDER BY chunk_index ASC',
      [transferId]
    );
    const out = new Set<number>();
    try {
      while (rs.goToNextRow()) {
        out.add(rs.getLong(0));
      }
    } finally {
      rs.close();
    }
    return out;
  }

  async markCompleted(transferId: string, finalPath: string, finalSha256: string): Promise<void> {
    if (!this.rdb) {
      throw new Error('ResumeStore not initialized');
    }
    await this.rdb.executeSql(
      `UPDATE transfers SET status = 'completed', final_path = ?, final_sha256 = ?, updated_at = ?
       WHERE transfer_id = ?`,
      [finalPath, finalSha256, Math.floor(Date.now() / 1000), transferId]
    );
  }
}

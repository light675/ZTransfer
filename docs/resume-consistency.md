# ZTransfer Breakpoint Resume & Crash Consistency Rules

This document specifies the non-negotiable durability ordering, fault-injection points, and expected recovery states required by `AGENTS.md` §6 and §8.

## 1. Core Durability Ordering (Write-Ahead Rule)

A chunk is **NEVER** considered complete until ALL three steps finish in strict order:

1. **Verify**: Validate peer identity, authorization token, bounds (`offset == chunk_index * chunk_size`, `offset + length <= size_bytes`), and `SHA-256(bytes) == expected_chunk_sha256`.
2. **Persist Data**: Write `bytes` at `offset` in the ZTransfer-owned temp file, then execute `File::sync_data()` (or `sync_all()`).
3. **Commit Metadata**: Commit SQLite transaction (`PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;`) inserting into `received_chunks` and updating `transfers.committed_bytes`.
4. **Acknowledge**: Send HTTP 200 ACK back to sender.

Batch commits follow the exact same invariant: write all chunks in batch -> `sync_data()` on temp file -> single SQLite transaction recording those chunks -> ACK.

## 2. Finalization Ordering (Atomic Delivery Rule)

When `committed_chunks == total_chunks` (including `0` for empty files):

1. Verify temp file exact length equals `expected_size_bytes`.
2. Stream temp file in bounded buffers (never loading full file into RAM) to compute full-file `SHA-256`.
3. Verify `computed_sha256 == expected_file_sha256`. On mismatch, mark transfer `corrupted_temp` and DO NOT deliver.
4. Resolve safe destination path (rejecting traversal/symlink escapes, applying conflict policy `rename` by default — never silently overwriting).
5. `sync_all()` temp file -> atomically move into destination path (same-directory staging guarantees atomic POSIX `rename` / Windows move) -> `fsync` parent directory.
6. SQLite transaction updates transfer status to `completed`, stores `final_path` and `final_sha256`, removes temp-file ownership record.
7. Send HTTP 200 completion receipt.

## 3. Crash-Point & Expected Recovery Matrix

| Fault Injection Point | State at Crash | Expected State After Process Restart & Resume |
|---|---|---|
| `BeforeTempWrite` | No data written, DB has no chunk record | Chunk missing in DB -> sender transmits chunk cleanly |
| `AfterTempWriteBeforeFsync` | Data written to OS page cache only, DB has no chunk record | DB does NOT claim chunk complete -> sender retransmits chunk and overwrites cleanly |
| `AfterFsyncBeforeDbCommit` | Data synced to temp file, DB transaction NOT committed | DB does NOT claim chunk complete -> receiver requests chunk again; no unverified data assumed valid |
| `AfterDbCommitBeforeAck` | Data synced AND DB committed, HTTP ACK lost | Sender reconnects, queries `/status`, sees chunk IS committed -> **does NOT retransmit valid committed chunk** |
| `AfterFileCommitBeforeFinalizeDb` | Final file atomically placed at destination, DB still `in_progress` (temp file moved) | On finalize retry / restart: if temp file is gone, check recorded candidate final path & verify its size + SHA-256 -> if exact match, transition DB to `completed` **without creating duplicate file** |
| `AfterFinalizeDbBeforeAck` | Final file delivered AND DB is `completed`, completion receipt lost | Sender queries `/status` or retries `/finalize` -> receives idempotent `completed` receipt with `final_sha256` -> **zero duplicate output files, zero re-upload** |
| `SimulatedDiskFull` | Chunk write or preflight fails with `INSUFFICIENT_STORAGE` | Transfer transitions to `paused_insufficient_storage`; already committed chunks remain intact in DB/temp file; once space is freed, resume completes remaining chunks only |
| `SourceFileMutated` | Source file modified (size, mtime, head/tail hash, or committed sample chunk hash changed) | Sender halts old task with `SOURCE_FILE_CHANGED`; refuses to mix old and new content; receiver does NOT corrupt or complete with mixed versions |
| `CorruptedTempFile` | External corruption alters temp file before finalize | Final streaming SHA-256 check catches mismatch; returns `TEMP_FILE_CORRUPTED`; does NOT move corrupt file into destination; preserves recoverable error state |

## 4. Temp File Ownership & Safe Cleanup

- Every temporary file is created inside a dedicated staging directory `.ztransfer-staging/` (inside the target directory for atomic same-filesystem rename) with filename `.ztransfer.part.<transfer_id>`.
- Creation is recorded in SQLite table `owned_temp_files(transfer_id, temp_path, created_at)`.
- Cleanup operations ONLY delete files whose canonical path matches an entry in `owned_temp_files` AND resides inside `.ztransfer-staging/`. Arbitrary user files are never touched.

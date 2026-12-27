// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
use ztransfer_core::protocol::TransferStatus;

const ID: &str = "receipt-test";
fn specimen(path: &Path) -> UploadOptions {
    UploadOptions {
        transfer_id: ID.to_string(),
        source_path: path.to_owned(),
        relative_path: "receipt.bin".into(),
        chunk_size: 16 * 1024,
        conflict_policy: ConflictPolicy::Rename,
        token_ttl_secs: 300,
        max_retries: 0,
        cancel_flag: Arc::new(AtomicBool::new(false)),
        custom_chunk_order: Some(vec![0, 1]),
        override_auth_token: None,
        progress_cb: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn write_failure_interrupts_visible_row_without_forgetting_committed_chunks() {
    for point in [
        FaultPoint::BeforeTempWrite,
        FaultPoint::AfterTempWriteBeforeFsync,
        FaultPoint::AfterFsyncBeforeDbCommit,
        FaultPoint::AfterDbCommitBeforeAck,
    ] {
        let fi = FaultInjector::with_rule(FaultRule::new(point, Some(1), FaultAction::ReturnError));
        let (temp, _, _, store, server, client) =
            setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
        let path = temp.path().join("input.bin");
        let data = deterministic_bytes(25 * 1024, 19);
        std::fs::write(&path, &data).unwrap();
        let err = client.upload_file(specimen(&path)).await.unwrap_err();
        let record = store.get_transfer(ID).unwrap().unwrap();
        let lost_ack = point == FaultPoint::AfterDbCommitBeforeAck;
        if lost_ack {
            assert_eq!(record.status, TransferStatus::InProgress);
            assert_eq!(record.committed_bytes, data.len() as u64);
        } else {
            assert_eq!(
                record.status,
                TransferStatus::PausedCancelled,
                "{point:?} {err}"
            );
            assert!(record.last_error.as_deref().is_some_and(|s| !s.is_empty()));
            assert_eq!(record.committed_bytes, 16 * 1024);
        }
        let mut resume = specimen(&path);
        resume.custom_chunk_order = None;
        let result = client.upload_file(resume).await.unwrap();
        assert_eq!(result.chunks_transferred, u64::from(!lost_ack));
        assert_eq!(std::fs::read(result.final_path).unwrap(), data);
        server.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn write_failure_rollback_of_new_receipt_does_not_block_next_proposal() {
    let (temp, _, _, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let path = temp.path().join("input.bin");
    let data = deterministic_bytes(25 * 1024, 12);
    std::fs::write(&path, &data).unwrap();
    let sql = rusqlite::Connection::open(temp.path().join("server.db")).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER reject_receipt BEFORE INSERT ON part_identities
        BEGIN SELECT RAISE(ABORT, 'simulated failure'); END",
    )
    .unwrap();
    assert!(client.upload_file(specimen(&path)).await.is_err());
    assert!(store.get_transfer(ID).unwrap().is_none());
    assert!(!staging_temp_path(&temp.path().join("recv"), ID)
        .unwrap()
        .exists());
    sql.execute_batch("DROP TRIGGER reject_receipt").unwrap();
    let result = client.upload_file(specimen(&path)).await.unwrap();
    assert_eq!(std::fs::read(result.final_path).unwrap(), data);
    assert_eq!(
        store.get_transfer(ID).unwrap().unwrap().status,
        TransferStatus::Completed
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn write_failure_prior_to_first_sql_commit_never_adopts_an_existing_part() {
    let fi = FaultInjector::with_rule(FaultRule::new(
        FaultPoint::AfterFsyncBeforeDbCommit,
        Some(1),
        FaultAction::ReturnError,
    ));
    let (temp, _, _, store, server, client) = setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
    let path = temp.path().join("input.bin");
    let data = deterministic_bytes(25 * 1024, 88);
    std::fs::write(&path, &data).unwrap();
    let occupied = staging_temp_path(&temp.path().join("recv"), ID).unwrap();
    std::fs::write(&occupied, b"no ownership record").unwrap();
    assert!(client.upload_file(specimen(&path)).await.is_err());
    let rec = store.get_transfer(ID).unwrap().unwrap();
    assert_eq!(rec.committed_bytes, 16384);
    assert_ne!(occupied, Path::new(&rec.temp_path));
    let mut retry = specimen(&path);
    retry.custom_chunk_order = None;
    let result = client.upload_file(retry).await.unwrap();
    assert_eq!(result.chunks_transferred, 1);
    assert_eq!(std::fs::read(result.final_path).unwrap(), data);
    assert_eq!(std::fs::read(&occupied).unwrap(), b"no ownership record");
    assert!(!Path::new(&rec.temp_path).exists());
    server.shutdown().await;
}

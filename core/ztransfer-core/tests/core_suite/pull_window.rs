// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use std::sync::atomic::Ordering;
use ztransfer_core::client::PullOptions;
use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
use ztransfer_core::protocol::TransferStatus;
use ztransfer_core::store::PullOfferRecord;

async fn run_window(cancel: bool) {
    const MIB: usize = 1024 * 1024;
    const ID: &str = "read-ahead";
    let (temp, from, to, remote, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let local = StateStore::open(&temp.path().join("receiver.db")).unwrap();
    let source = temp.path().join("offer.txt");
    // Deliberately non-uniform data, including a short last chunk.
    let mut bytes = vec![b'A'; 32 * MIB + 57];
    for (i, chunk) in bytes.chunks_mut(MIB).enumerate() {
        chunk[0] = i as u8;
    }
    std::fs::write(&source, &bytes).unwrap();
    let hash = sha256_bytes(&bytes);
    drop(bytes);
    remote
        .create_pull_offer(&PullOfferRecord {
            transfer_id: ID.into(),
            sender_fingerprint: from.fingerprint,
            receiver_fingerprint: to.fingerprint,
            manifest: build_file_manifest(&source, "result.txt", (4 * MIB) as u32).unwrap(),
            source_path: source,
            expected_file_sha256: hash.clone(),
            status: TransferStatus::Proposed,
        })
        .unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let mut opts = PullOptions {
        transfer_id: ID.into(),
        receive_dir: temp.path().join("receive"),
        conflict_policy: ConflictPolicy::Rename,
        token_ttl_secs: 300,
        max_retries: 0,
        cancel_flag: flag.clone(),
        fault_injector: FaultInjector::none(),
        progress_cb: None,
    };
    if cancel {
        opts.progress_cb = Some(Arc::new(move |p| {
            if p.committed_bytes >= 4 * MIB as u64 {
                flag.store(true, Ordering::Release);
            }
        }));
    } else {
        opts.fault_injector = FaultInjector::with_rule(FaultRule::new(
            FaultPoint::AfterFsyncBeforeDbCommit,
            Some(1),
            FaultAction::ReturnError,
        ));
    }
    let err = client.pull_file(&local, opts.clone()).await.unwrap_err();
    assert_eq!(matches!(err, CoreError::Cancelled), cancel);
    let first = local.get_transfer(ID).unwrap().unwrap();
    assert_eq!(first.status, TransferStatus::PausedCancelled);
    assert_eq!(first.committed_bytes, 4 * MIB as u64);
    assert_eq!(local.get_committed_chunks(ID).unwrap(), vec![0]);
    assert!(!opts.receive_dir.join("result.txt").exists());
    opts.progress_cb = None;
    opts.cancel_flag.store(false, Ordering::Release);
    let next = client.pull_file(&local, opts).await.unwrap();
    assert_eq!(next.chunks_transferred, 8);
    assert_eq!(next.chunks_skipped_committed, 1);
    assert_eq!(next.final_sha256, hash);
    assert_eq!(
        compute_file_sha256(Path::new(&next.final_path)).unwrap().1,
        hash
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn pull_window_cancel_only_counts_delivered_progress() {
    run_window(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn pull_window_failed_commit_stops_all_following_writes() {
    run_window(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pulls_deliver_once_and_share_the_durable_result() {
    let (tmp, from, to, remote, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let receiver = StateStore::open(&tmp.path().join("receiver.sqlite")).unwrap();
    let source = tmp.path().join("same.bin");
    std::fs::write(&source, vec![67; 256 * 1024 + 3]).unwrap();
    remote
        .create_pull_offer(&PullOfferRecord {
            transfer_id: "same".into(),
            sender_fingerprint: from.fingerprint,
            receiver_fingerprint: to.fingerprint,
            manifest: build_file_manifest(&source, "result.bin", 16384).unwrap(),
            expected_file_sha256: compute_file_sha256(&source).unwrap().1,
            source_path: source,
            status: TransferStatus::Proposed,
        })
        .unwrap();
    let dest = tmp.path().join("out");
    let opts = PullOptions {
        transfer_id: "same".into(),
        receive_dir: dest.clone(),
        conflict_policy: ConflictPolicy::Rename,
        token_ttl_secs: 300,
        max_retries: 0,
        cancel_flag: Arc::new(AtomicBool::new(false)),
        fault_injector: FaultInjector::none(),
        progress_cb: None,
    };
    let (a, b) = tokio::join!(
        client.pull_file(&receiver, opts.clone()),
        client.pull_file(&receiver, opts)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.final_path, b.final_path);
    assert_eq!(a.final_sha256, b.final_sha256);
    assert_ne!(a.already_completed, b.already_completed);
    assert_eq!(
        std::fs::read_dir(dest)
            .unwrap()
            .filter(|item| item.as_ref().unwrap().file_type().unwrap().is_file())
            .count(),
        1
    );
    server.shutdown().await;
}

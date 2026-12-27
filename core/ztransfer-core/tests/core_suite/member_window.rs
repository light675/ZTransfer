// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use std::sync::Mutex;
use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
use ztransfer_core::protocol::TransferStatus;

const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn pause_between_pairs_then_resume_preserves_members_and_parent_progress() {
    let (tmp, _, _, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let dir = tmp.path().join("album");
    std::fs::create_dir(&dir).unwrap();
    let mut names = Vec::new();
    for (i, n) in [MIB, MIB + 1, 2 * MIB, 3 * MIB, MIB + 517]
        .into_iter()
        .enumerate()
    {
        let name = format!("photo-{i}.jpg");
        std::fs::write(dir.join(&name), deterministic_bytes(n, i as u8 + 9)).unwrap();
        names.push(name);
    }
    let id = "upload-album";
    let input = [dir.clone()];
    let flag = Arc::new(AtomicBool::new(false));
    let stop = flag.clone();
    let pause = client.upload_paths(
        id.into(),
        &input,
        DEFAULT_CHUNK_SIZE,
        ConflictPolicy::Rename,
        flag,
        Some(Arc::new(move |_| {
            stop.store(true, std::sync::atomic::Ordering::Release);
        })),
    );
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(15), pause)
            .await
            .unwrap(),
        Err(CoreError::Cancelled)
    ));
    assert_eq!(
        store.get_batch(id).unwrap().unwrap().status,
        TransferStatus::PausedCancelled
    );
    let path = tmp.path().join("recv/album");
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 2);
    let history = Arc::new(Mutex::new(Vec::new()));
    let values = history.clone();
    let summary = client
        .upload_paths(
            id.into(),
            &input,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            Default::default(),
            Some(Arc::new(move |p| {
                assert_eq!(p.transfer_id, id);
                assert!(p.committed_bytes <= p.total_bytes);
                values.lock().unwrap().push(p.committed_bytes);
            })),
        )
        .await
        .unwrap();
    assert_eq!(summary.large_files_sent, names.len());
    let values = history.lock().unwrap().clone();
    assert_eq!(values.last(), Some(&summary.total_bytes));
    assert!(values.windows(2).all(|v| v[0] <= v[1]));
    assert_eq!(
        store.get_batch(id).unwrap().unwrap().status,
        TransferStatus::Completed
    );
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), names.len());
    for name in names {
        assert_eq!(
            compute_file_sha256(&dir.join(&name)).unwrap(),
            compute_file_sha256(&path.join(name)).unwrap()
        );
    }
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn failed_member_unblocks_sibling_without_losing_storage_error_or_duplicating() {
    for point in [None, Some(0)] {
        let fi = FaultInjector::with_rule(FaultRule::new(
            FaultPoint::SimulatedDiskFull,
            point,
            FaultAction::ReturnError,
        ));
        let (tmp, _, _, store, server, client) =
            setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
        let folder = tmp.path().join("two");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("one.jpg"), vec![21; MIB + 123]).unwrap();
        std::fs::write(folder.join("two.jpg"), vec![33; MIB + 213]).unwrap();
        let input = [folder.clone()];
        let id = "no-room";
        let send = || {
            client.upload_paths(
                id.into(),
                &input,
                DEFAULT_CHUNK_SIZE,
                ConflictPolicy::Rename,
                Default::default(),
                None,
            )
        };
        let failure = tokio::time::timeout(std::time::Duration::from_secs(15), send())
            .await
            .unwrap();
        assert!(
            matches!(failure, Err(CoreError::InsufficientStorage { .. })),
            "{failure:?}"
        );
        assert_eq!(
            store.get_batch(id).unwrap().unwrap().status,
            TransferStatus::PausedInsufficientStorage
        );
        send().await.unwrap();
        assert_eq!(
            store.get_batch(id).unwrap().unwrap().status,
            TransferStatus::Completed
        );
        let saved = tmp.path().join("recv/two");
        assert_eq!(std::fs::read_dir(&saved).unwrap().count(), 2);
        for name in ["one.jpg", "two.jpg"] {
            assert_eq!(
                compute_file_sha256(&folder.join(name)).unwrap(),
                compute_file_sha256(&saved.join(name)).unwrap()
            );
        }
        server.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn odd_runs_surrounding_a_multichunk_file_can_pause_resume_and_replay() {
    let (tmp, _, _, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let dir = tmp.path().join("mixed");
    std::fs::create_dir(&dir).unwrap();
    let sizes = [1, 2, 3, 2, 4, 9, 1, 3, 2];
    let mut names = Vec::new();
    for (i, n) in sizes.into_iter().enumerate() {
        let name = format!("part-{i}.bin");
        std::fs::write(dir.join(&name), deterministic_bytes(n * MIB, i as u8 + 1)).unwrap();
        names.push(name);
    }
    let id = "mixed-runs";
    let input = [dir.clone()];
    let dest = tmp.path().join("recv/mixed");
    let total = (sizes.iter().sum::<usize>() * MIB) as u64;
    let limit = std::time::Duration::from_secs(25);
    for run in 0..3 {
        let history = Arc::new(Mutex::new(Vec::new()));
        let log = history.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = flag.clone();
        let task = client.upload_paths(
            id.into(),
            &input,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            flag,
            Some(Arc::new(move |p| {
                assert_eq!(p.transfer_id, id);
                assert_eq!(p.total_bytes, total);
                assert!(p.committed_bytes <= total);
                log.lock().unwrap().push(p.committed_bytes);
                if run == 0 && p.committed_bytes >= (8 * MIB) as u64 {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                }
            })),
        );
        let result = tokio::time::timeout(limit, task).await.unwrap();
        let observed = history.lock().unwrap().clone();
        assert!(observed.windows(2).all(|v| v[0] <= v[1]), "{observed:?}");
        let status = store.get_batch(id).unwrap().unwrap().status;
        if run == 0 {
            assert!(matches!(result, Err(CoreError::Cancelled)), "{result:?}");
            assert_eq!(status, TransferStatus::PausedCancelled);
            assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 4);
        } else {
            let summary = result.unwrap();
            assert_eq!(summary.total_bytes, total);
            assert_eq!(summary.large_files_sent, names.len());
            assert_eq!(observed.last(), Some(&total));
            assert_eq!(status, TransferStatus::Completed);
            assert_eq!(std::fs::read_dir(&dest).unwrap().count(), names.len());
            for name in &names {
                assert_eq!(
                    compute_file_sha256(&dir.join(name)).unwrap(),
                    compute_file_sha256(&dest.join(name)).unwrap()
                );
            }
        }
    }
    assert!(!tmp.path().join("recv/mixed (1)").exists());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn changed_later_member_blocks_publication_of_its_successor() {
    let (tmp, _, _, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let dir = tmp.path().join("versions");
    std::fs::create_dir(&dir).unwrap();
    for i in 0..7 {
        std::fs::write(dir.join(format!("f{i}.jpg")), vec![i; MIB + 17]).unwrap();
    }
    let id = "change-ahead";
    let edit = dir.join("f4.jpg");
    let flag = Arc::new(AtomicBool::new(false));
    let changed = flag.clone();
    let inputs = [dir.clone()];
    let send = client.upload_paths(
        id.into(),
        &inputs,
        DEFAULT_CHUNK_SIZE,
        ConflictPolicy::Rename,
        Default::default(),
        Some(Arc::new(move |p| {
            if p.committed_bytes > 0 && !flag.swap(true, std::sync::atomic::Ordering::AcqRel) {
                // The plan already includes the original size. A producer
                // changes a member beyond either in-flight slot.
                std::fs::write(&edit, vec![50; MIB + 18]).unwrap();
            }
        })),
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(15), send)
        .await
        .unwrap();
    assert!(changed.load(std::sync::atomic::Ordering::Acquire));
    assert!(
        matches!(result, Err(CoreError::SourceFileChanged(_))),
        "{result:?}"
    );
    assert_eq!(
        store.get_batch(id).unwrap().unwrap().status.as_str(),
        "source_changed"
    );
    let dest = tmp.path().join("recv/versions");
    for i in [0, 1] {
        let name = format!("f{i}.jpg");
        assert_eq!(
            compute_file_sha256(&dir.join(&name)).unwrap(),
            compute_file_sha256(&dest.join(name)).unwrap()
        );
    }
    for i in 4..7 {
        assert!(!dest.join(format!("f{i}.jpg")).exists());
    }
    server.shutdown().await;
}

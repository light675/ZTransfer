// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use std::sync::atomic::Ordering;
use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};

fn options(path: &Path) -> UploadOptions {
    UploadOptions {
        transfer_id: "changed-source".into(),
        source_path: path.to_owned(),
        relative_path: "test.jpg".into(),
        chunk_size: 1024 * 1024,
        conflict_policy: ConflictPolicy::Rename,
        token_ttl_secs: 300,
        max_retries: 0,
        cancel_flag: Default::default(),
        custom_chunk_order: None,
        override_auth_token: None,
        progress_cb: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn last_ack_cannot_publish_a_changed_source_even_if_mtime_is_restored() {
    for resume in [false, true] {
        let fi = if resume {
            FaultInjector::with_rule(FaultRule::new(
                FaultPoint::BeforeTempWrite,
                Some(2),
                FaultAction::ReturnError,
            ))
        } else {
            FaultInjector::none()
        };
        let (dir, _, _, store, server, client) =
            setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
        let path = dir.path().join("source.jpg");
        std::fs::write(&path, vec![5; 4 * 1024 * 1024 + 1]).unwrap();
        let mut opts = options(&path);
        if resume {
            client.upload_file(opts.clone()).await.unwrap_err();
        }
        let changed = Arc::new(AtomicBool::new(false));
        let fired = changed.clone();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        opts.progress_cb = Some(Arc::new(move |p| {
            if p.committed_bytes == p.total_bytes && !fired.swap(true, Ordering::SeqCst) {
                let file = OpenOptions::new().write(true).open(&path).unwrap();
                write_all_at(&file, 1536 * 1024, &[7; 128]).unwrap();
                file.set_modified(modified).unwrap();
                file.sync_all().unwrap();
            }
        }));
        let result = client.upload_file(opts).await;
        assert!(changed.load(Ordering::SeqCst));
        assert!(
            matches!(result, Err(CoreError::SourceFileChanged(_))),
            "resume={resume}: {result:?}"
        );
        assert!(!dir.path().join("recv/test.jpg").exists());
        let received = store.get_transfer("changed-source").unwrap().unwrap();
        assert_eq!(received.status.as_str(), "source_changed");
        assert_eq!(received.committed_bytes, received.manifest.size_bytes);
        assert!(received.last_error.is_some());
        server.shutdown().await;
    }
}

#[tokio::test]
async fn noncontiguous_receipts_still_skip_exactly_the_saved_chunks() {
    let (dir, _, _, _, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let path = dir.path().join("source.jpg");
    let data = vec![4; 4 * 1024 * 1024 + 10];
    std::fs::write(&path, &data).unwrap();
    let mut opts = options(&path);
    opts.custom_chunk_order = Some(vec![2, 0, 4]);
    client.upload_file(opts.clone()).await.unwrap_err();
    opts.custom_chunk_order = None;
    let result = client.upload_file(opts).await.unwrap();
    assert_eq!(result.chunks_skipped_committed, 3);
    assert_eq!(result.chunks_transferred, 2);
    assert_eq!(result.final_sha256, sha256_bytes(&data));
    assert_eq!(std::fs::read(result.final_path).unwrap(), data);
    server.shutdown().await;
}

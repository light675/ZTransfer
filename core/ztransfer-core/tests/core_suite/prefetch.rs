// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use std::sync::atomic::Ordering;

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn prefetch_is_not_a_receipt_and_respects_pause_or_a_changed_source() {
    for mutate in [false, true] {
        let (tmp, _, _, store, server, client) =
            setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::default()).await;
        let file_size = 960 * 1024;
        let inputs: Vec<_> = (0..9u8)
            .map(|n| {
                let name = tmp.path().join(format!("member-{n}.bin"));
                std::fs::write(&name, vec![n; file_size]).unwrap();
                name
            })
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let trip = stop.clone();
        let last = inputs[8].clone();
        let result = client
            .upload_paths(
                "prefetch".into(),
                &inputs,
                DEFAULT_CHUNK_SIZE,
                ConflictPolicy::Rename,
                stop,
                Some(Arc::new(move |p| {
                    assert_eq!(p.committed_bytes, 8 * file_size as u64);
                    if mutate {
                        std::fs::write(&last, b"changed while previous bundle was publishing")
                            .unwrap();
                    } else {
                        trip.store(true, Ordering::Release);
                    }
                })),
            )
            .await;
        if mutate {
            assert!(
                matches!(result, Err(CoreError::SourceFileChanged(_))),
                "{result:?}"
            );
        } else {
            assert!(matches!(result, Err(CoreError::Cancelled)), "{result:?}");
        }
        let row = store.get_batch("prefetch").unwrap().unwrap();
        assert_eq!(
            row.status.as_str(),
            if mutate {
                "source_changed"
            } else {
                "paused_cancelled"
            }
        );
        assert_eq!(store.get_committed_bundles("prefetch").unwrap(), [0]);
        let out = tmp.path().join("recv");
        assert!(!out.join("member-8.bin").exists());
        if !mutate {
            let final_state = client
                .upload_paths(
                    "prefetch".into(),
                    &inputs,
                    DEFAULT_CHUNK_SIZE,
                    ConflictPolicy::Rename,
                    Arc::new(AtomicBool::new(false)),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(final_state.small_bundles_sent, 1);
            assert_eq!(store.get_committed_bundles("prefetch").unwrap(), [0, 1]);
            for source in &inputs {
                assert_eq!(
                    compute_file_sha256(source).unwrap(),
                    compute_file_sha256(&out.join(source.file_name().unwrap())).unwrap()
                );
            }
        }
        server.shutdown().await;
    }
}

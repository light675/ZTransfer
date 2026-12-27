// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use ztransfer_core::compression::scan_transfer_inputs;
use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};

#[test]
fn multiple_roots_assign_distinct_stable_names_before_sending() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let a = root.join("one/Photos");
    let b = root.join("two/photos");
    let c = root.join("three/Photos (1)");
    for folder in [&a, &b, &c] {
        std::fs::create_dir_all(folder.join("empty")).unwrap();
        std::fs::write(folder.join("same.txt"), "x").unwrap();
    }
    let paths = [a, b, c];
    let first = scan_transfer_inputs(&paths).unwrap();
    let again = scan_transfer_inputs(&paths).unwrap();
    assert_eq!(first.total_files, 3);
    assert_eq!(
        first.empty_dirs,
        ["Photos/empty", "photos (2)/empty", "Photos (1)/empty"]
    );
    assert_eq!(first.empty_dirs, again.empty_dirs);
    let names: Vec<_> = first
        .small_file_bundles
        .iter()
        .flatten()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Photos/same.txt",
            "photos (2)/same.txt",
            "Photos (1)/same.txt"
        ]
    );
}

#[test]
fn multiple_roots_never_treat_a_regular_file_as_an_empty_folder() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("exists"), "leave me").unwrap();
    assert!(ztransfer_core::path_safety::create_safe_empty_dir(tmp.path(), "exists").is_err());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("exists")).unwrap(),
        "leave me"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn multiple_roots_reuse_renamed_directories_after_resume_without_merging() {
    let fi = FaultInjector::with_rule(FaultRule::new(
        FaultPoint::SimulatedDiskFull,
        Some(0),
        FaultAction::ReturnError,
    ));
    let (tmp, _, _, store, server, client) = setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
    let root = tmp.path();
    let a = root.join("album");
    let b = root.join("other");
    let dest = root.join("recv");
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir.join("empty")).unwrap();
    }
    std::fs::write(a.join("small.txt"), "test").unwrap();
    let media = vec![12; 1024 * 1024 + 19];
    std::fs::write(a.join("big.bin"), &media).unwrap();
    std::fs::write(b.join("small.txt"), "value").unwrap();
    std::fs::create_dir_all(dest.join("album")).unwrap();
    std::fs::write(dest.join("album/previous"), "old").unwrap();
    std::fs::write(dest.join("other"), "regular").unwrap();
    let paths = [a, b];
    let progress = Arc::new(std::sync::Mutex::new(Vec::new()));
    let send = || {
        client.upload_paths(
            "many-folders".into(),
            &paths,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            Some(Arc::new({
                let progress = progress.clone();
                move |p| progress.lock().unwrap().push(p)
            })),
        )
    };
    let err = send().await.unwrap_err();
    assert!(
        matches!(err, CoreError::InsufficientStorage { .. }),
        "{err}"
    );
    assert_eq!(store.get_committed_bundles("many-folders").unwrap(), [0]);
    progress.lock().unwrap().clear();
    let result = send().await.unwrap();
    assert_eq!(result.small_bundles_sent, 0);
    {
        let events = progress.lock().unwrap();
        assert_eq!(events[0].committed_bytes, 9);
        assert_eq!(events[0].bytes_per_sec, 0.0);
        assert!(events[0].eta_seconds.is_none());
        assert_eq!(
            events.last().unwrap().committed_bytes,
            media.len() as u64 + 9
        );
        assert!(events
            .windows(2)
            .all(|rows| rows[0].committed_bytes <= rows[1].committed_bytes));
    }
    assert_eq!(
        std::fs::read_to_string(dest.join("album/previous")).unwrap(),
        "old"
    );
    assert_eq!(std::fs::read_dir(dest.join("album")).unwrap().count(), 1);
    assert_eq!(
        std::fs::read(dest.join("album (1)/big.bin")).unwrap(),
        media
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("album (1)/small.txt")).unwrap(),
        "test"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("other")).unwrap(),
        "regular"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("other (1)/small.txt")).unwrap(),
        "value"
    );
    assert!(dest.join("album (1)/empty").is_dir());
    assert!(dest.join("other (1)/empty").is_dir());
    assert!(!dest.join("album (2)").exists());
    server.shutdown().await;
}

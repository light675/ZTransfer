// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverse_window_transfers_large_file_with_no_receiver_route() {
    use std::io::Write;
    use ztransfer_core::storage::compute_file_sha256;
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    let ready = wait_for(&b, |s| {
        s.connected_peers
            .iter()
            .any(|p| p.reverse && p.return_channels == 2)
    })
    .await;
    assert_eq!(ready.connected_peers.len(), 1);
    let src = tmp.path().join("window.mp4");
    let mut out = std::fs::File::create(&src).unwrap();
    for i in 0..41u8 {
        out.write_all(&vec![i; 1024 * 1024]).unwrap();
    }
    drop(out);
    let digest = compute_file_sha256(&src).unwrap();
    let id = b
        .start_send_paths(
            "127.0.0.1".into(),
            0,
            "A".into(),
            Some(a.identity.fingerprint.clone()),
            vec![src],
            true,
        )
        .unwrap();
    let consent = wait_for(&a, |s| !s.pending_incoming_transfers.is_empty()).await;
    a.decide_incoming_transfer(&consent.pending_incoming_transfers[0].request_id, true);
    timeout(Duration::from_secs(25), async {
        let mut previous = 0;
        loop {
            let snap = b.state_snapshot();
            let job = snap.transfers.iter().find(|t| t.transfer_id == id).unwrap();
            assert!(job.committed_bytes >= previous);
            previous = job.committed_bytes;
            assert!(job.committed_bytes <= digest.0);
            assert!(
                !job.can_resume && job.last_error.is_none(),
                "{:?}",
                job.last_error
            );
            if job.status == "completed" {
                assert_eq!(job.committed_bytes, digest.0);
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        compute_file_sha256(&tmp.path().join("in-A/window.mp4")).unwrap(),
        digest
    );
    assert_eq!(
        a.state_snapshot()
            .transfers
            .iter()
            .filter(|t| t.transfer_id == id)
            .count(),
        1
    );
    a.disconnect_peer(&b.identity.fingerprint);
    wait_for(&b, |s| s.connected_peers.is_empty()).await;
    a.shutdown().await;
    b.shutdown().await;
}

async fn reverse_sender(tmp: &Path) -> (Node, Node) {
    let device = node(tmp, "Phone").await;
    let desktop = node(tmp, "Desktop").await;
    device
        .connect_via_qr(&local_qr(&desktop), vec![], true)
        .await
        .unwrap();
    wait_for(&desktop, |s| {
        s.connected_peers
            .iter()
            .any(|p| p.reverse && p.return_channels == 2)
    })
    .await;
    (desktop, device)
}

fn via_return(sender: &Node, receiver: &Node, file: PathBuf) -> String {
    sender
        .start_send_paths(
            "127.0.0.1".into(),
            0,
            "Phone".into(),
            Some(receiver.identity.fingerprint.clone()),
            vec![file],
            true,
        )
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reverse_pause_drains_pending_writes_and_resumes_on_the_same_link() {
    use ztransfer_core::storage::compute_file_sha256;
    let tmp = TempDir::new().unwrap();
    let (sender, receiver) = reverse_sender(tmp.path()).await;
    let file = tmp.path().join("large.mp4");
    std::fs::File::create(&file)
        .unwrap()
        .set_len(72 * 1024 * 1024)
        .unwrap();
    let id = via_return(&sender, &receiver, file.clone());
    let consent = wait_for(&receiver, |s| !s.pending_incoming_transfers.is_empty()).await;
    receiver.decide_incoming_transfer(&consent.pending_incoming_transfers[0].request_id, true);
    wait_for(&sender, |s| {
        s.transfers[0].committed_bytes > 0 && s.transfers[0].status == "in_progress"
    })
    .await;
    sender.pause_transfer(&id).unwrap();
    let snap = wait_for(&sender, |s| s.transfers[0].status == "paused").await;
    assert!(snap.transfers[0].can_resume);
    assert_eq!(
        snap.connected_peers.first().map(|p| p.return_channels),
        Some(2)
    );
    let rx = wait_for(&receiver, |s| {
        s.transfers
            .iter()
            .any(|t| t.transfer_id == id && t.status == "paused_cancelled")
    })
    .await;
    let before = rx.transfers[0].committed_bytes;
    assert_eq!(before, snap.transfers[0].committed_bytes);
    assert!(before > 0 && before < 72 * 1024 * 1024);
    sender.resume_transfer(&id).unwrap();
    timeout(Duration::from_secs(35), async {
        loop {
            let snap = sender.state_snapshot();
            let v = &snap.transfers[0];
            assert!(v.last_error.is_none(), "{:?}", v.last_error);
            if v.status == "completed" {
                assert_eq!(v.resumed_bytes, before);
                assert_eq!(v.payload_bytes, v.total_bytes - before);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        compute_file_sha256(&file).unwrap(),
        compute_file_sha256(&tmp.path().join("in-Phone/large.mp4")).unwrap()
    );
    assert!(receiver
        .state_snapshot()
        .pending_incoming_transfers
        .is_empty());
    receiver.shutdown().await;
    sender.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn reverse_pause_withdraws_a_pending_question_without_losing_a_socket() {
    let tmp = TempDir::new().unwrap();
    let (sender, receiver) = reverse_sender(tmp.path()).await;
    for (name, bytes) in [("small.txt", 15), ("movie.mp4", 2 * 1024 * 1024)] {
        let file = tmp.path().join(name);
        std::fs::File::create(&file)
            .unwrap()
            .set_len(bytes)
            .unwrap();
        let id = via_return(&sender, &receiver, file);
        let old = wait_for(&receiver, |s| s.pending_incoming_transfers.len() == 1).await;
        sender.pause_transfer(&id).unwrap();
        let snap = wait_for(&sender, |s| {
            s.transfers
                .iter()
                .any(|v| v.transfer_id == id && v.status == "paused")
        })
        .await;
        assert_eq!(
            snap.connected_peers.first().map(|p| p.return_channels),
            Some(2)
        );
        wait_for(&receiver, |s| s.pending_incoming_transfers.is_empty()).await;
        sender.resume_transfer(&id).unwrap();
        let live = wait_for(&receiver, |s| s.pending_incoming_transfers.len() == 1).await;
        assert_ne!(
            old.pending_incoming_transfers[0].request_id,
            live.pending_incoming_transfers[0].request_id
        );
        receiver.decide_incoming_transfer(&old.pending_incoming_transfers[0].request_id, true);
        assert_eq!(
            receiver.state_snapshot().pending_incoming_transfers.len(),
            1
        );
        sender.cancel_transfer(&id);
        let cancelled = wait_for(&sender, |s| {
            s.transfers
                .iter()
                .any(|v| v.transfer_id == id && v.status == "cancelled")
        })
        .await;
        assert_eq!(
            cancelled.connected_peers.first().map(|p| p.return_channels),
            Some(2)
        );
        wait_for(&receiver, |s| s.pending_incoming_transfers.is_empty()).await;
        assert!(!tmp.path().join("in-Phone").join(name).exists());
    }
    receiver.shutdown().await;
    sender.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_question_per_return_peer_leaves_the_other_device_runnable() {
    let tmp = TempDir::new().unwrap();
    let (sender, receiver) = reverse_sender(tmp.path()).await;
    let other = node(tmp.path(), "Other").await;
    other
        .connect_via_qr(&local_qr(&sender), vec![], true)
        .await
        .unwrap();
    wait_for(&sender, |s| s.connected_peers.len() == 2).await;
    let file = tmp.path().join("repeat.txt");
    std::fs::write(&file, "one selection").unwrap();
    let first = via_return(&sender, &receiver, file.clone());
    let req = wait_for(&receiver, |s| s.pending_incoming_transfers.len() == 1).await;
    let second = via_return(&sender, &receiver, file.clone());
    sleep(Duration::from_millis(150)).await;
    assert_eq!(
        receiver.state_snapshot().pending_incoming_transfers.len(),
        1
    );
    let third = via_return(&sender, &other, file);
    let third_req = wait_for(&other, |s| s.pending_incoming_transfers.len() == 1).await;
    other.decide_incoming_transfer(&third_req.pending_incoming_transfers[0].request_id, true);
    wait_for(&sender, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == third && v.status == "completed")
    })
    .await;
    assert_eq!(
        receiver.state_snapshot().pending_incoming_transfers[0].request_id,
        req.pending_incoming_transfers[0].request_id
    );
    sender.cancel_transfer(&second);
    wait_for(&sender, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == second && v.status == "cancelled")
    })
    .await;
    sender.cancel_transfer(&first);
    wait_for(&receiver, |s| s.pending_incoming_transfers.is_empty()).await;
    wait_for(&sender, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == first && v.status == "cancelled")
    })
    .await;
    assert!(sender
        .state_snapshot()
        .connected_peers
        .iter()
        .all(|p| p.return_channels == 2));
    receiver.shutdown().await;
    other.shutdown().await;
    sender.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_discards_only_its_own_paused_part_and_refuses_an_old_resume() {
    let tmp = TempDir::new().unwrap();
    let (sender, receiver) = reverse_sender(tmp.path()).await;
    let src = tmp.path().join("keep.mp4");
    std::fs::File::create(&src)
        .unwrap()
        .set_len(56 * 1024 * 1024)
        .unwrap();
    let id = via_return(&sender, &receiver, src.clone());
    let req = wait_for(&receiver, |s| !s.pending_incoming_transfers.is_empty()).await;
    receiver.decide_incoming_transfer(&req.pending_incoming_transfers[0].request_id, true);
    wait_for(&sender, |s| {
        s.transfers[0].committed_bytes > 0 && s.transfers[0].status == "in_progress"
    })
    .await;
    assert!(receiver.discard_received(&id, false).await.is_err());
    sender.pause_transfer(&id).unwrap();
    wait_for(&sender, |s| s.transfers[0].can_resume).await;
    wait_for(&receiver, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == id && v.can_discard)
    })
    .await;
    let rec = receiver.store.get_transfer(&id).unwrap().unwrap();
    let part = PathBuf::from(&rec.temp_path);
    assert!(part.is_file());
    let other = part.with_file_name("belongs-to-user");
    let backup = part.with_file_name("our-held-part");
    std::fs::write(&other, b"preserve").unwrap();
    std::fs::rename(&part, &backup).unwrap();
    std::fs::write(&part, b"replacement").unwrap();
    assert!(receiver.discard_received(&id, false).await.is_err());
    assert_eq!(std::fs::read(&part).unwrap(), b"replacement");
    std::fs::remove_file(&part).unwrap();
    std::fs::rename(&backup, &part).unwrap();
    assert!(receiver.discard_received(&id, true).await.is_err());
    receiver.discard_received(&id, false).await.unwrap();
    assert!(!part.exists());
    assert!(src.is_file());
    assert_eq!(std::fs::read(other).unwrap(), b"preserve");
    assert_eq!(receiver.state_snapshot().transfers[0].status, "cancelled");
    assert!(!receiver.state_snapshot().transfers[0].can_discard);
    assert!(receiver.discard_received(&id, false).await.is_err());
    sender.resume_transfer(&id).unwrap();
    wait_for(&sender, |s| s.transfers[0].status == "rejected").await;
    assert!(!part.exists());
    receiver.clear_history().unwrap();
    assert!(receiver.state_snapshot().transfers.is_empty());
    receiver.shutdown().await;
    sender.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discard_partial_folder_keeps_delivered_files_and_unrelated_directories() {
    let tmp = TempDir::new().unwrap();
    let (sender, receiver) = reverse_sender(tmp.path()).await;
    let dir = tmp.path().join("set");
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("big.mp4");
    std::fs::File::create(file)
        .unwrap()
        .set_len(56 * 1024 * 1024)
        .unwrap();
    std::fs::write(dir.join("first.txt"), b"receipt").unwrap();
    let id = via_return(&sender, &receiver, dir);
    let req = wait_for(&receiver, |s| !s.pending_incoming_transfers.is_empty()).await;
    receiver.decide_incoming_transfer(&req.pending_incoming_transfers[0].request_id, true);
    wait_for(&sender, |s| {
        s.transfers[0].committed_bytes > 8 * 1024 * 1024 && s.transfers[0].status == "in_progress"
    })
    .await;
    sender.pause_transfer(&id).unwrap();
    wait_for(&sender, |s| s.transfers[0].can_resume).await;
    wait_for(&receiver, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == id && v.is_folder && v.can_discard)
    })
    .await;
    let member = format!("{id}-f0");
    let part = PathBuf::from(
        receiver
            .store
            .get_transfer(&member)
            .unwrap()
            .unwrap()
            .temp_path,
    );
    assert!(part.is_file());
    let inbox = tmp.path().join("in-Phone/set");
    std::fs::write(inbox.join("saved-afterwards.txt"), b"other").unwrap();
    assert!(receiver.discard_received(&member, false).await.is_err());
    receiver.discard_received(&id, true).await.unwrap();
    assert!(!part.exists());
    assert_eq!(std::fs::read(inbox.join("first.txt")).unwrap(), b"receipt");
    assert_eq!(
        std::fs::read(inbox.join("saved-afterwards.txt")).unwrap(),
        b"other"
    );
    assert_eq!(receiver.state_snapshot().transfers[0].status, "cancelled");
    sender.resume_transfer(&id).unwrap();
    wait_for(&sender, |s| s.transfers[0].status == "rejected").await;
    receiver.shutdown().await;
    sender.shutdown().await;
}

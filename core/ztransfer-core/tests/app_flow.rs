// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
//! End-to-end tests through the engine API used by both UIs.
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use ztransfer_core::engine::{EngineStateSnapshot, ZTransferEngine as Node};
use ztransfer_core::qr_pair::{encode_qr_uri, parse_qr_uri};

async fn node(tmp: &Path, name: &str) -> Node {
    Node::start(
        tmp.join(name),
        tmp.join(format!("in-{name}")),
        name.into(),
        0,
    )
    .await
    .unwrap()
}
fn local_qr(receiver: &Node) -> String {
    let qr = receiver.generate_qr_pairing(None, true);
    let p = parse_qr_uri(&qr.qr_uri).unwrap();
    encode_qr_uri(
        &p.responder_fingerprint,
        &p.token_hex,
        p.port,
        &["127.0.0.1".into()],
        &p.nickname,
        p.expires_at_unix,
    )
}
async fn wait_for(
    node: &Node,
    mut predicate: impl FnMut(&EngineStateSnapshot) -> bool,
) -> EngineStateSnapshot {
    timeout(Duration::from_secs(5), async {
        loop {
            let snap = node.state_snapshot();
            if predicate(&snap) {
                return snap;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout, transfers: {:?}", node.state_snapshot().transfers))
}
fn send(sender: &Node, receiver: &Node, paths: Vec<PathBuf>, paired: bool) -> String {
    sender
        .start_send_paths(
            "127.0.0.1".into(),
            receiver.listen_port(),
            "B".into(),
            paired.then(|| receiver.identity.fingerprint.clone()),
            paths,
            true,
        )
        .unwrap()
}

#[tokio::test]
async fn one_consent_for_whole_tree_and_save_as() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    let dir = tmp.path().join("文档");
    std::fs::create_dir_all(dir.join("空")).unwrap();
    std::fs::write(dir.join("a.txt"), b"hello").unwrap();
    std::fs::write(dir.join("b.bin"), vec![8; 1_100_000]).unwrap();
    std::fs::write(dir.join("c.bin"), vec![9; 1_200_000]).unwrap();
    let id = send(&a, &b, vec![dir], true);
    let prompt = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    let req = &prompt.pending_incoming_transfers[0];
    assert_eq!(req.size_bytes, 2_300_005);
    let save = tmp.path().join("once");
    b.decide_incoming_transfer_with_dir(&req.request_id, true, Some(save.clone()));
    let mut last = 0;
    let mut confirmed = 0;
    wait_for(&a, |s| {
        assert!(
            b.state_snapshot().pending_incoming_transfers.is_empty(),
            "Duplicate confirmation"
        );
        let tx = s.transfers.iter().find(|t| t.transfer_id == id).unwrap();
        assert_ne!(tx.status, "failed", "{:?}", tx.last_error);
        assert!(tx.committed_bytes >= last);
        last = tx.committed_bytes;
        assert_eq!(tx.total_files, 3);
        assert!(tx.is_folder && tx.files_done >= confirmed && tx.files_done <= 3);
        confirmed = tx.files_done;
        tx.status == "completed"
    })
    .await;
    assert_eq!(last, 2_300_005);
    assert_eq!(confirmed, 3);
    assert_eq!(std::fs::read(save.join("文档/a.txt")).unwrap(), b"hello");
    assert!(save.join("文档/空").is_dir());
    assert_eq!(
        std::fs::read(save.join("文档/b.bin")).unwrap(),
        vec![8; 1_100_000]
    );
    assert_eq!(
        std::fs::read(save.join("文档/c.bin")).unwrap(),
        vec![9; 1_200_000]
    );
    assert!(!tmp.path().join("in-B/文档").exists());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn fresh_qr_invalidates_previous_even_before_expiry() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    let old = local_qr(&b);
    let new = local_qr(&b);
    assert!(a.connect_via_qr(&old, vec![], true).await.is_err());
    assert!(a.connect_via_qr(&new, vec![], true).await.is_ok());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn cancel_pin_really_stops_sender_and_removes_prompt() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    let source = tmp.path().join("cancel.txt");
    std::fs::write(&source, b"cancel").unwrap();
    let id = send(&a, &b, vec![source], false);
    wait_for(&a, |s| s.active_outbound_pin.is_some()).await;
    a.cancel_outbound_pairing();
    wait_for(&a, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == id && v.status == "cancelled")
    })
    .await;
    wait_for(&b, |s| s.pending_pairings.is_empty()).await;
    assert!(b.store.list_paired_peers().unwrap().is_empty());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn single_file_prompt_names_file_and_never_authorizes_next_transfer() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    let source = tmp.path().join("作业.txt");
    std::fs::write(&source, b"once").unwrap();
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    let mut prev = String::new();
    for accept in [true, false] {
        let id = send(&a, &b, vec![source.clone()], true);
        let prompt = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
        let req = &prompt.pending_incoming_transfers[0];
        assert_eq!(req.relative_path, "作业.txt");
        assert_ne!(req.request_id, prev);
        b.decide_incoming_transfer(&req.request_id, accept);
        prev = req.request_id.clone();
        wait_for(&a, |s| {
            s.transfers.iter().any(|v| {
                v.transfer_id == id && v.status == if accept { "completed" } else { "rejected" }
            })
        })
        .await;
    }
    assert!(!tmp.path().join("in-B/作业 (1).txt").exists());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn qr_initiator_can_receive_over_return_connection_with_no_reachable_address() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    // Neither LAN discovery nor a dialable receiver address can assist this test.
    sleep(Duration::from_millis(350)).await;
    let src = tmp.path().join("report.pdf");
    std::fs::write(&src, b"return channel").unwrap();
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
    let snap = wait_for(&a, |s| !s.pending_incoming_transfers.is_empty()).await;
    assert!(!tmp.path().join("in-A/report.pdf").exists());
    a.decide_incoming_transfer(&snap.pending_incoming_transfers[0].request_id, true);
    wait_for(&b, |s| {
        s.transfers
            .iter()
            .any(|t| t.transfer_id == id && t.status == "completed")
    })
    .await;
    assert_eq!(
        std::fs::read(tmp.path().join("in-A/report.pdf")).unwrap(),
        b"return channel"
    );
    a.revoke_peer(&b.identity.fingerprint).unwrap();
    assert!(a
        .store
        .get_paired_peer(&b.identity.fingerprint)
        .unwrap()
        .is_none());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn sender_history_survives_engine_restart() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    let src = tmp.path().join("history.txt");
    std::fs::write(&src, b"1234").unwrap();
    let id = send(&a, &b, vec![src], true);
    let prompt = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    b.decide_incoming_transfer(&prompt.pending_incoming_transfers[0].request_id, true);
    wait_for(&a, |s| {
        s.transfers
            .iter()
            .any(|t| t.transfer_id == id && t.status == "completed")
    })
    .await;
    a.shutdown().await;
    let a = node(tmp.path(), "A").await;
    let snap = a.state_snapshot();
    let task = snap
        .transfers
        .iter()
        .find(|v| v.transfer_id == id)
        .expect("restart lost user's sent file");
    assert_eq!(task.status, "completed");
    assert_eq!(task.committed_bytes, 4);
    assert_eq!(task.title, "history.txt");
    a.shutdown().await;
    b.shutdown().await;
}
#[tokio::test]
async fn one_time_trust_ends_on_restart() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], false)
        .await
        .unwrap();
    let fp = b.identity.fingerprint.clone();
    assert!(!a.store.get_paired_peer(&fp).unwrap().unwrap().trusted);
    a.shutdown().await;
    let a = node(tmp.path(), "A").await;
    assert!(a.store.get_paired_peer(&fp).unwrap().is_none());
    a.shutdown().await;
    b.shutdown().await;
}

async fn paired(tmp: &Path) -> (Node, Node) {
    let a = node(tmp, "A").await;
    let b = node(tmp, "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    wait_for(&a, |s| !s.connected_peers.is_empty()).await;
    (a, b)
}

#[tokio::test]
async fn resume_after_restart_uses_same_task_and_new_verified_endpoint() {
    let tmp = TempDir::new().unwrap();
    let (a, b) = paired(tmp.path()).await;
    let file = tmp.path().join("resume.bin");
    let size = 32 * 1024 * 1024;
    std::fs::write(&file, vec![0x5au8; size]).unwrap();
    let id = send(&a, &b, vec![file.clone()], true);
    let prompt = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    b.decide_incoming_transfer(&prompt.pending_incoming_transfers[0].request_id, true);
    let first = wait_for(&a, |s| s.transfers[0].committed_bytes > 0)
        .await
        .transfers[0]
        .committed_bytes;
    assert!(first < size as u64);
    a.pause_transfer(&id).unwrap();
    wait_for(&a, |s| s.transfers[0].status == "paused").await;
    assert!(b.store.get_transfer(&id).unwrap().unwrap().committed_bytes >= first);
    a.shutdown().await;
    b.shutdown().await;
    let (a, b) = paired(tmp.path()).await;
    let restored = a.state_snapshot().transfers.remove(0);
    assert_eq!(restored.status, "paused");
    assert!(restored.can_resume);
    assert_eq!(restored.transfer_id, id);
    assert!(restored.committed_bytes >= first);
    a.resume_transfer(&id).unwrap();
    assert!(a.resume_transfer(&id).is_err());
    timeout(Duration::from_secs(35), async {
        loop {
            let current = a.state_snapshot().transfers.remove(0);
            assert!(
                b.state_snapshot().pending_incoming_transfers.is_empty(),
                "should reuse consent for this exact job only"
            );
            if current.status == "completed" {
                break;
            }
            assert!(
                !current.can_resume && current.status != "failed",
                "{:?}",
                current
            );
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap();
    let resumed = a.state_snapshot().transfers.remove(0);
    assert!(resumed.resumed_bytes >= first);
    assert!(resumed.payload_bytes <= resumed.total_bytes - resumed.resumed_bytes);
    let saved = tmp.path().join("in-B/resume.bin");
    assert_eq!(std::fs::read(saved).unwrap(), std::fs::read(file).unwrap());
    assert_eq!(b.store.get_committed_chunks(&id).unwrap(), [0, 1, 2, 3]);
    assert_eq!(b.state_snapshot().transfers.len(), 1);
    a.clear_history().unwrap();
    b.clear_history().unwrap();
    assert!(a.state_snapshot().transfers.is_empty());
    assert!(b.state_snapshot().transfers.is_empty());
    assert!(b.store.get_transfer(&id).unwrap().is_some());
    assert!(tmp.path().join("in-B/resume.bin").is_file());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn resume_rejects_changed_source_before_new_consent() {
    let tmp = TempDir::new().unwrap();
    let (a, b) = paired(tmp.path()).await;
    let file = tmp.path().join("different.txt");
    std::fs::write(&file, b"old").unwrap();
    let id = send(&a, &b, vec![file.clone()], true);
    wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    a.pause_transfer(&id).unwrap();
    wait_for(&a, |s| s.transfers[0].status == "paused").await;
    wait_for(&b, |s| s.pending_incoming_transfers.is_empty()).await;
    a.clear_history().unwrap();
    assert!(a.state_snapshot().transfers[0].can_resume);
    let old = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::fs::write(&file, b"new").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();
    a.resume_transfer(&id).unwrap();
    wait_for(&a, |s| s.transfers[0].status == "source_changed").await;
    assert!(a.resume_transfer(&id).is_err());
    assert!(b.state_snapshot().pending_incoming_transfers.is_empty());
    assert!(!tmp.path().join("in-B/different.txt").exists());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn revoked_peer_is_never_silently_repaired_on_resume() {
    let tmp = TempDir::new().unwrap();
    let (a, b) = paired(tmp.path()).await;
    let file = tmp.path().join("confidential.txt");
    std::fs::write(&file, b"only B may see this").unwrap();
    let id = send(&a, &b, vec![file], true);
    wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    a.revoke_peer(&b.identity.fingerprint).unwrap();
    wait_for(&a, |s| s.transfers[0].status == "paused").await;
    assert!(a.resume_transfer(&id).is_err());
    assert!(a.state_snapshot().active_outbound_pin.is_none());
    assert!(a.state_snapshot().connected_peers.is_empty());
    a.cancel_transfer(&id);
    assert_eq!(a.state_snapshot().transfers[0].status, "cancelled");
    assert!(a.resume_transfer(&id).is_err());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn empty_folders_and_mixed_folders_each_have_one_receipt() {
    let tmp = TempDir::new().unwrap();
    let (a, b) = paired(tmp.path()).await;
    b.set_peer_auto_accept(&a.identity.fingerprint, true, None)
        .unwrap();
    for (name, sz) in [("空目录", 0u64), ("小文件", 6), ("多种文件", 1_200_006)] {
        let path = tmp.path().join(name);
        std::fs::create_dir_all(path.join("子目录")).unwrap();
        if sz > 0 {
            std::fs::write(path.join("1.txt"), b"123").unwrap();
            std::fs::write(path.join("2.txt"), b"abc").unwrap();
        }
        if sz > 6 {
            std::fs::write(path.join("movie.bin"), vec![0u8; 1_200_000]).unwrap();
        }
        let id = send(&a, &b, vec![path], true);
        wait_for(&a, |s| {
            s.transfers
                .iter()
                .any(|v| v.transfer_id == id && v.status == "completed")
        })
        .await;
        let snap = b.state_snapshot();
        let rec = snap
            .transfers
            .iter()
            .find(|v| v.transfer_id == id)
            .expect("missing unified folder receipt");
        assert_eq!(rec.status, "completed");
        assert_eq!(rec.total_bytes, sz);
        assert_eq!(rec.committed_bytes, sz);
        assert!(Path::new(rec.final_path.as_deref().unwrap())
            .join("子目录")
            .is_dir());
    }
    assert_eq!(b.state_snapshot().transfers.len(), 3);
    b.clear_history().unwrap();
    assert!(b.state_snapshot().transfers.is_empty());
    assert!(tmp.path().join("in-B/多种文件/movie.bin").is_file());
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn pin_trust_requires_both_devices() {
    for (send_trust, accept_trust) in [(false, false), (false, true), (true, false), (true, true)] {
        let tmp = TempDir::new().unwrap();
        let a = node(tmp.path(), "A").await;
        let b = node(tmp.path(), "B").await;
        let file = tmp.path().join("pair.txt");
        std::fs::write(&file, "互传").unwrap();
        let id = a
            .start_send_paths(
                "127.0.0.1".into(),
                b.listen_port(),
                "B".into(),
                None,
                vec![file],
                send_trust,
            )
            .unwrap();
        let pin = wait_for(&a, |s| s.active_outbound_pin.is_some())
            .await
            .active_outbound_pin
            .unwrap();
        let request = wait_for(&b, |s| !s.pending_pairings.is_empty())
            .await
            .pending_pairings
            .remove(0);
        assert_eq!(pin.session_id, request.session_id);
        b.submit_pairing_pin(&request.session_id, &pin.pin_display, accept_trust)
            .unwrap();
        let incoming = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
        let mutual = send_trust && accept_trust;
        for (local, other) in [(&a, &b), (&b, &a)] {
            let stored = local
                .store
                .get_paired_peer(&other.identity.fingerprint)
                .unwrap()
                .unwrap();
            assert_eq!(stored.trusted, mutual);
            assert!(!stored.auto_accept);
            assert_eq!(
                local
                    .set_peer_auto_accept(&other.identity.fingerprint, true, None)
                    .is_ok(),
                mutual
            );
        }
        b.decide_incoming_transfer(&incoming.pending_incoming_transfers[0].request_id, true);
        wait_for(&a, |s| {
            s.transfers
                .iter()
                .any(|t| t.transfer_id == id && t.status == "completed")
        })
        .await;
        b.shutdown().await;
        a.shutdown().await;
    }
}

#[tokio::test]
async fn restricted_visibility_revokes_prior_offer_and_pin_but_allows_one_explicit_qr() {
    use ztransfer_core::discovery::VisibilityMode;
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let mut b = node(tmp.path(), "B").await;
    let file = tmp.path().join("pair.txt");
    std::fs::write(&file, "example").unwrap();
    let offer = local_qr(&b);
    send(&a, &b, vec![file.clone()], false);
    wait_for(&b, |s| !s.pending_pairings.is_empty()).await;
    b.set_visibility(VisibilityMode::Invisible);
    let snap = b.state_snapshot();
    assert!(
        snap.pending_pairings.is_empty()
            && snap.active_qr_session.is_none()
            && snap.nearby_devices.is_empty()
    );
    assert!(a.connect_via_qr(&offer, vec![], true).await.is_err());
    wait_for(&a, |s| s.active_outbound_pin.is_none()).await;
    b.shutdown().await;
    b = node(tmp.path(), "B").await;
    assert_eq!(b.state_snapshot().visibility, VisibilityMode::Invisible);
    let id = send(&a, &b, vec![file], false);
    wait_for(&a, |s| {
        s.transfers
            .iter()
            .any(|v| v.transfer_id == id && matches!(v.status.as_str(), "rejected" | "failed"))
    })
    .await;
    assert!(b.state_snapshot().pending_pairings.is_empty());
    let qr = local_qr(&b);
    assert_eq!(
        a.connect_via_qr(&qr, vec![], false)
            .await
            .unwrap()
            .peer_fingerprint,
        b.identity.fingerprint
    );
    b.shutdown().await;
    a.shutdown().await;
}

#[tokio::test]
async fn temporary_repair_clears_old_auto_accept_on_both_devices() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    for (local, other) in [(&a, &b), (&b, &a)] {
        local
            .set_peer_auto_accept(&other.identity.fingerprint, true, Some("prior"))
            .unwrap();
    }
    a.connect_via_qr(&local_qr(&b), vec![], false)
        .await
        .unwrap();
    for (local, other) in [(&a, &b), (&b, &a)] {
        let p = local
            .store
            .get_paired_peer(&other.identity.fingerprint)
            .unwrap()
            .unwrap();
        assert!(!p.trusted && !p.auto_accept && p.default_save_dir.is_none());
    }
    b.shutdown().await;
    a.shutdown().await;
}

#[test]
fn expired_and_duplicate_pin_requests_are_not_shown() {
    use ztransfer_core::crypto::now_unix_secs;
    use ztransfer_core::pake::{PairStartRequest, PairingManager, TransferPreview};
    let manager = PairingManager::new();
    let request = |id: &str, expires| PairStartRequest {
        session_id: id.to_owned(),
        initiator_nickname: "\nABC\u{202e}隐藏".into(),
        pake_msg_a_hex: "ab".repeat(33),
        expires_at_unix: expires,
        preview: TransferPreview::default(),
    };
    let now = now_unix_secs();
    let fp = "a".repeat(64);
    assert!(manager
        .register_incoming(request("old", now - 1), fp.clone())
        .is_err());
    assert!(manager.list_pending().is_empty());
    manager
        .register_incoming(request("first", now + 30), fp.clone())
        .unwrap();
    assert!(manager
        .register_incoming(request("second", now + 30), fp)
        .is_err());
    let entries = manager.list_pending();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].initiator_nickname, "ABC隐藏");
}

#[tokio::test]
async fn private_cache_keeps_active_and_recoverable_sources_until_cancel() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    let file = tmp.path().join("shared.tmp");
    std::fs::write(&file, "user-selected").unwrap();
    let id = send(&a, &b, vec![file.clone()], false);
    wait_for(&a, |s| s.active_outbound_pin.is_some()).await;
    assert_eq!(a.retained_send_sources().unwrap(), vec![file.clone()]);
    a.pause_transfer(&id).unwrap();
    wait_for(&a, |s| s.transfers.iter().any(|v| v.can_resume)).await;
    a.shutdown().await;
    let a = node(tmp.path(), "A").await;
    a.clear_history().unwrap();
    assert_eq!(a.retained_send_sources().unwrap(), vec![file.clone()]);
    a.cancel_transfer(&id);
    assert!(a.retained_send_sources().unwrap().is_empty());
    assert!(file.exists());
    a.shutdown().await;
    b.shutdown().await;
}

#[path = "app_flow/return_channel.rs"]
mod return_channel;

#[path = "app_flow/history.rs"]
mod history;

#[tokio::test]
async fn sending_only_empty_directories_has_one_useful_consent_and_receipt() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], true).await.unwrap();
    let dirs = vec![tmp.path().join("相册"), tmp.path().join("存档")];
    for dir in &dirs {
        std::fs::create_dir(dir).unwrap();
    }
    let id = send(&a, &b, dirs, true);
    let prompt = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    let req = &prompt.pending_incoming_transfers[0];
    assert_eq!(req.relative_path, "相册、存档（2 个空文件夹）");
    b.decide_incoming_transfer_with_dir(&req.request_id, true, None);
    for node in [&a, &b] {
        let state = wait_for(node, |s| {
            s.transfers
                .iter()
                .any(|t| t.transfer_id == id && t.status == "completed")
        })
        .await;
        let task = state
            .transfers
            .iter()
            .find(|t| t.transfer_id == id)
            .unwrap();
        assert!(task.is_folder);
        assert!(!task.title.contains("0 个文件"));
        assert_eq!(task.total_files, 0);
    }
    for name in ["相册", "存档"] {
        assert!(tmp.path().join("in-B").join(name).is_dir());
    }
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn qr_distinguishes_unavailable_listener_from_unexpected_certificate() {
    let dir = TempDir::new().unwrap();
    let sender = node(dir.path(), "scan").await;
    let computer = node(dir.path(), "pc").await;
    let code = local_qr(&computer);
    let parsed = parse_qr_uri(&code).unwrap();
    let alternative = |fp: &str, port: u16| {
        encode_qr_uri(
            fp,
            &parsed.token_hex,
            port,
            &["127.0.0.1".into()],
            "test",
            parsed.expires_at_unix,
        )
    };
    let closed = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let message = sender
        .connect_via_qr(
            &alternative(&parsed.responder_fingerprint, closed),
            vec![],
            false,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("连接被拒绝"), "{message}");
    assert!(!message.contains(&parsed.token_hex));
    let message = sender
        .connect_via_qr(&alternative(&"2".repeat(64), parsed.port), vec![], false)
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("身份验证未通过"), "{message}");
    assert!(!message.contains(&parsed.token_hex));
    // Neither failure must consume the single-use pairing code.
    sender.connect_via_qr(&code, vec![], false).await.unwrap();
    sender.shutdown().await;
    computer.shutdown().await;
}

#[tokio::test]
async fn qr_distinguishes_reachable_server_that_closes_the_handshake() {
    let dir = TempDir::new().unwrap();
    let sender = node(dir.path(), "scan").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let dropped = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        drop(socket);
    });
    let code = encode_qr_uri(
        &"a".repeat(64),
        &"1".repeat(64),
        port,
        &["127.0.0.1".into()],
        "test",
        ztransfer_core::crypto::now_unix_secs() + 120,
    );
    let message = sender
        .connect_via_qr(&code, vec![], false)
        .await
        .unwrap_err()
        .to_string();
    assert!(message.contains("加密握手中断"), "{message}");
    dropped.await.unwrap();
    sender.shutdown().await;
}

#[tokio::test]
async fn interrupted_temporary_pair_requires_original_identity_and_an_explicit_resume() {
    let tmp = TempDir::new().unwrap();
    let a = node(tmp.path(), "A").await;
    let b = node(tmp.path(), "B").await;
    a.connect_via_qr(&local_qr(&b), vec![], false)
        .await
        .unwrap();
    let source = tmp.path().join("pending.txt");
    std::fs::write(&source, b"original task").unwrap();
    let id = send(&a, &b, vec![source], true);
    wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    a.pause_transfer(&id).unwrap();
    wait_for(&a, |s| s.transfers[0].can_resume).await;
    wait_for(&b, |s| s.pending_incoming_transfers.is_empty()).await;
    let row = &a.home_snapshot().transfers[0];
    assert!(row.reconnect_to.is_none());
    assert!(!serde_json::to_string(row).unwrap().contains("reconnect_to"));
    a.shutdown().await;

    let a = node(tmp.path(), "A").await;
    let target = &b.identity.fingerprint;
    let row = &a.home_snapshot().transfers[0];
    assert_eq!(row.reconnect_to.as_ref(), Some(target));
    assert_eq!(row.transfer_id, id);
    assert!(a.resume_transfer(&id).is_err());
    let c = node(&tmp.path().join("elsewhere"), "B").await;
    a.connect_via_qr(&local_qr(&c), vec![], false)
        .await
        .unwrap();
    assert_eq!(
        a.state_snapshot().transfers[0].reconnect_to.as_ref(),
        Some(target)
    );
    assert!(a.resume_transfer(&id).is_err());
    assert!(c.state_snapshot().pending_incoming_transfers.is_empty());

    a.connect_via_qr(&local_qr(&b), vec![], false)
        .await
        .unwrap();
    let row = &a.home_snapshot().transfers[0];
    assert!(row.reconnect_to.is_none() && row.can_resume);
    assert!(b.state_snapshot().pending_incoming_transfers.is_empty());
    a.resume_transfer(&id).unwrap();
    let consent = wait_for(&b, |s| !s.pending_incoming_transfers.is_empty()).await;
    b.decide_incoming_transfer(&consent.pending_incoming_transfers[0].request_id, true);
    wait_for(&a, |s| s.transfers[0].status == "completed").await;
    assert_eq!(
        std::fs::read(tmp.path().join("in-B/pending.txt")).unwrap(),
        b"original task"
    );
    assert!(c.state_snapshot().transfers.is_empty());
    assert_eq!(a.state_snapshot().transfers.len(), 1);
    a.shutdown().await;
    b.shutdown().await;
    c.shutdown().await;
}

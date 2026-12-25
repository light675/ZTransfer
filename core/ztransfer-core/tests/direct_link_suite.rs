// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use tempfile::TempDir;
use ztransfer_core::crypto::{now_unix_secs, DeviceIdentity};
use ztransfer_core::direct_link::{
    build_ble_device_info, decode_ble_mfr_beacon, encode_ble_mfr_beacon, evaluate_ble_peer,
    generate_temp_ap_identity, open_credentials, seal_credentials, DirectApCredentials,
    DirectApRole, DirectLinkAction, DirectLinkCoordinator,
};
use ztransfer_core::discovery::VisibilityMode;
use ztransfer_core::pake::TransferPreview;
use ztransfer_core::store::{PairedPeer, StateStore};

#[test]
fn test_ble_visibility_three_tiers_and_trusted_tags() {
    let now = now_unix_secs();
    let secret = [42u8; 32];
    let trusted_peer = PairedPeer {
        peer_fingerprint: "a".repeat(64),
        display_name: "我的鸿蒙手机".into(),
        session_id: "s-ble-1".into(),
        session_secret: secret,
        paired_at: now,
        trusted: true,
        auto_accept: false,
        default_save_dir: None,
    };

    // Invisible emits nothing.
    assert!(build_ble_device_info(
        VisibilityMode::Invisible,
        "ephem_a",
        "MyPhone",
        true,
        true,
        47443,
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .is_none());

    // TrustedOnly emits anonymous trust tag only (no nickname); stranger cannot see it!
    let info = build_ble_device_info(
        VisibilityMode::TrustedOnly,
        "ephem_a",
        "SecretPhone",
        true,
        true,
        47443,
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert!(info.nickname.is_none());
    assert!(evaluate_ble_peer(&info, "AA:BB:CC", -55, "ephem_b", &[], now).is_none());

    // Trusted peer immediately recognizes it with trusted=true.
    let seen = evaluate_ble_peer(
        &info,
        "AA:BB:CC",
        -55,
        "ephem_b",
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert!(seen.trusted);
    assert_eq!(seen.nickname, "我的鸿蒙手机");
}

#[test]
fn test_ble_pin_spake2_initiator_as_hub_and_wrong_pin_retry() {
    let dir = TempDir::new().unwrap();
    let init_id = DeviceIdentity::generate("HarmonyPhone").unwrap();
    let recv_id = DeviceIdentity::generate("WindowsPC").unwrap();

    let init_store = StateStore::open(&dir.path().join("init.db")).unwrap();
    let recv_store = StateStore::open(&dir.path().join("recv.db")).unwrap();
    let init_coord = DirectLinkCoordinator::new(init_store.clone());
    let recv_coord = DirectLinkCoordinator::new(recv_store.clone());

    let (ssid, pass) = generate_temp_ap_identity();
    assert!(ssid.starts_with("DIRECT-ZT-"));
    assert_eq!(pass.len(), 16);

    let hosted = init_coord.build_temp_creds(
        DirectApRole::InitiatorHosts,
        ssid.clone(),
        pass.clone(),
        "192.168.49.1".into(),
        52001,
        init_id.fingerprint.clone(),
    );

    let (sid, pin_disp, start_pkt) = init_coord
        .start_pin_offer(
            "HarmonyPhone",
            &init_id.fingerprint,
            TransferPreview {
                summary: "vacation.mp4".into(),
                file_count: 1,
                total_bytes: 12_345_678,
            },
            Some(hosted),
            true,
            Some("482915".into()),
        )
        .unwrap();
    assert_eq!(pin_disp, "482 915");

    // 1) Receiver receives PinDirectStart -> prompts user for 6-digit PIN.
    let recv_act = recv_coord.handle_incoming_packet(start_pkt).unwrap();
    assert!(matches!(
        recv_act,
        DirectLinkAction::AwaitUserPin {
            initiator_can_host_ap: true,
            ..
        }
    ));

    // 2) Receiver types WRONG PIN first -> Initiator rejects and sends fresh SPAKE2 scalar.
    let bad_resp = recv_coord
        .submit_receiver_ble_pin(
            &sid,
            "000000",
            "WindowsPC",
            &recv_id.fingerprint,
            true,
            None,
        )
        .unwrap();
    let reject_act = init_coord.handle_incoming_packet(bad_resp).unwrap();
    let reject_pkt = match reject_act {
        DirectLinkAction::SendPacket { packet } => packet,
        other => panic!("expected SendPacket(Reject), got {other:?}"),
    };
    let _ = recv_coord.handle_incoming_packet(reject_pkt).unwrap();

    // 3) Receiver types CORRECT PIN -> Initiator verifies & returns AES-256-GCM sealed AP creds!
    let good_resp = recv_coord
        .submit_receiver_ble_pin(
            &sid,
            "482915",
            "WindowsPC",
            &recv_id.fingerprint,
            true,
            None,
        )
        .unwrap();
    let commit_pkt = match init_coord.handle_incoming_packet(good_resp).unwrap() {
        DirectLinkAction::WaitOnHostedAp { reply_packet, .. } => reply_packet,
        other => panic!("expected WaitOnHostedAp, got {other:?}"),
    };

    // 4) Receiver verifies confirm_a and decrypts Initiator's temporary AP credentials!
    match recv_coord.handle_incoming_packet(commit_pkt).unwrap() {
        DirectLinkAction::JoinPeerAp { creds, .. } => {
            assert_eq!(creds.ssid, ssid);
            assert_eq!(creds.passphrase, pass);
            assert_eq!(creds.host_ip, "192.168.49.1");
            assert_eq!(creds.https_port, 52001);
        }
        other => panic!("expected JoinPeerAp, got {other:?}"),
    }

    // Both sides persisted mutual long-term trust!
    assert!(
        init_store
            .get_paired_peer(&recv_id.fingerprint)
            .unwrap()
            .unwrap()
            .trusted
    );
    assert!(
        recv_store
            .get_paired_peer(&init_id.fingerprint)
            .unwrap()
            .unwrap()
            .trusted
    );
}

#[test]
fn test_ble_trusted_zero_pin_role_swap_and_aead_tamper_rejection() {
    let dir = TempDir::new().unwrap();
    let init_id = DeviceIdentity::generate("DesktopPC").unwrap();
    let recv_id = DeviceIdentity::generate("HarmonyPhone").unwrap();
    let shared_secret = [77u8; 32];

    let init_store = StateStore::open(&dir.path().join("init.db")).unwrap();
    let recv_store = StateStore::open(&dir.path().join("recv.db")).unwrap();

    init_store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: recv_id.fingerprint.clone(),
            display_name: "HarmonyPhone".into(),
            session_id: "s-prev".into(),
            session_secret: shared_secret,
            paired_at: now_unix_secs(),
            trusted: true,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();
    recv_store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: init_id.fingerprint.clone(),
            display_name: "DesktopPC".into(),
            session_id: "s-prev".into(),
            session_secret: shared_secret,
            paired_at: now_unix_secs(),
            trusted: true,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();

    let init_coord = DirectLinkCoordinator::new(init_store);
    let recv_coord = DirectLinkCoordinator::new(recv_store);

    // Initiator cannot host AP -> sends TrustedDirectOffer with role_swap_requested = true (zero PIN!).
    let offer = init_coord
        .create_trusted_offer(&recv_id.fingerprint, None)
        .unwrap();

    let sid = match recv_coord.handle_incoming_packet(offer).unwrap() {
        DirectLinkAction::HostTemporaryApForPeer { session_id, .. } => session_id,
        other => panic!("expected HostTemporaryApForPeer, got {other:?}"),
    };

    // Receiver starts its own temporary AP and replies with AES-256-GCM sealed credentials.
    let recv_creds = recv_coord.build_temp_creds(
        DirectApRole::ReceiverHosts,
        "DIRECT-ZT-SWAP".into(),
        "StrongPass123456".into(),
        "192.168.49.1".into(),
        53002,
        recv_id.fingerprint.clone(),
    );
    let reply = recv_coord
        .build_trusted_role_swap_reply(&sid, recv_creds.clone())
        .unwrap();

    match init_coord.handle_incoming_packet(reply).unwrap() {
        DirectLinkAction::JoinPeerAp { creds, .. } => {
            assert_eq!(creds.ssid, "DIRECT-ZT-SWAP");
            assert_eq!(creds.passphrase, "StrongPass123456");
            assert_eq!(creds.role, DirectApRole::ReceiverHosts);
        }
        other => panic!("expected JoinPeerAp after role swap, got {other:?}"),
    }

    // Tampered AEAD ciphertext MUST fail decryption!
    let mut sealed = seal_credentials(&shared_secret, "sid-aead", &recv_creds).unwrap();
    let mut raw = hex::decode(&sealed.ciphertext_hex).unwrap();
    raw[0] ^= 0xFF;
    sealed.ciphertext_hex = hex::encode(raw);
    assert!(open_credentials(&shared_secret, "sid-aead", &sealed).is_err());

    // Wrong key MUST fail decryption!
    let fresh_creds = DirectApCredentials {
        role: DirectApRole::InitiatorHosts,
        ssid: "DIRECT-ZT-ABCD".into(),
        passphrase: "Passphrase123456".into(),
        host_ip: "192.168.137.1".into(),
        https_port: 54000,
        sender_fingerprint: init_id.fingerprint,
        expires_at_unix: now_unix_secs() + 120,
    };
    let good_box = seal_credentials(&shared_secret, "sid-2", &fresh_creds).unwrap();
    assert!(open_credentials(&[11u8; 32], "sid-2", &good_box).is_err());
    assert_eq!(
        open_credentials(&shared_secret, "sid-2", &good_box)
            .unwrap()
            .ssid,
        "DIRECT-ZT-ABCD"
    );
}

#[test]
fn test_compact_ble_mfr_beacon_zero_connect_discovery_and_privacy() {
    let now = now_unix_secs();
    let secret = [55u8; 32];
    let trusted_peer = PairedPeer {
        peer_fingerprint: "b".repeat(64),
        display_name: "天选6Pro".into(),
        session_id: "s-mfr".into(),
        session_secret: secret,
        paired_at: now,
        trusted: true,
        auto_accept: false,
        default_save_dir: None,
    };

    // 1) Everyone beacon fits cleanly in <= 22 bytes (<= 29 bytes total BLE legacy ADV PDU)
    let pub_bytes = encode_ble_mfr_beacon(
        VisibilityMode::Everyone,
        "1122334455667788",
        "我的鸿蒙手机Nova14",
        true,
        true,
        51234,
        &[],
        now,
    )
    .unwrap();
    assert!(pub_bytes.len() <= 22);
    let decoded =
        decode_ble_mfr_beacon(&pub_bytes, "123456789", -48, "9988776655443322", &[], now).unwrap();
    assert_eq!(decoded.nickname, "我的鸿蒙");
    assert_eq!(decoded.https_port, 51234);
    assert!(!decoded.trusted);
    assert!(decoded.can_host_ap);

    // Self-beacon MUST be ignored.
    assert!(
        decode_ble_mfr_beacon(&pub_bytes, "123456789", -48, "1122334455667788", &[], now).is_none()
    );

    // 2) TrustedOnly beacon hides nickname from strangers, recognized ONLY by trusted peer!
    let priv_bytes = encode_ble_mfr_beacon(
        VisibilityMode::TrustedOnly,
        "1122334455667788",
        "HiddenName",
        true,
        true,
        51234,
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert_eq!(priv_bytes.len(), 22);
    assert!(
        decode_ble_mfr_beacon(&priv_bytes, "123456789", -50, "9988776655443322", &[], now)
            .is_none()
    );
    let trusted_seen = decode_ble_mfr_beacon(
        &priv_bytes,
        "123456789",
        -50,
        "9988776655443322",
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert!(trusted_seen.trusted);
    assert_eq!(trusted_seen.nickname, "天选6Pro");
    assert!(!trusted_seen.has_pending_offer);

    // 3) Reverse-GATT Beacon Wakeup bit (bit 4) survives compact 22-byte encoding/decoding
    let wakeup_bytes = ztransfer_core::direct_link::encode_ble_mfr_beacon_with_wakeup(
        VisibilityMode::Invisible,
        "1122334455667788",
        "WinDesktop",
        false,
        true,
        true,
        51234,
        &[],
        now,
    )
    .unwrap();
    let decoded_wakeup = decode_ble_mfr_beacon(
        &wakeup_bytes,
        "AA:BB:CC:DD:EE:FF",
        -45,
        "9988776655443322",
        &[],
        now,
    )
    .unwrap();
    assert!(decoded_wakeup.has_pending_offer);
    assert!(!decoded_wakeup.can_host_ap);
    assert!(decoded_wakeup.can_join_ap);
}

#[tokio::test]
async fn test_persistent_settings_and_direct_pull_with_save_as() {
    use std::time::Duration;
    use ztransfer_core::engine::ZTransferEngine;

    let tmp = TempDir::new().unwrap();
    let sender_data = tmp.path().join("sender_data");
    let sender_recv = tmp.path().join("sender_recv");
    let recv_data = tmp.path().join("recv_data");
    let recv_default_1 = tmp.path().join("recv_default_1");
    let recv_default_custom = tmp.path().join("recv_default_custom");
    let recv_save_as = tmp.path().join("recv_save_as");

    // 1) Start receiver engine, change default receive dir & nickname, restart and verify persistence!
    {
        let eng = ZTransferEngine::start(
            recv_data.clone(),
            recv_default_1.clone(),
            "InitialWin".into(),
            0,
        )
        .await
        .unwrap();
        eng.set_receive_dir(recv_default_custom.clone()).unwrap();
        eng.set_nickname("MyPersistedWin".into());
        eng.set_visibility(VisibilityMode::TrustedOnly);
        eng.shutdown().await;
    }

    let receiver = ZTransferEngine::start(
        recv_data.clone(),
        recv_default_1.clone(),
        "FallbackNameIgnored".into(),
        0,
    )
    .await
    .unwrap();
    let snap = receiver.state_snapshot();
    assert_eq!(snap.receive_dir, recv_default_custom.to_string_lossy());
    assert_eq!(snap.nickname, "MyPersistedWin");
    assert_eq!(snap.visibility, VisibilityMode::TrustedOnly);

    // 2) Boot sender engine & pair both via SQLite (simulating completed BLE SPAKE2 handshake)
    let sender = ZTransferEngine::start(
        sender_data.clone(),
        sender_recv.clone(),
        "HarmonyPhone".into(),
        0,
    )
    .await
    .unwrap();

    let shared_secret = [91u8; 32];
    sender
        .store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: receiver.identity.fingerprint.clone(),
            display_name: "MyPersistedWin".into(),
            session_id: "ble-sim".into(),
            session_secret: shared_secret,
            paired_at: now_unix_secs(),
            trusted: false,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();
    receiver
        .store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: sender.identity.fingerprint.clone(),
            display_name: "HarmonyPhone".into(),
            session_id: "ble-sim".into(),
            session_secret: shared_secret,
            paired_at: now_unix_secs(),
            trusted: false,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();

    // 3) Sender publishes a file via Pull Offer; Receiver polls outbound and saves via "Save As"!
    let src_file = tmp.path().join("photo_from_harmony.bin");
    let payload: Vec<u8> = (0..32768u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src_file, &payload).unwrap();

    sender
        .publish_pull_offers(receiver.identity.fingerprint.clone(), vec![src_file])
        .unwrap();

    receiver.start_direct_pull_watcher(
        "127.0.0.1".into(),
        sender.listen_port(),
        sender.identity.fingerprint.clone(),
        "HarmonyPhone".into(),
    );

    // Wait for receiver to detect the pending Pull Offer
    let mut req_id = String::new();
    for _ in 0..30 {
        let s = receiver.state_snapshot();
        if let Some(inc) = s.pending_incoming_transfers.first() {
            req_id = inc.request_id.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        req_id.starts_with("pull:"),
        "receiver should detect outbound pull offer"
    );

    // User chooses "另存为..." -> `recv_save_as` (does NOT alter default receive_dir!)
    receiver.decide_incoming_transfer_with_dir(&req_id, true, Some(recv_save_as.clone()));

    let mut completed = false;
    for _ in 0..40 {
        let s = receiver.state_snapshot();
        if s.transfers
            .iter()
            .any(|t| t.status == "completed" && t.title.contains("photo_from_harmony.bin"))
        {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(completed, "outbound pull transfer must complete");
    let saved_bytes = std::fs::read(recv_save_as.join("photo_from_harmony.bin")).unwrap();
    assert_eq!(saved_bytes, payload);
    // Default receive_dir MUST remain unchanged!
    assert_eq!(
        receiver.state_snapshot().receive_dir,
        recv_default_custom.to_string_lossy()
    );

    receiver.shutdown().await;
    sender.shutdown().await;
}

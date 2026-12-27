// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Comprehensive tests for ZTransfer v0.2 features:
//! - SPAKE2 6-digit PIN pairing (success, wrong PIN, 5-attempt lockout, MITM cert-swap rejection)
//! - Three-tier visibility (`Everyone`, `TrustedOnly` rotating anonymous tags, `Invisible`)
//! - Live LAN UDP discovery
//! - Long-term trusted peer per-device auto-accept (preserving non-overwrite safety)
//! - Folder trees, empty directory preservation, top-level folder conflict rename
//! - 3-tier adaptive Zstd compression & small-file bundling

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use ztransfer_core::client::{
    complete_pin_pairing, initiate_pin_pairing, UploadOptions, ZTransferClient,
};
use ztransfer_core::compression::{
    is_precompressed_extension, AdaptiveCompressor, CompressionAlgo,
};
use ztransfer_core::crypto::{now_unix_secs, DeviceIdentity};
use ztransfer_core::discovery::{
    build_beacon, evaluate_beacon, LanDiscoveryService, VisibilityMode,
};
use ztransfer_core::error::CoreError;
use ztransfer_core::fault::FaultInjector;
use ztransfer_core::pake::{
    format_pin, generate_6_digit_pin, InitiatorPakeSession, TransferPreview,
};
use ztransfer_core::protocol::ConflictPolicy;
use ztransfer_core::server::{start_server, AcceptPolicy, ServerConfig};
use ztransfer_core::storage::compute_file_sha256;
use ztransfer_core::store::{PairedPeer, StateStore};

fn deterministic_random(len: usize, seed: u8) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut state: u32 = u32::from(seed).wrapping_mul(2654435761) ^ 0x9e3779b9;
    for b in &mut out {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }
    out
}

fn highly_compressible_log(len: usize) -> Vec<u8> {
    let line = b"2026-12-25T07:30:00Z INFO ztransfer::engine chunk_committed=true status=ok latency_ms=1.2\n";
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let take = (len - out.len()).min(line.len());
        out.extend_from_slice(&line[..take]);
    }
    out
}

#[tokio::test]
async fn test_spake2_6_digit_pin_pairing_and_immediate_transfer() {
    let dir = TempDir::new().unwrap();
    let server_id = DeviceIdentity::generate("我的 Windows 电脑").unwrap();
    let client_id = DeviceIdentity::generate("我的鸿蒙手机").unwrap();
    let server_store = StateStore::open(&dir.path().join("srv.db")).unwrap();
    let client_store = StateStore::open(&dir.path().join("cli.db")).unwrap();

    // Server starts with ZERO paired peers!
    let server = start_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        receive_dir: dir.path().join("recv"),
        identity: server_id.clone(),
        store: server_store.clone(),
        accept_policy: AcceptPolicy::AutoAccept,
        fault_injector: FaultInjector::none(),
    })
    .await
    .unwrap();

    // Initiator generates 6-digit PIN and sends /pair/start.
    let pin = generate_6_digit_pin();
    assert_eq!(format_pin(&pin).len(), 7);
    let (pake, start_resp, observed_fp) = initiate_pin_pairing(
        server.local_addr,
        &client_id,
        "我的鸿蒙手机",
        TransferPreview {
            summary: "holiday.mp4".into(),
            file_count: 1,
            total_bytes: 65536,
        },
        Some(pin.clone()),
    )
    .await
    .unwrap();
    assert_eq!(observed_fp, server_id.fingerprint);

    // Receiver sees pending pairing popup and submits the 6-digit PIN + long-term trust!
    let pending = server.pairing.list_pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].session_id, start_resp.session_id);
    server
        .pairing
        .submit_user_pin(&start_resp.session_id, &pin, &server_id.fingerprint, true)
        .unwrap();

    // Initiator polls, verifies SPAKE2 confirmation MAC bound to TLS cert, and finishes!
    let (client, completed) = complete_pin_pairing(
        server.local_addr,
        &client_id,
        pake,
        &observed_fp,
        Duration::from_secs(5),
        &client_store,
        true,
    )
    .await
    .unwrap();
    assert!(completed.trusted_by_responder);

    // Without restarting server, paired client can IMMEDIATELY upload a file over pinned mTLS!
    let src = dir.path().join("after_pin.txt");
    std::fs::write(&src, highly_compressible_log(200 * 1024)).unwrap();
    let (_, expected_sha) = compute_file_sha256(&src).unwrap();

    let summary = client
        .upload_file(UploadOptions {
            transfer_id: "tx-after-pake".into(),
            source_path: src,
            relative_path: "after_pin.txt".into(),
            chunk_size: 65536,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 1,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        })
        .await
        .unwrap();

    assert_eq!(summary.final_sha256, expected_sha);
    assert!(
        summary.compression_saved_bytes > 100 * 1024,
        "expected adaptive Zstd compression to save >100 KiB on compressible log"
    );
    let (_, actual_sha) = compute_file_sha256(Path::new(&summary.final_path)).unwrap();
    assert_eq!(actual_sha, expected_sha);

    // Both sides persisted trusted = true in SQLite!
    assert!(
        server_store
            .get_paired_peer(&client_id.fingerprint)
            .unwrap()
            .unwrap()
            .trusted
    );
    assert!(
        client_store
            .get_paired_peer(&server_id.fingerprint)
            .unwrap()
            .unwrap()
            .trusted
    );

    server.shutdown().await;
}

#[tokio::test]
async fn test_spake2_wrong_pin_lockout_and_mitm_cert_binding() {
    let dir = TempDir::new().unwrap();
    let server_id = DeviceIdentity::generate("PC").unwrap();
    let client_id = DeviceIdentity::generate("Phone").unwrap();
    let server_store = StateStore::open(&dir.path().join("srv.db")).unwrap();
    let client_store = StateStore::open(&dir.path().join("cli.db")).unwrap();

    let server = start_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        receive_dir: dir.path().join("recv"),
        identity: server_id.clone(),
        store: server_store.clone(),
        accept_policy: AcceptPolicy::AutoAccept,
        fault_injector: FaultInjector::none(),
    })
    .await
    .unwrap();

    // 1) Wrong 6-digit PIN fails confirmation MAC!
    let (pake, start_resp, observed_fp) = initiate_pin_pairing(
        server.local_addr,
        &client_id,
        "Phone",
        TransferPreview::default(),
        Some("123456".into()),
    )
    .await
    .unwrap();

    server
        .pairing
        .submit_user_pin(
            &start_resp.session_id,
            "654321",
            &server_id.fingerprint,
            false,
        )
        .unwrap();

    let err = complete_pin_pairing(
        server.local_addr,
        &client_id,
        pake,
        &observed_fp,
        Duration::from_secs(3),
        &client_store,
        false,
    )
    .await
    .err()
    .expect("wrong PIN must fail");
    assert!(matches!(err, CoreError::AuthInvalidOrExpired(_)));

    // 2) 5 wrong finish attempts lock out the session permanently!
    for _ in 0..5 {
        server
            .pairing
            .submit_user_pin(
                &start_resp.session_id,
                "000000",
                &server_id.fingerprint,
                false,
            )
            .unwrap();
        let _ = server.pairing.finish(
            &start_resp.session_id,
            &client_id.fingerprint,
            &"00".repeat(32),
        );
    }
    let locked = server.pairing.submit_user_pin(
        &start_resp.session_id,
        "123456",
        &server_id.fingerprint,
        false,
    );
    assert!(matches!(locked, Err(CoreError::AuthInvalidOrExpired(_))));

    // 3) MITM certificate swap caught even when PIN matches!
    let pake_mitm = InitiatorPakeSession::start(
        "mitm-sess".into(),
        client_id.fingerprint.clone(),
        Some("888888".into()),
    )
    .unwrap();
    let res = pake_mitm.finish(
        &"a".repeat(64),
        &"b".repeat(64),
        &"00".repeat(32),
        &"00".repeat(32),
    );
    assert!(matches!(res, Err(CoreError::AuthInvalidOrExpired(_))));

    server.shutdown().await;
}

#[tokio::test]
async fn test_three_tier_visibility_rules() {
    let now = now_unix_secs();
    let shared_secret = [42u8; 32];
    let trusted_peer = PairedPeer {
        peer_fingerprint: "a".repeat(64),
        display_name: "已信任电脑".into(),
        session_id: "s1".into(),
        session_secret: shared_secret,
        paired_at: now,
        trusted: true,
        auto_accept: false,
        default_save_dir: None,
    };

    // 1) Invisible emits NOTHING.
    assert!(build_beacon(
        VisibilityMode::Invisible,
        "ephem1",
        "HiddenPC",
        47443,
        std::slice::from_ref(&trusted_peer),
        now
    )
    .is_none());

    // 2) TrustedOnly carries NO nickname, ONLY rotating anonymous trust tags!
    let beacon = build_beacon(
        VisibilityMode::TrustedOnly,
        "ephem1",
        "PrivatePC",
        47443,
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert!(beacon.nickname.is_none());
    assert_eq!(beacon.trust_tags.len(), 1);

    // Stranger (empty trust list) sees NOTHING!
    let stranger_view = evaluate_beacon(
        &beacon,
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
        "ephem2",
        &[],
        now,
    );
    assert!(stranger_view.is_none());

    // Trusted peer IMMEDIATELY recognizes it with trusted = true!
    let trusted_view = evaluate_beacon(
        &beacon,
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
        "ephem2",
        std::slice::from_ref(&trusted_peer),
        now,
    )
    .unwrap();
    assert!(trusted_view.trusted);
    assert_eq!(trusted_view.nickname, "已信任电脑");
    assert_eq!(trusted_view.port, 47443);

    // 3) Everyone is visible to strangers by nickname.
    let public_beacon = build_beacon(
        VisibilityMode::Everyone,
        "ephem1",
        "PublicPC",
        47443,
        &[],
        now,
    )
    .unwrap();
    let pub_view = evaluate_beacon(
        &public_beacon,
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
        "ephem2",
        &[],
        now,
    )
    .unwrap();
    assert!(!pub_view.trusted);
    assert_eq!(pub_view.nickname, "PublicPC");

    assert!(evaluate_beacon(
        &public_beacon,
        "203.0.113.20".parse().unwrap(),
        "ephem2",
        &[],
        now
    )
    .is_none());
}

#[tokio::test]
async fn test_three_tier_visibility_and_lan_discovery() {
    // 4) Live loopback UDP multicast discovery between two services!
    let dir = TempDir::new().unwrap();
    let store_a = StateStore::open(&dir.path().join("a.db")).unwrap();
    let store_b = StateStore::open(&dir.path().join("b.db")).unwrap();
    let port = 47552;
    let mcast = Ipv4Addr::new(239, 255, 77, 85);

    let svc_a = LanDiscoveryService::start(
        port,
        mcast,
        VisibilityMode::Everyone,
        "WinNode".into(),
        51001,
        store_a,
    )
    .await
    .unwrap();
    let svc_b = LanDiscoveryService::start(
        port,
        mcast,
        VisibilityMode::Everyone,
        "HarmonyNode".into(),
        51002,
        store_b,
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(250)).await;
    let found_by_a = svc_a.list_devices();
    let found_by_b = svc_b.list_devices();
    assert!(found_by_a
        .iter()
        .any(|d| d.nickname == "HarmonyNode" && d.port == 51002));
    assert!(found_by_b
        .iter()
        .any(|d| d.nickname == "WinNode" && d.port == 51001));

    svc_a.shutdown().await;
    svc_b.shutdown().await;
}

#[tokio::test]
async fn test_per_device_trusted_auto_accept_and_folder_adaptive_compression() {
    let dir = TempDir::new().unwrap();
    let server_id = DeviceIdentity::generate("WinPC").unwrap();
    let client_id = DeviceIdentity::generate("Phone").unwrap();
    let secret = [99u8; 32];

    let default_recv = dir.path().join("default_recv");
    let custom_auto_recv = dir.path().join("trusted_auto_recv");
    std::fs::create_dir_all(&default_recv).unwrap();
    std::fs::create_dir_all(&custom_auto_recv).unwrap();

    // Pre-create an existing folder `ProjectA` with a precious file to verify non-overwriting rename!
    let existing_proj = custom_auto_recv.join("ProjectA");
    std::fs::create_dir_all(&existing_proj).unwrap();
    std::fs::write(existing_proj.join("keep_me.txt"), b"original-data").unwrap();

    let server_store = StateStore::open(&dir.path().join("srv.db")).unwrap();
    server_store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: client_id.fingerprint.clone(),
            display_name: "Phone".into(),
            session_id: "s-auto".into(),
            session_secret: secret,
            paired_at: now_unix_secs(),
            trusted: true,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();

    // Server requires explicit confirmation unless per-device auto_accept is enabled!
    let server = start_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        receive_dir: default_recv.clone(),
        identity: server_id.clone(),
        store: server_store.clone(),
        accept_policy: AcceptPolicy::RejectAll("manual confirm required".into()),
        fault_injector: FaultInjector::none(),
    })
    .await
    .unwrap();

    let client = ZTransferClient::new(
        server.local_addr,
        client_id.clone(),
        server_id.fingerprint.clone(),
        secret,
    )
    .unwrap();

    // Build realistic folder `ProjectA` containing:
    // - 2 empty directories (`empty_top`, `nested/deep_empty`)
    // - 35 small compressible files (< 1 MiB) -> Tier-3 SmallFileBundle + Zstd
    // - 1 large compressible `.log` (1.5 MiB) -> Tier-2 Zstd active
    // - 1 large pre-compressed `.mp4` (1.2 MiB random) -> Tier-1 fast-skip Raw
    // - 1 large incompressible `.bin` (1.2 MiB random) -> Tier-2 probe auto-downgrades to Raw
    let proj = dir.path().join("src").join("ProjectA");
    std::fs::create_dir_all(proj.join("empty_top")).unwrap();
    std::fs::create_dir_all(proj.join("nested").join("deep_empty")).unwrap();
    std::fs::create_dir_all(proj.join("src_code")).unwrap();

    let mut expected_hashes = Vec::new();
    for i in 0..35 {
        let rel = format!("src_code/mod_{i:02}.json");
        let p = proj.join(&rel);
        std::fs::write(&p, highly_compressible_log(8192 + i * 137)).unwrap();
        expected_hashes.push((rel, compute_file_sha256(&p).unwrap().1));
    }

    let big_log = proj.join("app.log");
    std::fs::write(&big_log, highly_compressible_log(1500 * 1024)).unwrap();
    expected_hashes.push(("app.log".into(), compute_file_sha256(&big_log).unwrap().1));

    let big_mp4 = proj.join("clip.mp4");
    std::fs::write(&big_mp4, deterministic_random(1200 * 1024, 17)).unwrap();
    expected_hashes.push(("clip.mp4".into(), compute_file_sha256(&big_mp4).unwrap().1));

    let big_bin = proj.join("random.bin");
    std::fs::write(&big_bin, deterministic_random(1200 * 1024, 23)).unwrap();
    expected_hashes.push((
        "random.bin".into(),
        compute_file_sha256(&big_bin).unwrap().1,
    ));

    // Before enabling auto_accept, server rejects because policy requires manual confirmation.
    let rejected = client
        .upload_paths(
            "batch-rej".into(),
            std::slice::from_ref(&proj),
            512 * 1024,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .await;
    assert!(matches!(rejected, Err(CoreError::TransferRejected(_))));

    // Enable per-device auto_accept into `custom_auto_recv` for this trusted peer!
    server_store
        .set_peer_auto_accept(
            &client_id.fingerprint,
            true,
            Some(custom_auto_recv.to_str().unwrap()),
        )
        .unwrap();

    let batch_summary = client
        .upload_paths(
            "batch-ok-1".into(),
            std::slice::from_ref(&proj),
            512 * 1024,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .await
        .unwrap();

    // Top-level folder renamed cleanly to `ProjectA (1)` while original `ProjectA/keep_me.txt` stays intact!
    assert_eq!(
        batch_summary.resolved_root_folder.as_deref(),
        Some("ProjectA (1)")
    );
    assert_eq!(batch_summary.empty_dirs_created, 2);
    assert_eq!(batch_summary.small_bundles_sent, 1);
    assert_eq!(batch_summary.large_files_sent, 3);
    assert!(
        batch_summary.compression_saved_bytes > 1024 * 1024,
        "expected >1 MiB saved via adaptive compression on logs + small-file bundle"
    );

    assert_eq!(
        std::fs::read(existing_proj.join("keep_me.txt")).unwrap(),
        b"original-data"
    );

    let dest_root = custom_auto_recv.join("ProjectA (1)");
    assert!(dest_root.join("empty_top").is_dir());
    assert!(dest_root.join("nested").join("deep_empty").is_dir());

    for (rel, exp_sha) in expected_hashes {
        let actual_path = dest_root.join(&rel);
        assert!(actual_path.is_file(), "missing delivered file {rel}");
        let (_, act_sha) = compute_file_sha256(&actual_path).unwrap();
        assert_eq!(act_sha, exp_sha, "SHA-256 mismatch for {rel}");
    }

    // Revoking trust automatically clears auto_accept.
    server_store
        .set_peer_trust(&client_id.fingerprint, false)
        .unwrap();
    let updated = server_store
        .get_paired_peer(&client_id.fingerprint)
        .unwrap()
        .unwrap();
    assert!(!updated.trusted);
    assert!(!updated.auto_accept);

    server.shutdown().await;
}

#[test]
fn test_adaptive_compressor_three_tier_decisions() {
    // Tier 1: pre-compressed extensions skip compression immediately.
    assert!(is_precompressed_extension("video/vacation.MP4"));
    assert!(is_precompressed_extension("archive.zip"));
    assert!(!is_precompressed_extension("logs/server.log"));

    let mut mp4_comp = AdaptiveCompressor::for_path("movie.mp4");
    assert!(!mp4_comp.is_compression_active());
    let enc_mp4 = mp4_comp.encode(&highly_compressible_log(64 * 1024), None);
    assert_eq!(enc_mp4.algo, CompressionAlgo::None);

    // Tier 2a: random incompressible bytes with unknown extension auto-downgrade to Raw.
    let mut bin_comp = AdaptiveCompressor::for_path("opaque.dat");
    assert!(bin_comp.is_compression_active());
    let enc_bin = bin_comp.encode(&deterministic_random(64 * 1024, 5), None);
    assert_eq!(enc_bin.algo, CompressionAlgo::None);
    assert!(!bin_comp.is_compression_active());

    // Tier 2b: compressible text with normal Wi-Fi speed activates Zstd level 1.
    let mut txt_comp = AdaptiveCompressor::for_path("notes.txt");
    let enc_txt = txt_comp.encode(&highly_compressible_log(128 * 1024), Some(50_000_000.0));
    assert_eq!(enc_txt.algo, CompressionAlgo::Zstd);
    assert!(enc_txt.wire_bytes.len() < 16 * 1024);
}

#[tokio::test]
async fn test_qr_code_auth_one_click_transfer_and_replay_rejection() {
    let dir = TempDir::new().unwrap();
    let pc_data = dir.path().join("pc_data");
    let pc_recv = dir.path().join("pc_recv");
    let phone_data = dir.path().join("phone_data");
    let phone_recv = dir.path().join("phone_recv");

    let pc = ztransfer_core::engine::ZTransferEngine::start(
        pc_data,
        pc_recv.clone(),
        "Win-PC".into(),
        0,
    )
    .await
    .unwrap();
    let phone = ztransfer_core::engine::ZTransferEngine::start(
        phone_data,
        phone_recv,
        "Harmony-Phone".into(),
        0,
    )
    .await
    .unwrap();

    // Generate QR offer on PC and ensure loopback address is included for deterministic local test.
    let mut offer = pc.generate_qr_pairing(Some(300), true);
    let parsed_orig = ztransfer_core::qr_pair::parse_qr_uri(&offer.qr_uri).unwrap();
    offer.qr_uri = ztransfer_core::qr_pair::encode_qr_uri(
        &parsed_orig.responder_fingerprint,
        &parsed_orig.token_hex,
        parsed_orig.port,
        &["127.0.0.1".to_string()],
        &parsed_orig.nickname,
        parsed_orig.expires_at_unix,
    );

    // Prepare a test file on Phone
    let src_file = dir.path().join("qr_photo.bin");
    let payload = deterministic_random(256 * 1024, 42);
    std::fs::write(&src_file, &payload).unwrap();
    let (_, expected_sha) = compute_file_sha256(&src_file).unwrap();

    // Phone scans QR -> authenticates via pinned mTLS 1.3 and immediately kicks off transfer!
    let res = phone
        .connect_via_qr(&offer.qr_uri, vec![src_file.clone()], true)
        .await
        .expect("QR auth and one-click send should succeed");
    assert_eq!(res.peer_fingerprint, pc.identity.fingerprint);
    assert_eq!(res.peer_nickname, "Win-PC");
    assert!(res.trusted);
    assert!(res.batch_id.is_some());

    // Replay of the exact same QR URI must be rejected immediately!
    let replay = phone.connect_via_qr(&offer.qr_uri, vec![], true).await;
    assert!(replay.is_err(), "replaying single-use QR token must fail");

    // PC approves incoming transfer request (or auto-accept if enabled) and verifies file arrives intact.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snap = pc.state_snapshot();
        for req in &snap.pending_incoming_transfers {
            pc.decide_incoming_transfer(&req.request_id, true);
        }
        let dest = pc_recv.join("qr_photo.bin");
        if dest.is_file() {
            let (_, actual_sha) = compute_file_sha256(&dest).unwrap();
            if actual_sha == expected_sha {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for QR one-click transfer to complete; pc_pending={:?}, pc_tx={:?}, phone_tx={:?}",
            snap.pending_incoming_transfers,
            snap.transfers,
            phone.state_snapshot().transfers
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    phone.shutdown().await;
    pc.shutdown().await;
}

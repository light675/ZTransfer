// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use bytes::Bytes;
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::TempDir;
use ztransfer_core::ble::{
    BleAdvertisement, BleCapabilities, NetworkHint, NetworkHintKind, PairingBootstrap,
};
use ztransfer_core::client::{UploadOptions, ZTransferClient};
use ztransfer_core::crypto::{
    derive_session_secret, issue_transfer_token, now_unix_secs, verify_transfer_token,
    DeviceIdentity,
};
use ztransfer_core::error::CoreError;
use ztransfer_core::fault::FaultInjector;
use ztransfer_core::network::{
    select_transport_link, DiscoveryState, NetworkCapabilities, NetworkSessionGuard,
    TransportLinkMode,
};
use ztransfer_core::path_safety::{resolve_safe_destination, validate_relative_path};
use ztransfer_core::protocol::{
    ConflictPolicy, FileManifest, TransferDirection, DEFAULT_CHUNK_SIZE,
};
use ztransfer_core::server::{start_server, AcceptPolicy, ServerConfig};
use ztransfer_core::storage::{
    build_file_manifest, compute_file_sha256, open_staging_file, read_exact_at, sha256_bytes,
    staging_temp_path, write_all_at,
};
use ztransfer_core::store::{PairedPeer, StateStore, TransferRecord};

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut state: u32 = u32::from(seed).wrapping_mul(2654435761) ^ 0x9e3779b9;
    for b in &mut out {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }
    out
}

async fn setup_paired_env(
    accept_policy: AcceptPolicy,
    fault_injector: FaultInjector,
) -> (
    TempDir,
    DeviceIdentity,
    DeviceIdentity,
    StateStore,
    ztransfer_core::server::RunningServer,
    ZTransferClient,
) {
    let dir = TempDir::new().unwrap();
    let server_id = DeviceIdentity::generate("Windows PC").unwrap();
    let client_id = DeviceIdentity::generate("Harmony Phone").unwrap();
    let secret = derive_session_secret(
        "0123456789abcdef0123456789abcdef",
        "sess-core-test",
        &server_id.fingerprint,
        &client_id.fingerprint,
    );

    let store = StateStore::open(&dir.path().join("server.db")).unwrap();
    store
        .upsert_paired_peer(&PairedPeer {
            peer_fingerprint: client_id.fingerprint.clone(),
            display_name: client_id.display_name.clone(),
            session_id: "sess-core-test".into(),
            session_secret: secret,
            paired_at: now_unix_secs(),
            trusted: true,
            auto_accept: false,
            default_save_dir: None,
        })
        .unwrap();

    let server = start_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        receive_dir: dir.path().join("recv"),
        identity: server_id.clone(),
        store: store.clone(),
        accept_policy,
        fault_injector,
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

    (dir, server_id, client_id, store, server, client)
}

#[tokio::test]
async fn test_empty_file_transfer() {
    let (dir, _sid, _cid, _store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let src = dir.path().join("empty.bin");
    std::fs::write(&src, b"").unwrap();
    let (_, expected_sha) = compute_file_sha256(&src).unwrap();

    let summary = client
        .upload_file(UploadOptions {
            transfer_id: "tx-empty-1".into(),
            source_path: src,
            relative_path: "empty.bin".into(),
            chunk_size: 4096,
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

    assert_eq!(summary.total_bytes, 0);
    assert_eq!(summary.chunks_transferred, 0);
    assert_eq!(summary.final_sha256, expected_sha);
    let (recv_size, recv_sha) = compute_file_sha256(Path::new(&summary.final_path)).unwrap();
    assert_eq!(recv_size, 0);
    assert_eq!(recv_sha, expected_sha);

    server.shutdown().await;
}

#[tokio::test]
async fn test_chunk_boundaries_minus_exact_plus_one() {
    let (dir, _sid, _cid, _store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let chunk_size: u32 = 16 * 1024;

    for (idx, size) in [
        (chunk_size - 1) as usize,
        chunk_size as usize,
        (chunk_size + 1) as usize,
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("boundary_{idx}_{size}.bin");
        let src = dir.path().join(&name);
        std::fs::write(&src, deterministic_bytes(size, idx as u8 + 7)).unwrap();
        let (_, expected_sha) = compute_file_sha256(&src).unwrap();

        let summary = client
            .upload_file(UploadOptions {
                transfer_id: format!("tx-boundary-{idx}"),
                source_path: src,
                relative_path: name,
                chunk_size,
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

        assert_eq!(summary.total_bytes, size as u64);
        assert_eq!(summary.final_sha256, expected_sha);
        let (actual_size, actual_sha) =
            compute_file_sha256(Path::new(&summary.final_path)).unwrap();
        assert_eq!(actual_size, size as u64);
        assert_eq!(actual_sha, expected_sha);
    }

    server.shutdown().await;
}

// Avoid allocating gigabytes of zeroes per test on NTFS. This controls
// only newly created test fixtures and never changes production files.
fn sparse_fixture(_file: &File) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::{Ioctl::FSCTL_SET_SPARSE, IO::DeviceIoControl};
        let mut returned = 0;
        // SAFETY: synchronous ioctl, valid borrowed handle, no input or output buffers.
        unsafe {
            DeviceIoControl(
                _file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
        }
    }
}

#[tokio::test]
async fn test_over_4gib_64bit_offset_storage_sqlite_and_mtls_chunk_put() {
    let (dir, _sid, _cid, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;

    // 4 GiB + 32 MiB = 4_328_521_728 bytes (> u32::MAX)
    let size_bytes: u64 = (4u64 * 1024 * 1024 * 1024) + (32u64 * 1024 * 1024);
    let chunk_size: u32 = DEFAULT_CHUNK_SIZE; // 8 MiB
    let total_chunks = FileManifest::compute_total_chunks(size_bytes, chunk_size).unwrap();
    assert_eq!(total_chunks, 516); // 512 chunks = 4 GiB, + 4 chunks = 32 MiB

    // Create sparse >4 GiB file on Linux and write real non-zero data at offsets crossing 4 GiB.
    let sparse_path = dir.path().join("sparse_over_4gib.bin");
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(&sparse_path)
        .unwrap();
    sparse_fixture(&f);
    f.set_len(size_bytes).unwrap();

    let chunk_511_offset = 511u64 * u64::from(chunk_size); // 4 GiB - 8 MiB
    let chunk_512_offset = 512u64 * u64::from(chunk_size); // exact 4 GiB (0x1_0000_0000)
    let chunk_515_offset = 515u64 * u64::from(chunk_size); // 4 GiB + 24 MiB (final chunk)
    assert!(chunk_512_offset > u64::from(u32::MAX));

    let payload_512 = deterministic_bytes(chunk_size as usize, 42);
    let payload_515 = deterministic_bytes(chunk_size as usize, 99);
    write_all_at(&f, chunk_512_offset, &payload_512).unwrap();
    write_all_at(&f, chunk_515_offset, &payload_515).unwrap();
    f.sync_data().unwrap();
    drop(f);

    // Verify manifest & 64-bit chunk_bounds above 4 GiB without reading whole file into RAM.
    let manifest = build_file_manifest(&sparse_path, "sparse_over_4gib.bin", chunk_size).unwrap();
    assert_eq!(manifest.size_bytes, size_bytes);
    assert_eq!(
        manifest.chunk_bounds(511).unwrap(),
        (chunk_511_offset, chunk_size)
    );
    assert_eq!(
        manifest.chunk_bounds(512).unwrap(),
        (chunk_512_offset, chunk_size)
    );
    assert_eq!(
        manifest.chunk_bounds(515).unwrap(),
        (chunk_515_offset, chunk_size)
    );

    // Register transfer in server store directly & PUT chunk 512 and chunk 515 over real mTLS!
    let transfer_id = "tx-over-4gib";
    let temp_path = staging_temp_path(&dir.path().join("recv"), transfer_id).unwrap();
    sparse_fixture(&open_staging_file(&temp_path).unwrap());
    store
        .create_transfer(&TransferRecord {
            transfer_id: transfer_id.into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: client
                .make_auth_token(transfer_id, TransferDirection::Upload, 60)
                .len()
                .to_string(), // overwritten below
            manifest: manifest.clone(),
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp_path.to_string_lossy().to_string(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();

    // Update peer_fingerprint to actual client fingerprint from paired_peers.
    let paired = store.list_paired_peers().unwrap();
    let client_fp = paired[0].peer_fingerprint.clone();
    // Re-create cleanly with exact client_fp under a fresh transfer_id.
    let tid2 = "tx-over-4gib-mtls";
    let temp_path2 = staging_temp_path(&dir.path().join("recv"), tid2).unwrap();
    sparse_fixture(&open_staging_file(&temp_path2).unwrap());
    store
        .create_transfer(&TransferRecord {
            transfer_id: tid2.into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: client_fp,
            manifest: manifest.clone(),
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp_path2.to_string_lossy().to_string(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();

    let token = client.make_auth_token(tid2, TransferDirection::Upload, 300);
    let sha_512 = sha256_bytes(&payload_512);
    let ack_512 = client
        .put_chunk_raw(
            tid2,
            512,
            chunk_512_offset,
            chunk_size,
            &sha_512,
            &manifest.file_version_hash,
            &token,
            Bytes::from(payload_512.clone()),
        )
        .await
        .unwrap();
    assert!(ack_512.committed);

    let sha_515 = sha256_bytes(&payload_515);
    let ack_515 = client
        .put_chunk_raw(
            tid2,
            515,
            chunk_515_offset,
            chunk_size,
            &sha_515,
            &manifest.file_version_hash,
            &token,
            Bytes::from(payload_515.clone()),
        )
        .await
        .unwrap();
    assert!(ack_515.committed);

    // Read back exact bytes from receiver's staging file at >4 GiB offsets!
    let staged = File::open(&temp_path2).unwrap();
    let read_512 = read_exact_at(&staged, chunk_512_offset, chunk_size as usize).unwrap();
    let read_515 = read_exact_at(&staged, chunk_515_offset, chunk_size as usize).unwrap();
    assert_eq!(sha256_bytes(&read_512), sha_512);
    assert_eq!(sha256_bytes(&read_515), sha_515);

    // Verify SQLite committed list preserved both >4 GiB chunk indices.
    let status = client.get_status(tid2).await.unwrap();
    assert_eq!(status.committed_chunks, vec![512, 515]);
    assert_eq!(status.committed_bytes, 2 * u64::from(chunk_size));

    server.shutdown().await;
}

#[tokio::test]
async fn test_out_of_order_duplicate_and_bad_digest_chunks() {
    let (dir, _sid, _cid, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let chunk_size: u32 = 8 * 1024;
    let src = dir.path().join("ooo.bin");
    let data = deterministic_bytes((chunk_size as usize) * 4 + 1234, 19); // 5 chunks (0..=4)
    std::fs::write(&src, &data).unwrap();
    let (_, expected_sha) = compute_file_sha256(&src).unwrap();

    // Send chunks completely out of order AND with duplicates!
    let summary = client
        .upload_file(UploadOptions {
            transfer_id: "tx-ooo".into(),
            source_path: src.clone(),
            relative_path: "ooo.bin".into(),
            chunk_size,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 1,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: Some(vec![4, 1, 3, 1, 0, 4, 2]),
            override_auth_token: None,
            progress_cb: None,
        })
        .await
        .unwrap();

    assert_eq!(summary.final_sha256, expected_sha);
    let (_, recv_sha) = compute_file_sha256(Path::new(&summary.final_path)).unwrap();
    assert_eq!(recv_sha, expected_sha);

    // Now test corrupt chunk digest rejection and out-of-bounds offset rejection.
    let manifest = build_file_manifest(&src, "bad.bin", chunk_size).unwrap();
    let tid = "tx-bad-chunk";
    let token = client.make_auth_token(tid, TransferDirection::Upload, 300);
    // A cancelled operation must not create even an empty remote job.
    let err = client
        .upload_file(UploadOptions {
            transfer_id: tid.into(),
            source_path: src.clone(),
            relative_path: "bad.bin".into(),
            chunk_size,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 0,
            cancel_flag: Arc::new(AtomicBool::new(true)),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        })
        .await;
    assert!(matches!(err, Err(CoreError::Cancelled)));
    assert!(store.get_transfer(tid).unwrap().is_none());

    // Prepare an independent, active receiver fixture for raw PUT tests.
    let temp_path = staging_temp_path(&dir.path().join("recv"), tid).unwrap();
    open_staging_file(&temp_path).unwrap();
    store
        .create_transfer(&TransferRecord {
            transfer_id: tid.into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: store.list_paired_peers().unwrap()[0]
                .peer_fingerprint
                .clone(),
            manifest: manifest.clone(),
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp_path.to_string_lossy().into_owned(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();
    let chunk0 = Bytes::from(data[..chunk_size as usize].to_vec());
    // 1) Bad SHA-256 -> ChecksumMismatch
    let bad_sha_err = client
        .put_chunk_raw(
            tid,
            0,
            0,
            chunk_size,
            "0000000000000000000000000000000000000000000000000000000000000000",
            &manifest.file_version_hash,
            &token,
            chunk0.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_sha_err, CoreError::ChecksumMismatch(_)));

    // 2) Wrong offset -> InvalidChunkBounds
    let bad_off_err = client
        .put_chunk_raw(
            tid,
            0,
            999,
            chunk_size,
            &sha256_bytes(&chunk0),
            &manifest.file_version_hash,
            &token,
            chunk0.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_off_err, CoreError::InvalidChunkBounds(_)));

    // 3) Commit chunk 0 legitimately, then attempt conflicting chunk 0 -> ChunkConflict
    client
        .put_chunk_raw(
            tid,
            0,
            0,
            chunk_size,
            &sha256_bytes(&chunk0),
            &manifest.file_version_hash,
            &token,
            chunk0,
        )
        .await
        .unwrap();

    let mut mutated = data[..chunk_size as usize].to_vec();
    mutated[0] ^= 0xff;
    let conflict_err = client
        .put_chunk_raw(
            tid,
            0,
            0,
            chunk_size,
            &sha256_bytes(&mutated),
            &manifest.file_version_hash,
            &token,
            Bytes::from(mutated),
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict_err, CoreError::ChunkConflict(_)));

    // Verify original committed chunk 0 bytes on disk were NOT corrupted by the rejected conflict!
    let rec = store.get_transfer(tid).unwrap().unwrap();
    let on_disk = std::fs::read(&rec.temp_path).unwrap();
    assert_eq!(
        &on_disk[..chunk_size as usize],
        &data[..chunk_size as usize]
    );

    // An otherwise authentic late write cannot change the staged file
    // after a pause. Validate both the SQLite count and the actual bytes.
    client.cancel_upload(tid, false).await.unwrap();
    let late = Bytes::copy_from_slice(&data[chunk_size as usize..2 * chunk_size as usize]);
    let error = client
        .put_chunk_raw(
            tid,
            1,
            chunk_size.into(),
            chunk_size,
            &sha256_bytes(&late),
            &manifest.file_version_hash,
            &token,
            late,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::InvalidState(_)));
    assert_eq!(std::fs::read(&rec.temp_path).unwrap(), on_disk);
    assert_eq!(
        store.get_transfer(tid).unwrap().unwrap().committed_bytes,
        chunk_size as u64
    );
    server.shutdown().await;
}

#[tokio::test]
async fn test_receiver_rejection_and_security_boundaries() {
    let (dir, server_id, client_id, _store, server, client) = setup_paired_env(
        AcceptPolicy::RejectAll("user declined transfer".into()),
        FaultInjector::none(),
    )
    .await;

    let src = dir.path().join("secret.bin");
    std::fs::write(&src, deterministic_bytes(8192, 5)).unwrap();

    // 1) Receiver declines -> TransferRejected, zero files delivered!
    let err = client
        .upload_file(UploadOptions {
            transfer_id: "tx-rejected".into(),
            source_path: src.clone(),
            relative_path: "secret.bin".into(),
            chunk_size: 4096,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::TransferRejected(_)));
    assert!(!dir.path().join("recv").join("secret.bin").exists());

    // 2) Expired transfer token -> AuthInvalidOrExpired!
    let secret = derive_session_secret(
        "0123456789abcdef0123456789abcdef",
        "sess-core-test",
        &server_id.fingerprint,
        &client_id.fingerprint,
    );
    let expired_token = issue_transfer_token(
        &secret,
        "tx-expired",
        &client_id.fingerprint,
        &server_id.fingerprint,
        TransferDirection::Upload,
        now_unix_secs() - 60,
    );
    let exp_err = client
        .upload_file(UploadOptions {
            transfer_id: "tx-expired".into(),
            source_path: src.clone(),
            relative_path: "secret.bin".into(),
            chunk_size: 4096,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: None,
            override_auth_token: Some(expired_token),
            progress_cb: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(exp_err, CoreError::AuthInvalidOrExpired(_)));

    // 3) Unpaired impersonator with IDENTICAL display name ("Harmony Phone") fails mTLS!
    let impostor_id = DeviceIdentity::generate("Harmony Phone").unwrap();
    assert_ne!(impostor_id.fingerprint, client_id.fingerprint);
    let impostor_client = ZTransferClient::new(
        server.local_addr,
        impostor_id,
        server_id.fingerprint.clone(),
        secret,
    )
    .unwrap();
    assert!(impostor_client.health().await.is_err());

    // 4) Wrong pinned server fingerprint fails client mTLS check!
    let wrong_pin = "f".repeat(64);
    let bad_pin_client =
        ZTransferClient::new(server.local_addr, client_id, wrong_pin, secret).unwrap();
    assert!(bad_pin_client.health().await.is_err());

    server.shutdown().await;
}

#[test]
fn test_path_safety_symlink_escape_reserved_names_and_conflicts() {
    let bad_paths = [
        "",
        "/etc/passwd",
        "\\windows\\system32\\cmd.exe",
        "C:\\evil.txt",
        "c:evil.txt",
        "../escape.bin",
        "sub/../../escape.bin",
        "sub\\..\\escape.bin",
        "CON",
        "con.txt",
        "PRN.mp4",
        "AUX",
        "NUL",
        "COM1.log",
        "LPT9.bin",
        "trailing_dot.",
        "trailing_space ",
        "has\0null.bin",
        "bad:colon.bin",
    ];
    for p in bad_paths {
        assert!(
            validate_relative_path(p).is_err(),
            "expected path '{p}' to be rejected"
        );
    }

    assert!(validate_relative_path("videos/2026/holiday_4k.mp4").is_ok());

    let dir = TempDir::new().unwrap();
    let recv = dir.path().join("recv");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&recv).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    // Symlink escape test on Unix.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, recv.join("linkdir")).unwrap();
        let err = resolve_safe_destination(&recv, "linkdir/pwned.txt", ConflictPolicy::Rename)
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidPath(_)));
    }

    // Same-name & case-insensitive collision: default Rename never overwrites!
    std::fs::write(recv.join("Report.PDF"), b"original").unwrap();
    let resolved = resolve_safe_destination(&recv, "report.pdf", ConflictPolicy::Rename).unwrap();
    assert_eq!(resolved.file_name().unwrap(), "report (1).pdf");
    assert_eq!(std::fs::read(recv.join("Report.PDF")).unwrap(), b"original");

    // Reject policy rejects case-insensitive collision.
    let rej = resolve_safe_destination(&recv, "report.pdf", ConflictPolicy::Reject).unwrap_err();
    assert!(matches!(rej, CoreError::InvalidPath(_)));
}

#[test]
fn test_ble_privacy_pairing_qr_token_scope_and_network_guard() {
    // BLE advertisement is strictly 12 bytes with rotating random IDs and zero PII.
    let adv1 = BleAdvertisement::generate(BleCapabilities::new(
        BleCapabilities::WIFI_DIRECT_CLIENT | BleCapabilities::READY_FOR_PAIRING,
    ));
    let adv2 = BleAdvertisement::generate(BleCapabilities::new(
        BleCapabilities::WIFI_DIRECT_CLIENT | BleCapabilities::READY_FOR_PAIRING,
    ));
    let raw1 = adv1.encode();
    let raw2 = adv2.encode();
    assert_eq!(raw1.len(), 12);
    assert_ne!(raw1, raw2);
    assert_eq!(BleAdvertisement::decode(&raw1).unwrap(), adv1);
    assert!(BleAdvertisement::decode(&[1, 2, 3]).is_err());

    // Pairing bootstrap QR URI round-trip & expiry validation.
    let now = now_unix_secs();
    let fp = "a".repeat(64);
    let bootstrap = PairingBootstrap {
        version: 1,
        session_id: "sess-123".into(),
        peer_fingerprint: fp.clone(),
        display_label: "My PC".into(),
        pairing_nonce: "0123456789abcdef0123456789abcdef".into(),
        expires_at_unix: now + 120,
        network_hints: vec![NetworkHint {
            kind: NetworkHintKind::WifiDirectLegacyAp,
            host: "192.168.137.1".into(),
            port: 47443,
            ssid: Some("DIRECT-ZT-1234".into()),
            interface_name: Some("Wi-Fi Direct".into()),
        }],
    };
    let uri = bootstrap.to_qr_uri().unwrap();
    assert_eq!(PairingBootstrap::from_qr_uri(&uri, now).unwrap(), bootstrap);
    assert!(PairingBootstrap::from_qr_uri(&uri, now + 300).is_err());

    // Scoped transfer token rejects wrong transfer_id / wrong direction / wrong peer.
    let secret = [7u8; 32];
    let tok = issue_transfer_token(
        &secret,
        "tx-1",
        "sender_a",
        "receiver_b",
        TransferDirection::Upload,
        now + 60,
    );
    assert!(verify_transfer_token(
        &secret,
        &tok,
        "tx-1",
        "sender_a",
        "receiver_b",
        TransferDirection::Upload,
        now
    )
    .is_ok());
    assert!(verify_transfer_token(
        &secret,
        &tok,
        "tx-2",
        "sender_a",
        "receiver_b",
        TransferDirection::Upload,
        now
    )
    .is_err());
    assert!(verify_transfer_token(
        &secret,
        &tok,
        "tx-1",
        "sender_a",
        "receiver_b",
        TransferDirection::Pull,
        now
    )
    .is_err());

    // Network coordinator policy checks.
    let lan = select_transport_link(&NetworkCapabilities {
        lan_reachable: true,
        wifi_direct_legacy_supported: true,
        existing_mobile_hotspot_active: false,
        user_confirmed_network_switch: false,
    });
    assert_eq!(lan.mode, Some(TransportLinkMode::ExistingLan));
    assert!(!lan.requires_user_confirmation);
    assert!(!lan.app_owns_temporary_network);

    let wfd_unconfirmed = select_transport_link(&NetworkCapabilities {
        lan_reachable: false,
        wifi_direct_legacy_supported: true,
        existing_mobile_hotspot_active: false,
        user_confirmed_network_switch: false,
    });
    assert_eq!(
        wfd_unconfirmed.mode,
        Some(TransportLinkMode::WifiDirectLegacyAp)
    );
    assert!(wfd_unconfirmed.requires_user_confirmation);

    // Existing hotspot must NEVER be torn down.
    let hotspot = select_transport_link(&NetworkCapabilities {
        lan_reachable: false,
        wifi_direct_legacy_supported: true,
        existing_mobile_hotspot_active: true,
        user_confirmed_network_switch: true,
    });
    assert_eq!(hotspot.mode, Some(TransportLinkMode::ManualHotspot));
    assert!(!hotspot.app_owns_temporary_network);

    // BLE disconnect during active Wi-Fi transfer allows transfer to continue.
    let mut guard = NetworkSessionGuard {
        state: DiscoveryState::LinkReady,
        mode: Some(TransportLinkMode::WifiDirectLegacyAp),
        app_owns_temporary_network: true,
        ble_connected: true,
    };
    guard.on_transfer_started();
    assert_eq!(guard.state, DiscoveryState::TransferActiveScansPaused);
    assert!(guard.on_ble_disconnected());
    assert!(guard.should_teardown_network_on_close());
}

#[test]
fn test_safe_temp_cleanup_never_deletes_user_files() {
    let dir = TempDir::new().unwrap();
    let recv = dir.path().join("recv");
    std::fs::create_dir_all(&recv).unwrap();
    let user_file = recv.join("precious.mp4");
    std::fs::write(&user_file, b"do not delete").unwrap();

    let store = StateStore::open(&dir.path().join("state.db")).unwrap();
    let temp = staging_temp_path(&recv, "tx-clean").unwrap();
    std::fs::write(&temp, b"partial").unwrap();

    let manifest = build_file_manifest(&user_file, "precious.mp4", 4096).unwrap();
    store
        .create_transfer(&TransferRecord {
            transfer_id: "tx-clean".into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: "a".repeat(64),
            manifest: manifest.clone(),
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp.to_string_lossy().to_string(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();

    assert!(store.safe_cleanup_temp_file("tx-clean", &recv).unwrap());
    assert!(!temp.exists());
    assert!(user_file.exists());

    // Even if a malicious DB entry points outside .ztransfer-staging, cleanup refuses!
    store
        .create_transfer(&TransferRecord {
            transfer_id: "tx-evil".into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: "a".repeat(64),
            manifest,
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: user_file.to_string_lossy().to_string(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();

    assert!(!store.safe_cleanup_temp_file("tx-evil", &recv).unwrap());
    assert!(user_file.exists());
}

#[tokio::test]
async fn test_silent_midfile_mutation_caught_by_committed_sample_hashes() {
    use std::io::{Seek, SeekFrom, Write};
    let (dir, _sid, _cid, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;

    // 4 MiB file with 512 KiB chunks (8 chunks: 0..=7).
    // Head sample covers first 1 MiB (chunks 0..2), tail sample covers last 1 MiB (chunks 6..8).
    // Chunk 3 (offset 1.5 MiB..2.0 MiB) is strictly in the middle outside head & tail samples!
    let chunk_size: u32 = 512 * 1024;
    let total_size: usize = (chunk_size as usize) * 8;
    let src = dir.path().join("midfile.bin");
    let data = deterministic_bytes(total_size, 91);
    std::fs::write(&src, &data).unwrap();
    let orig_mtime = std::fs::metadata(&src).unwrap().modified().unwrap();

    let manifest = build_file_manifest(&src, "midfile.bin", chunk_size).unwrap();
    let tid = "tx-mid-mut";
    let temp = staging_temp_path(&dir.path().join("recv"), tid).unwrap();
    let _ = open_staging_file(&temp).unwrap();
    let paired = store.list_paired_peers().unwrap();
    store
        .create_transfer(&TransferRecord {
            transfer_id: tid.into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: paired[0].peer_fingerprint.clone(),
            manifest: manifest.clone(),
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp.to_string_lossy().to_string(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();

    // Commit chunk 3 legitimately on the server.
    let token = client.make_auth_token(tid, TransferDirection::Upload, 300);
    let offset_3 = 3u64 * u64::from(chunk_size);
    let chunk3 = &data[offset_3 as usize..(offset_3 as usize + chunk_size as usize)];
    client
        .put_chunk_raw(
            tid,
            3,
            offset_3,
            chunk_size,
            &sha256_bytes(chunk3),
            &manifest.file_version_hash,
            &token,
            Bytes::from(chunk3.to_vec()),
        )
        .await
        .unwrap();

    // Silently tamper with chunk 3 in the middle of the file AND restore original mtime!
    {
        let mut f = OpenOptions::new().write(true).open(&src).unwrap();
        f.seek(SeekFrom::Start(offset_3 + 128)).unwrap();
        f.write_all(b"SILENT_MID_EDIT").unwrap();
        f.sync_all().unwrap();
        let _ = f.set_modified(orig_mtime);
    }

    // Resume MUST catch the mismatch via committed_sample_hashes and return SourceFileChanged!
    let err = client
        .upload_file(UploadOptions {
            transfer_id: tid.into(),
            source_path: src,
            relative_path: "midfile.bin".into(),
            chunk_size,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SourceFileChanged(_)));

    server.shutdown().await;
}

#[tokio::test]
async fn every_confirmed_chunk_is_bound_to_the_source_on_resume() {
    use std::io::{Seek, SeekFrom, Write};
    let (dir, _, _, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, FaultInjector::none()).await;
    let size = 512 * 1024;
    let data = deterministic_bytes(size * 12, 79);
    let src = dir.path().join("source-v1.bin");
    std::fs::write(&src, &data).unwrap();
    let modified = std::fs::metadata(&src).unwrap().modified().unwrap();
    let manifest = build_file_manifest(&src, "source-v1.bin", size as u32).unwrap();
    let id = "confirmed-10";
    let temp = staging_temp_path(&dir.path().join("recv"), id).unwrap();
    std::fs::write(&temp, &data[..size * 10]).unwrap();
    let paired = store.list_paired_peers().unwrap().remove(0);
    store
        .create_transfer(&TransferRecord {
            transfer_id: id.into(),
            direction: TransferDirection::Upload,
            peer_fingerprint: paired.peer_fingerprint,
            manifest,
            conflict_policy: ConflictPolicy::Rename,
            status: ztransfer_core::protocol::TransferStatus::InProgress,
            committed_bytes: 0,
            temp_path: temp.to_string_lossy().into_owned(),
            candidate_final_path: None,
            final_path: None,
            final_sha256: None,
            last_error: None,
        })
        .unwrap();
    for idx in 0..10 {
        let offset = idx * size;
        store
            .record_committed_chunk(
                id,
                idx as u64,
                offset as u64,
                size as u32,
                &sha256_bytes(&data[offset..offset + size]),
            )
            .unwrap();
    }
    // Chunk 4 is outside both head/tail and the old three sampled chunks.
    let mut f = OpenOptions::new().write(true).open(&src).unwrap();
    f.seek(SeekFrom::Start((size * 4 + 7) as u64)).unwrap();
    f.write_all(b"changed").unwrap();
    f.set_modified(modified).unwrap();
    drop(f);
    let err = client
        .upload_file(UploadOptions {
            transfer_id: id.into(),
            source_path: src,
            relative_path: "source-v1.bin".into(),
            chunk_size: size as u32,
            conflict_policy: ConflictPolicy::Rename,
            token_ttl_secs: 300,
            max_retries: 0,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            custom_chunk_order: None,
            override_auth_token: None,
            progress_cb: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SourceFileChanged(_)), "{err}");
    assert_eq!(
        store.get_committed_chunks(id).unwrap().len(),
        10,
        "must stop before sending any new chunk"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn folder_crash_between_two_published_files_is_idempotent() {
    use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
    let fi = FaultInjector::with_rule(FaultRule::new(
        FaultPoint::AfterFileCommitBeforeFinalizeDb,
        Some(1),
        FaultAction::ReturnError,
    ));
    let (dir, sid, cid, store, server, client) =
        setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
    let tree = dir.path().join("draft");
    std::fs::create_dir_all(tree.join("empty")).unwrap();
    for i in 0..6 {
        std::fs::write(tree.join(format!("{i}.txt")), format!("内容 {i}")).unwrap();
    }
    let paths = [tree];
    let id = "interrupted-folder";
    let failed = client
        .upload_paths(
            id.into(),
            &paths,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .await;
    assert!(
        failed.is_err(),
        "injection after the second file must trigger"
    );
    let saved = dir.path().join("recv/draft");
    assert!(saved.join("0.txt").is_file());
    assert!(saved.join("1.txt").is_file());
    assert!(!saved.join("2.txt").exists());
    server.shutdown().await;
    drop(client);
    drop(store);
    let store = StateStore::open(&dir.path().join("server.db")).unwrap();
    let secret = store
        .get_paired_peer(&cid.fingerprint)
        .unwrap()
        .unwrap()
        .session_secret;
    let srv = start_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        receive_dir: dir.path().join("recv"),
        identity: sid.clone(),
        store: store.clone(),
        accept_policy: AcceptPolicy::RejectAll("must reuse the original consent".into()),
        fault_injector: FaultInjector::none(),
    })
    .await
    .unwrap();
    let client = ZTransferClient::new(srv.local_addr, cid, sid.fingerprint, secret).unwrap();
    for expected in [1, 0] {
        let ok = client
            .upload_paths(
                id.into(),
                &paths,
                DEFAULT_CHUNK_SIZE,
                ConflictPolicy::Rename,
                Arc::new(AtomicBool::new(false)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(ok.small_bundles_sent, expected);
        assert_eq!(std::fs::read_dir(&saved).unwrap().count(), 7);
        for i in 0..6 {
            assert_eq!(
                std::fs::read_to_string(saved.join(format!("{i}.txt"))).unwrap(),
                format!("内容 {i}")
            );
        }
        assert!(saved.join("empty").is_dir());
    }
    assert_eq!(
        store.get_batch(id).unwrap().unwrap().status.as_str(),
        "completed"
    );
    let source = paths[0].join("2.txt");
    let old = std::fs::metadata(&source).unwrap().modified().unwrap();
    std::fs::write(&source, "修改 2").unwrap();
    OpenOptions::new()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let changed = client
        .upload_paths(
            id.into(),
            &paths,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .await;
    assert!(matches!(changed, Err(CoreError::SourceFileChanged(_))));
    assert_eq!(
        std::fs::read_to_string(saved.join("2.txt")).unwrap(),
        "内容 2"
    );
    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn concurrent_folder_io_recovers_an_interrupted_group_and_skips_committed_group() {
    use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
    let fi = FaultInjector::with_rule(FaultRule::new(
        FaultPoint::AfterFileCommitBeforeFinalizeDb,
        Some(7),
        FaultAction::ReturnError,
    ));
    let (tmp, _, _, store, server, client) = setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
    let root = tmp.path().join("parallel");
    std::fs::create_dir_all(&root).unwrap();
    let files = 501;
    for index in 0..files {
        std::fs::write(
            root.join(format!("part-{index:03}.txt")),
            format!("row {index}"),
        )
        .unwrap();
    }
    let inputs = [root];
    let run = || {
        client.upload_paths(
            "parallel-folder".into(),
            &inputs,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            Arc::new(AtomicBool::new(false)),
            None,
        )
    };
    assert!(run().await.is_err());
    let interrupted = store.get_batch("parallel-folder").unwrap().unwrap();
    assert_eq!(
        interrupted.status,
        ztransfer_core::protocol::TransferStatus::PausedCancelled
    );
    let saved = tmp.path().join("recv/parallel");
    let count = std::fs::read_dir(&saved).unwrap().count();
    assert!(count > 0 && count < files);
    assert!(store
        .get_committed_bundles("parallel-folder")
        .unwrap()
        .is_empty());
    let next = run().await.unwrap();
    assert_eq!(next.small_bundles_sent, 2);
    assert_eq!(
        store.get_batch("parallel-folder").unwrap().unwrap().status,
        ztransfer_core::protocol::TransferStatus::Completed
    );
    assert_eq!(run().await.unwrap().small_bundles_sent, 0);
    assert_eq!(std::fs::read_dir(&saved).unwrap().count(), files);
    for index in 0..files {
        assert_eq!(
            std::fs::read_to_string(saved.join(format!("part-{index:03}.txt"))).unwrap(),
            format!("row {index}")
        );
    }
    let staged = tmp.path().join("recv/.ztransfer-staging");
    assert_eq!(std::fs::read_dir(staged).unwrap().count(), 0);
    assert_eq!(
        store.get_committed_bundles("parallel-folder").unwrap(),
        [0, 1]
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn disk_full_in_a_folder_member_pauses_the_visible_job_before_and_after_proposal() {
    use ztransfer_core::fault::{FaultAction, FaultPoint, FaultRule};
    use ztransfer_core::protocol::TransferStatus;

    for point in [Some(0), None] {
        let fi = FaultInjector::with_rule(FaultRule::new(
            FaultPoint::SimulatedDiskFull,
            point,
            FaultAction::ReturnError,
        ));
        let (tmp, _, _, store, server, client) =
            setup_paired_env(AcceptPolicy::AutoAccept, fi).await;
        let folder = tmp.path().join("mixed");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("first.txt"), "ok").unwrap();
        let content = vec![0x61; 1024 * 1024 + 321];
        std::fs::write(folder.join("large.bin"), &content).unwrap();
        let inputs = [folder];
        let send = || {
            client.upload_paths(
                "mixed-directory".into(),
                &inputs,
                DEFAULT_CHUNK_SIZE,
                ConflictPolicy::Rename,
                Arc::new(AtomicBool::new(false)),
                None,
            )
        };
        assert!(matches!(
            send().await,
            Err(CoreError::InsufficientStorage { .. })
        ));
        assert_eq!(
            store.get_batch("mixed-directory").unwrap().unwrap().status,
            TransferStatus::PausedInsufficientStorage,
            "point {point:?}"
        );
        assert_eq!(store.get_committed_bundles("mixed-directory").unwrap(), [0]);
        let result = send().await.unwrap();
        assert_eq!(result.small_bundles_sent, 0);
        assert_eq!(
            store.get_batch("mixed-directory").unwrap().unwrap().status,
            TransferStatus::Completed
        );
        let saved = tmp.path().join("recv/mixed");
        assert_eq!(std::fs::read(saved.join("large.bin")).unwrap(), content);
        assert_eq!(std::fs::read_dir(saved).unwrap().count(), 2);
        server.shutdown().await;
    }
}

#[path = "core_suite/receive_failure.rs"]
mod receive_failure;

#[path = "core_suite/pull_window.rs"]
mod pull_window;

#[path = "core_suite/roots.rs"]
mod roots;

#[path = "core_suite/prefetch.rs"]
mod prefetch;

#[path = "core_suite/upload_version.rs"]
mod upload_version;

#[path = "core_suite/member_window.rs"]
mod member_window;

// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! True multi-process loopback integration & crash-recovery tests.
//! Every test spawns independent OS processes (`ztransfer-cli`) with zero shared memory.

use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ztransfer-cli")
}

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut state: u32 = u32::from(seed).wrapping_mul(2654435761) ^ 0x9e3779b9;
    for b in &mut out {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }
    out
}

fn run_cli_json(args: &[&str]) -> Value {
    let out = Command::new(cli_bin())
        .args(args)
        .output()
        .expect("failed to execute ztransfer-cli");
    assert!(
        out.status.success(),
        "ztransfer-cli {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("expected JSON stdout from ztransfer-cli")
}

fn run_cli_raw(args: &[&str]) -> std::process::Output {
    Command::new(cli_bin())
        .args(args)
        .output()
        .expect("failed to execute ztransfer-cli")
}

struct ServerProc {
    child: Child,
    addr: String,
}

impl ServerProc {
    fn spawn(
        identity_file: &Path,
        db: &Path,
        receive_dir: &Path,
        ready_file: &Path,
        fault_inject: Option<&str>,
    ) -> Self {
        let _ = std::fs::remove_file(ready_file);
        let mut cmd = Command::new(cli_bin());
        cmd.args([
            "serve",
            "--bind",
            "127.0.0.1:0",
            "--identity-file",
            identity_file.to_str().unwrap(),
            "--db",
            db.to_str().unwrap(),
            "--receive-dir",
            receive_dir.to_str().unwrap(),
            "--ready-file",
            ready_file.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

        if let Some(spec) = fault_inject {
            cmd.args(["--fault-inject", spec]);
        }

        let child = cmd.spawn().expect("failed to spawn ztransfer-cli serve");
        let deadline = Instant::now() + Duration::from_secs(10);
        let addr = loop {
            if let Ok(s) = std::fs::read_to_string(ready_file) {
                let trimmed = s.trim().to_string();
                if !trimmed.is_empty() {
                    break trimmed;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for ztransfer-cli serve ready_file"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        Self { child, addr }
    }

    fn wait_exit(mut self) -> std::process::ExitStatus {
        self.child.wait().expect("failed waiting for server child")
    }

    fn kill_and_wait(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct MultiProcHarness {
    dir: TempDir,
    server_id_file: PathBuf,
    client_id_file: PathBuf,
    server_db: PathBuf,
    client_db: PathBuf,
    server_recv: PathBuf,
    client_recv: PathBuf,
    server_fp: String,
    client_fp: String,
}

impl MultiProcHarness {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let server_id_file = dir.path().join("server-id.json");
        let client_id_file = dir.path().join("client-id.json");
        let server_db = dir.path().join("server.db");
        let client_db = dir.path().join("client.db");
        let server_recv = dir.path().join("server_recv");
        let client_recv = dir.path().join("client_recv");
        std::fs::create_dir_all(&server_recv).unwrap();
        std::fs::create_dir_all(&client_recv).unwrap();

        let s_json = run_cli_json(&[
            "init-identity",
            "--identity-file",
            server_id_file.to_str().unwrap(),
            "--display-name",
            "Windows-Test",
        ]);
        let c_json = run_cli_json(&[
            "init-identity",
            "--identity-file",
            client_id_file.to_str().unwrap(),
            "--display-name",
            "Harmony-Test",
        ]);
        let server_fp = s_json["fingerprint"].as_str().unwrap().to_string();
        let client_fp = c_json["fingerprint"].as_str().unwrap().to_string();

        let session_id = "mp-session-001";
        let nonce = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4";

        run_cli_json(&[
            "pair",
            "--db",
            server_db.to_str().unwrap(),
            "--local-identity",
            server_id_file.to_str().unwrap(),
            "--peer-fingerprint",
            &client_fp,
            "--session-id",
            session_id,
            "--pairing-nonce",
            nonce,
        ]);
        run_cli_json(&[
            "pair",
            "--db",
            client_db.to_str().unwrap(),
            "--local-identity",
            client_id_file.to_str().unwrap(),
            "--peer-fingerprint",
            &server_fp,
            "--session-id",
            session_id,
            "--pairing-nonce",
            nonce,
        ]);

        Self {
            dir,
            server_id_file,
            client_id_file,
            server_db,
            client_db,
            server_recv,
            client_recv,
            server_fp,
            client_fp,
        }
    }

    fn spawn_server(&self, ready_name: &str, fault_inject: Option<&str>) -> ServerProc {
        ServerProc::spawn(
            &self.server_id_file,
            &self.server_db,
            &self.server_recv,
            &self.dir.path().join(ready_name),
            fault_inject,
        )
    }

    fn hash_file(&self, path: &Path) -> String {
        let j = run_cli_json(&["hash-file", "--file", path.to_str().unwrap()]);
        j["sha256"].as_str().unwrap().to_string()
    }
}

fn count_delivered_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != ".ztransfer-staging")
        .count()
}

#[test]
fn test_multiprocess_bidirectional_upload_and_pull() {
    let h = MultiProcHarness::new();
    let srv = h.spawn_server("ready1", None);

    // 1) Upload direction: Client process -> Server process (64 KiB chunks, ~600 KiB file).
    let up_src = h.dir.path().join("phone_video.mp4");
    std::fs::write(&up_src, deterministic_bytes(600 * 1024 + 333, 11)).unwrap();
    let expected_up_sha = h.hash_file(&up_src);

    let up_res = run_cli_json(&[
        "send",
        "--server-addr",
        &srv.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        up_src.to_str().unwrap(),
        "--relative-path",
        "phone_video.mp4",
        "--transfer-id",
        "mp-upload-1",
        "--chunk-size",
        "65536",
    ]);
    assert_eq!(up_res["final_sha256"].as_str().unwrap(), expected_up_sha);
    let delivered_up = PathBuf::from(up_res["final_path"].as_str().unwrap());
    assert_eq!(h.hash_file(&delivered_up), expected_up_sha);

    // 2) Pull direction: Server offers PC file -> Client pulls & verifies.
    let pull_src = h.dir.path().join("pc_archive.zip");
    std::fs::write(&pull_src, deterministic_bytes(520 * 1024 + 77, 29)).unwrap();
    let expected_pull_sha = h.hash_file(&pull_src);

    run_cli_json(&[
        "offer",
        "--db",
        h.server_db.to_str().unwrap(),
        "--local-identity",
        h.server_id_file.to_str().unwrap(),
        "--peer-fingerprint",
        &h.client_fp,
        "--source-file",
        pull_src.to_str().unwrap(),
        "--relative-path",
        "pc_archive.zip",
        "--transfer-id",
        "mp-pull-1",
        "--chunk-size",
        "65536",
    ]);

    let pull_res = run_cli_json(&[
        "pull",
        "--server-addr",
        &srv.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "mp-pull-1",
        "--receive-dir",
        h.client_recv.to_str().unwrap(),
    ]);
    assert_eq!(
        pull_res["final_sha256"].as_str().unwrap(),
        expected_pull_sha
    );
    let delivered_pull = PathBuf::from(pull_res["final_path"].as_str().unwrap());
    assert_eq!(h.hash_file(&delivered_pull), expected_pull_sha);

    srv.kill_and_wait();
}

#[test]
fn test_multiprocess_crash_after_temp_write_before_fsync() {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("crash_before_fsync.bin");
    // 8 chunks of 16 KiB = 128 KiB
    std::fs::write(&src, deterministic_bytes(8 * 16 * 1024, 31)).unwrap();
    let expected_sha = h.hash_file(&src);

    let srv1 = h.spawn_server("r1", Some("after_temp_write_before_fsync:3"));
    let first = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_fsync.bin",
        "--transfer-id",
        "tx-crash-1",
        "--chunk-size",
        "16384",
    ]);
    assert!(
        !first.status.success(),
        "expected first send to fail when server crashes"
    );
    let srv_exit = srv1.wait_exit();
    assert_eq!(srv_exit.code(), Some(86));

    // Restart brand-new server process (new ephemeral port = endpoint change!)
    let srv2 = h.spawn_server("r2", None);
    let status = run_cli_json(&[
        "status",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "tx-crash-1",
    ]);
    // Chunks 0, 1, 2 committed; chunk 3 MUST NOT be marked committed!
    assert_eq!(status["committed_chunks"], serde_json::json!([0, 1, 2]));

    let resumed = run_cli_json(&[
        "send",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_fsync.bin",
        "--transfer-id",
        "tx-crash-1",
        "--chunk-size",
        "16384",
    ]);
    assert_eq!(resumed["chunks_skipped_committed"].as_u64().unwrap(), 3);
    assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 5);
    assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);
    assert_eq!(count_delivered_files(&h.server_recv), 1);

    srv2.kill_and_wait();
}

#[test]
fn test_multiprocess_crash_after_fsync_before_db_commit() {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("crash_before_db.bin");
    std::fs::write(&src, deterministic_bytes(8 * 16 * 1024, 37)).unwrap();
    let expected_sha = h.hash_file(&src);

    let srv1 = h.spawn_server("r1", Some("after_fsync_before_db_commit:4"));
    let first = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_db.bin",
        "--transfer-id",
        "tx-crash-2",
        "--chunk-size",
        "16384",
    ]);
    assert!(!first.status.success());
    assert_eq!(srv1.wait_exit().code(), Some(86));

    let srv2 = h.spawn_server("r2", None);
    let status = run_cli_json(&[
        "status",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "tx-crash-2",
    ]);
    // Chunk 4 was fsynced but DB NOT committed -> must NOT be trusted as done!
    assert_eq!(status["committed_chunks"], serde_json::json!([0, 1, 2, 3]));

    let resumed = run_cli_json(&[
        "send",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_db.bin",
        "--transfer-id",
        "tx-crash-2",
        "--chunk-size",
        "16384",
    ]);
    assert_eq!(resumed["chunks_skipped_committed"].as_u64().unwrap(), 4);
    assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 4);
    assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);

    srv2.kill_and_wait();
}

#[test]
fn test_multiprocess_crash_after_db_commit_before_ack_no_retransmit() {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("crash_before_ack.bin");
    std::fs::write(&src, deterministic_bytes(8 * 16 * 1024, 41)).unwrap();
    let expected_sha = h.hash_file(&src);

    let srv1 = h.spawn_server("r1", Some("after_db_commit_before_ack:4"));
    let first = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_ack.bin",
        "--transfer-id",
        "tx-crash-3",
        "--chunk-size",
        "16384",
    ]);
    assert!(!first.status.success());
    assert_eq!(srv1.wait_exit().code(), Some(86));

    let srv2 = h.spawn_server("r2", None);
    let resumed = run_cli_json(&[
        "send",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "crash_before_ack.bin",
        "--transfer-id",
        "tx-crash-3",
        "--chunk-size",
        "16384",
    ]);
    // Chunks 0..=4 were durably committed -> MUST skip all 5 and transfer ONLY 3 remaining!
    assert_eq!(resumed["chunks_skipped_committed"].as_u64().unwrap(), 5);
    assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 3);
    assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);
    assert_eq!(count_delivered_files(&h.server_recv), 1);

    srv2.kill_and_wait();
}

#[test]
fn test_multiprocess_crash_after_file_commit_and_lost_completion_receipt() {
    for (idx, fault_spec) in [
        "after_file_commit_before_finalize_db",
        "after_finalize_db_before_ack",
    ]
    .into_iter()
    .enumerate()
    {
        let h = MultiProcHarness::new();
        let src = h.dir.path().join(format!("fin_{idx}.bin"));
        std::fs::write(&src, deterministic_bytes(5 * 16 * 1024, 53 + idx as u8)).unwrap();
        let expected_sha = h.hash_file(&src);
        let tid = format!("tx-fin-{idx}");

        let srv1 = h.spawn_server("r1", Some(fault_spec));
        let first = run_cli_raw(&[
            "send",
            "--server-addr",
            &srv1.addr,
            "--identity-file",
            h.client_id_file.to_str().unwrap(),
            "--db",
            h.client_db.to_str().unwrap(),
            "--peer-fingerprint",
            &h.server_fp,
            "--source-file",
            src.to_str().unwrap(),
            "--relative-path",
            &format!("fin_{idx}.bin"),
            "--transfer-id",
            &tid,
            "--chunk-size",
            "16384",
        ]);
        assert!(!first.status.success());
        assert_eq!(srv1.wait_exit().code(), Some(86));

        let srv2 = h.spawn_server("r2", None);
        let resumed = run_cli_json(&[
            "send",
            "--server-addr",
            &srv2.addr,
            "--identity-file",
            h.client_id_file.to_str().unwrap(),
            "--db",
            h.client_db.to_str().unwrap(),
            "--peer-fingerprint",
            &h.server_fp,
            "--source-file",
            src.to_str().unwrap(),
            "--relative-path",
            &format!("fin_{idx}.bin"),
            "--transfer-id",
            &tid,
            "--chunk-size",
            "16384",
        ]);
        assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 0);
        assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);
        assert!(resumed["already_completed"].as_bool().unwrap());
        // Must have EXACTLY 1 delivered file (zero duplicate outputs)!
        assert_eq!(count_delivered_files(&h.server_recv), 1);

        srv2.kill_and_wait();
    }
}

#[test]
fn test_multiprocess_source_mutation_halts_resume() {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("mutable.bin");
    std::fs::write(&src, deterministic_bytes(6 * 16 * 1024, 61)).unwrap();

    let srv1 = h.spawn_server("r1", Some("after_db_commit_before_ack:2"));
    let _ = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "mutable.bin",
        "--transfer-id",
        "tx-mut-1",
        "--chunk-size",
        "16384",
    ]);
    let _ = srv1.wait_exit();

    // Mutate source file before resume!
    {
        let mut f = OpenOptions::new().write(true).open(&src).unwrap();
        f.seek(SeekFrom::Start(100)).unwrap();
        f.write_all(b"MUTATED_BYTES").unwrap();
        f.sync_all().unwrap();
    }

    let srv2 = h.spawn_server("r2", None);
    let resume_attempt = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "mutable.bin",
        "--transfer-id",
        "tx-mut-1",
        "--chunk-size",
        "16384",
    ]);
    assert!(
        !resume_attempt.status.success(),
        "resume must fail when source file changed"
    );
    assert_eq!(count_delivered_files(&h.server_recv), 0);

    srv2.kill_and_wait();
}

#[test]
fn test_multiprocess_disk_full_and_corrupted_temp_recovery() {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("diskfull.bin");
    std::fs::write(&src, deterministic_bytes(6 * 16 * 1024, 71)).unwrap();
    let expected_sha = h.hash_file(&src);

    // 1) Simulated disk full on chunk 3 preserves committed chunks 0, 1, 2 in recoverable state.
    let srv1 = h.spawn_server("r1", Some("simulated_disk_full:3:error"));
    let first = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "diskfull.bin",
        "--transfer-id",
        "tx-df-1",
        "--chunk-size",
        "16384",
    ]);
    assert!(!first.status.success());

    let st = run_cli_json(&[
        "status",
        "--server-addr",
        &srv1.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "tx-df-1",
    ]);
    assert_eq!(
        st["status"].as_str().unwrap(),
        "paused_insufficient_storage"
    );
    assert_eq!(st["committed_chunks"], serde_json::json!([0, 1, 2]));
    srv1.kill_and_wait();

    // Space freed -> restart server without disk-full fault -> resumes cleanly!
    let srv2 = h.spawn_server("r2", None);
    let resumed = run_cli_json(&[
        "send",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "diskfull.bin",
        "--transfer-id",
        "tx-df-1",
        "--chunk-size",
        "16384",
    ]);
    assert_eq!(resumed["chunks_skipped_committed"].as_u64().unwrap(), 3);
    assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 3);
    assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);
    srv2.kill_and_wait();

    // 2) Corruption must be reported and must never deliver an invalid file.
    let src2 = h.dir.path().join("corrupt_me.bin");
    std::fs::write(&src2, deterministic_bytes(4 * 16 * 1024, 73)).unwrap();
    let srv3 = h.spawn_server("r3", Some("after_db_commit_before_ack:1"));
    let _ = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv3.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src2.to_str().unwrap(),
        "--relative-path",
        "corrupt_me.bin",
        "--transfer-id",
        "tx-corrupt-1",
        "--chunk-size",
        "16384",
    ]);
    let _ = srv3.wait_exit();

    // Tamper with a byte inside the staging temp file.
    let temp_file = h
        .server_recv
        .join(".ztransfer-staging")
        .join(".ztransfer.part.tx-corrupt-1");
    {
        let mut f = OpenOptions::new().write(true).open(&temp_file).unwrap();
        f.seek(SeekFrom::Start(16)).unwrap();
        f.write_all(b"CORRUPTED").unwrap();
        f.sync_all().unwrap();
    }

    let srv4 = h.spawn_server("r4", None);
    let bad_fin = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv4.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src2.to_str().unwrap(),
        "--relative-path",
        "corrupt_me.bin",
        "--transfer-id",
        "tx-corrupt-1",
        "--chunk-size",
        "16384",
    ]);
    assert!(
        !bad_fin.status.success(),
        "corrupted temp file must NOT be marked successful"
    );
    assert!(!h.server_recv.join("corrupt_me.bin").exists());
    // The next attempt must reuse intact chunk 1 and fetch only 0, 2, 3.
    let repaired = run_cli_raw(&[
        "send",
        "--server-addr",
        &srv4.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--source-file",
        src2.to_str().unwrap(),
        "--relative-path",
        "corrupt_me.bin",
        "--transfer-id",
        "tx-corrupt-1",
        "--chunk-size",
        "16384",
    ]);
    srv4.kill_and_wait();
    assert!(
        repaired.status.success(),
        "retry after reporting disk corruption failed: {}",
        String::from_utf8_lossy(&repaired.stderr)
    );
    let report: Value = serde_json::from_slice(&repaired.stdout).unwrap();
    assert_eq!(report["chunks_skipped_committed"], 1);
    assert_eq!(report["chunks_transferred"], 3);
    assert_eq!(
        std::fs::read(&src2).unwrap(),
        std::fs::read(h.server_recv.join("corrupt_me.bin")).unwrap()
    );
}

#[test]
fn test_multiprocess_pull_crash_recovery() {
    exercise_crashed_pull(16 * 1024);
}

#[test]
fn test_multiprocess_pull_window_crash_recovery() {
    exercise_crashed_pull(5 * 1024 * 1024);
}

fn exercise_crashed_pull(chunk: usize) {
    let h = MultiProcHarness::new();
    let src = h.dir.path().join("pull_resume.bin");
    std::fs::write(&src, deterministic_bytes(7 * chunk, 83)).unwrap();
    let expected_sha = h.hash_file(&src);

    run_cli_json(&[
        "offer",
        "--db",
        h.server_db.to_str().unwrap(),
        "--local-identity",
        h.server_id_file.to_str().unwrap(),
        "--peer-fingerprint",
        &h.client_fp,
        "--source-file",
        src.to_str().unwrap(),
        "--relative-path",
        "pull_resume.bin",
        "--transfer-id",
        "tx-pull-crash",
        "--chunk-size",
        &chunk.to_string(),
    ]);

    let srv = h.spawn_server("rp1", None);

    // Pull client crashes after fsync and before DB commit on chunk 3!
    let first = run_cli_raw(&[
        "pull",
        "--server-addr",
        &srv.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "tx-pull-crash",
        "--receive-dir",
        h.client_recv.to_str().unwrap(),
        "--fault-inject",
        "after_fsync_before_db_commit:3",
    ]);
    assert_eq!(first.status.code(), Some(86));

    // Restart server on a NEW port (simulating IP/endpoint change) AND resume pull in a brand-new OS process!
    srv.kill_and_wait();
    let srv2 = h.spawn_server("rp2", None);

    let resumed = run_cli_json(&[
        "pull",
        "--server-addr",
        &srv2.addr,
        "--identity-file",
        h.client_id_file.to_str().unwrap(),
        "--db",
        h.client_db.to_str().unwrap(),
        "--peer-fingerprint",
        &h.server_fp,
        "--transfer-id",
        "tx-pull-crash",
        "--receive-dir",
        h.client_recv.to_str().unwrap(),
    ]);
    assert_eq!(resumed["chunks_skipped_committed"].as_u64().unwrap(), 3);
    assert_eq!(resumed["chunks_transferred"].as_u64().unwrap(), 4);
    assert_eq!(resumed["final_sha256"].as_str().unwrap(), expected_sha);
    let delivered = PathBuf::from(resumed["final_path"].as_str().unwrap());
    assert_eq!(h.hash_file(&delivered), expected_sha);

    srv2.kill_and_wait();
}

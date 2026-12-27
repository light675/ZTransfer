// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use rusqlite::{params, Connection};
use std::time::Instant;

fn populate(path: &Path, n: i64) {
    let mut sql = Connection::open(path).unwrap();
    let tx = sql.transaction().unwrap();
    {
        let mut insert=tx.prepare(
            "INSERT INTO transfers(transfer_id,direction,peer_fingerprint,relative_path,
                size_bytes,mtime_unix_ns,chunk_size,total_chunks,head_sha256,tail_sha256,
                file_version_hash,conflict_policy,status,committed_bytes,temp_path,created_at,updated_at)
             VALUES (?1,'upload','peer',?2,0,1,16384,0,'','','','rename',?3,0,'part',1,?4)").unwrap();
        for i in 0..n {
            let status = match i {
                0 => "in_progress",
                1 => "paused_cancelled",
                _ => "completed",
            };
            insert
                .execute(params![
                    format!("receive-{i:05}"),
                    format!("假样本 {i}.txt"),
                    status,
                    i
                ])
                .unwrap();
        }
    }
    tx.execute(
        "INSERT INTO hidden_history(kind,item_id) VALUES ('receive',?1)",
        [format!("receive-{:05}", n - 1)],
    )
    .unwrap();
    tx.commit().unwrap();
}

#[tokio::test]
async fn home_poll_keeps_all_active_and_paused_jobs_and_the_same_three_recent_results() {
    let tmp = tempfile::tempdir().unwrap();
    let node = node(tmp.path(), "history").await;
    populate(&tmp.path().join("history/state.db"), 50);
    let all = node.state_snapshot();
    assert_eq!(all.transfers.len(), 49);
    let recent = node.home_snapshot();
    assert_eq!(recent.transfers.len(), 5);
    let ids = recent
        .transfers
        .iter()
        .map(|v| v.transfer_id.as_str())
        .collect::<Vec<_>>();
    assert!(ids.contains(&"receive-00000"));
    assert!(ids.contains(&"receive-00001"));
    for id in ["receive-00048", "receive-00047", "receive-00046"] {
        assert!(ids.contains(&id));
    }
    assert!(!ids.contains(&"receive-00049"));
    assert_eq!(node.state_snapshot().transfers.len(), 49);
    node.clear_history().unwrap();
    assert_eq!(node.state_snapshot().transfers.len(), 2);
    assert_eq!(node.home_snapshot().transfers.len(), 2);
    node.shutdown().await;
}

#[tokio::test]
#[ignore = "manual JSON poll benchmark using generated local history"]
async fn measure_snapshot_cost() {
    let tmp = tempfile::tempdir().unwrap();
    let node = node(tmp.path(), "history").await;
    populate(&tmp.path().join("history/state.db"), 5000);
    for mode in ["full", "home"] {
        let mut times = Vec::new();
        let mut encoded = 0;
        for _ in 0..12 {
            let start = Instant::now();
            let snapshot = match mode {
                "full" => node.state_snapshot(),
                _ => node.home_snapshot(),
            };
            encoded = serde_json::to_vec(&snapshot).unwrap().len();
            times.push(start.elapsed().as_micros());
        }
        times.sort_unstable();
        println!(
            "snapshot mode={mode} bytes={encoded} median_us={}",
            (times[5] + times[6]) / 2
        );
    }
    node.shutdown().await;
}

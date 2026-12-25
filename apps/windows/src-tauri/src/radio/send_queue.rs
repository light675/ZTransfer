// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Sequential BLE multi-select send queue (Option A).
//! Designed as a clean standalone module so future dissemination strategies
//! (e.g. epidemic/mesh relay) can be plugged in without touching BLE GATT or UI layers.

use super::ble_gatt::execute_windows_ble_send_blocking;
use super::{ble_debug_log, BleQueueTarget, WindowsRadioController};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ztransfer_core::engine::ZTransferEngine;

/// Dispatch a batch of files/folders sequentially to multiple selected BLE peers.
pub fn enqueue_ble_sequential_send(
    radio: Arc<Mutex<WindowsRadioController>>,
    engine: Arc<ZTransferEngine>,
    targets: Vec<BleQueueTarget>,
    paths: Vec<String>,
    trust_long_term: bool,
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("请至少勾选一个蓝牙设备".into());
    }
    if paths.is_empty() {
        return Err("请先选择要发送的文件或文件夹".into());
    }

    {
        let mut r = radio.lock().unwrap();
        r.ble_queue_cancel = false;
        r.ui_status.ble_error = None;
        r.ui_status.ble_queue_status = format!("蓝牙队列准备发送给 {} 台设备...", targets.len());
    }

    std::thread::spawn(move || {
        let total = targets.len();
        for (idx, target) in targets.into_iter().enumerate() {
            if radio.lock().unwrap().ble_queue_cancel {
                ble_debug_log("BLE send queue cancelled");
                break;
            }
            {
                let mut r = radio.lock().unwrap();
                r.ui_status.ble_queue_status = format!(
                    "蓝牙队列发送 ({}/{})：正在连接「{}」...",
                    idx + 1,
                    total,
                    target.nickname
                );
            }

            // If sending to a subsequent target after a previous direct-link, release previous temp Wi-Fi first.
            if idx > 0 {
                engine.stop_direct_pull_watcher();
                let mut r = radio.lock().unwrap();
                r.close_session_network();
                r.ble_queue_cancel = false;
                drop(r);
                std::thread::sleep(Duration::from_millis(800));
            }

            if let Err(err) = execute_windows_ble_send_blocking(
                radio.clone(),
                engine.clone(),
                target.ble_address.clone(),
                target.nickname.clone(),
                target.trusted_fp.clone(),
                paths.clone(),
                trust_long_term,
            ) {
                ble_debug_log(&format!(
                    "BLE queue target {}/{} ({}) failed: {err}",
                    idx + 1,
                    total,
                    target.nickname
                ));
                let mut r = radio.lock().unwrap();
                r.ui_status.ble_error = Some(format!(
                    "队列第 {}/{} 台「{}」失败：{err}",
                    idx + 1,
                    total,
                    target.nickname
                ));
                continue;
            }

            // For multi-target queues, wait briefly for outbound transfer of this peer to settle
            // before advancing to the next peer so Wi-Fi doesn't disconnect mid-transfer.
            if idx + 1 < total {
                wait_for_active_uploads(&engine, &radio, Duration::from_secs(180));
            }
        }

        let mut r = radio.lock().unwrap();
        r.ui_status.ble_queue_status.clear();
    });

    Ok(())
}

fn wait_for_active_uploads(
    engine: &Arc<ZTransferEngine>,
    radio: &Arc<Mutex<WindowsRadioController>>,
    max_wait: Duration,
) {
    let deadline = std::time::Instant::now() + max_wait;
    // Give `start_send_paths` a moment to register in outbound_transfers.
    std::thread::sleep(Duration::from_millis(1200));
    while std::time::Instant::now() < deadline {
        if radio.lock().unwrap().ble_queue_cancel {
            return;
        }
        let snap = engine.state_snapshot();
        let active_upload = snap.transfers.iter().any(|t| {
            t.direction == "upload"
                && matches!(
                    t.status.as_str(),
                    "preparing" | "awaiting_pin" | "awaiting_accept" | "in_progress"
                )
        });
        if !active_upload {
            return;
        }
        std::thread::sleep(Duration::from_millis(900));
    }
}

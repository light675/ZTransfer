// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::store::RECENT;
use std::cmp::Reverse;

fn finished(t: &LiveTransferView) -> bool {
    !t.can_resume
        && !t.can_discard
        && matches!(
            t.status.as_str(),
            "completed" | "rejected" | "failed" | "source_changed" | "cancelled"
        )
}

fn order(t: &LiveTransferView) -> (u8, Reverse<i64>, &str, &str) {
    let priority = match t.status.as_str() {
        "in_progress" | "verifying" | "saving_files" | "checking_resume" | "connecting"
        | "preparing" | "awaiting_accept" | "awaiting_pin" | "reconnecting" => 0,
        "queued" => 1,
        _ if t.can_resume => 2,
        _ => 3,
    };
    (
        priority,
        Reverse(t.updated_at),
        &t.transfer_id,
        &t.direction,
    )
}

fn outgoing(rows: &HashMap<String, LiveTransferView>, compact: bool) -> Vec<LiveTransferView> {
    if !compact {
        return rows.values().cloned().collect();
    }
    let mut jobs = Vec::new();
    let mut recent: Vec<&LiveTransferView> = Vec::with_capacity(RECENT + 1);
    for row in rows.values() {
        if !finished(row) {
            jobs.push(row.clone());
            continue;
        }
        let i = recent.partition_point(|other| order(other) < order(row));
        if i < RECENT {
            recent.insert(i, row);
            recent.truncate(RECENT);
        }
    }
    jobs.extend(recent.into_iter().cloned());
    jobs
}

impl ZTransferEngine {
    /// Preserve the full list for history, search and external callers.
    pub fn state_snapshot(&self) -> EngineStateSnapshot {
        self.snapshot(false)
    }

    /// Home only needs active and actionable jobs plus recent results.
    /// All other UI state, pairing prompts and peer identities are identical.
    pub fn home_snapshot(&self) -> EngineStateSnapshot {
        self.snapshot(true)
    }

    fn snapshot(&self, compact: bool) -> EngineStateSnapshot {
        let recv = self.receive_dir.read().unwrap().clone();
        let free = available_disk_space(&recv).unwrap_or(0);
        let peers = self.store.list_paired_peers().unwrap_or_default();
        let mut transfers = outgoing(&self.outbound_transfers.lock().unwrap(), compact);
        if transfers.iter().any(|v| v.reconnect_to.is_some()) {
            let paired: HashSet<_> = peers.iter().map(|p| p.peer_fingerprint.as_str()).collect();
            for task in &mut transfers {
                // Presence in the paired table allows a normal retry. Never
                // substitute a nearby device merely because its name matches.
                if !task.can_resume
                    || task
                        .reconnect_to
                        .as_deref()
                        .is_some_and(|fp| paired.contains(fp))
                {
                    task.reconnect_to = None;
                }
            }
        }
        let trusted_peers = peers
            .into_iter()
            .filter(|p| p.trusted)
            .map(|p| TrustedPeerView {
                fingerprint_short: p.peer_fingerprint.chars().take(12).collect(),
                fingerprint: p.peer_fingerprint,
                nickname: p.display_name,
                trusted: p.trusted,
                auto_accept: p.auto_accept,
                default_save_dir: p.default_save_dir,
            })
            .collect();

        for offer in self.store.list_all_pull_offers().unwrap_or_default() {
            let committed = if offer.status == TransferStatus::Completed {
                offer.manifest.size_bytes
            } else {
                0
            };
            transfers.push(LiveTransferView {
                transfer_id: offer.transfer_id,
                direction: "upload".into(),
                title: offer.manifest.relative_path,
                committed_bytes: committed,
                total_bytes: offer.manifest.size_bytes,
                bytes_per_sec: 0.0,
                compression_saved_bytes: 0,
                status: offer.status.as_str().to_string(),
                final_path: None,
                last_error: None,
                ..Default::default()
            });
        }

        for mut rec in self.store.selected_receipts(compact).unwrap_or_default() {
            let mut writes = (0, 0);
            let mut check = None;
            if !matches!(rec.status.as_str(), "completed" | "rejected") {
                if let Some(phase) = self.server.phases.current(&rec.id) {
                    if phase == "saving_files" {
                        writes = self.server.phases.writes(&rec.id);
                    } else if !rec.is_folder {
                        check = self
                            .server
                            .phases
                            .reading(&rec.id)
                            .map(|(read, total)| CheckProgress { read, total });
                    }
                    rec.status = phase.into();
                    rec.error = None;
                }
            }
            transfers.push(LiveTransferView {
                transfer_id: rec.id,
                direction: "receive".into(),
                title: rec.name,
                peer_name: rec.peer_name,
                committed_bytes: rec.committed.min(rec.total),
                total_bytes: rec.total,
                status: rec.status,
                final_path: rec.destination,
                last_error: rec.error,
                updated_at: rec.updated,
                is_folder: rec.is_folder,
                files_done: rec.files_done,
                total_files: rec.total_files,
                group_written: writes.0,
                group_files: writes.1,
                check,
                can_discard: rec.upload,
                ..Default::default()
            });
        }

        self.receive_rates
            .lock()
            .unwrap()
            .update(std::time::Instant::now(), &mut transfers);
        for item in &mut transfers {
            item.can_discard = item.direction == "receive"
                && item.can_discard
                && matches!(
                    item.status.as_str(),
                    "waiting_data"
                        | "save_failed"
                        | "cleanup_pending"
                        | "paused_cancelled"
                        | "paused_insufficient_storage"
                        | "corrupted_temp"
                        | "source_changed"
                );
        }
        transfers.sort_by(|a, b| order(a).cmp(&order(b)));
        if compact {
            let mut recent = 0;
            transfers.retain(|row| {
                if !finished(row) {
                    return true;
                }
                recent += 1;
                recent <= RECENT
            });
        }
        let mut pending_pairings = self.server.pairing.list_pending();
        pending_pairings.extend(self.direct_link.list_pending_ble_pairings());

        let (active_qr_session, qr_network_changed) = self
            .server
            .qr_pairing
            .session_view(std::time::Instant::now(), || self.qr_addresses());
        EngineStateSnapshot {
            nickname: self.nickname.read().unwrap().clone(),
            visibility: self.discovery.visibility(),
            active_qr_session,
            qr_network_changed,
            listen_port: self.listen_port(),
            receive_dir: recv.to_string_lossy().to_string(),
            free_space_bytes: free,
            discovery_warning: self.discovery.warning(),
            nearby_devices: self.discovery.list_devices(),
            connected_peers: self.server.links.snapshot(),
            ble_peers: self.direct_link.list_ble_peers(),
            trusted_peers,
            pending_pairings,
            pending_incoming_transfers: {
                let mut incoming = self.consent.snapshot();
                incoming.extend(self.pending_incoming.lock().unwrap().iter().cloned());
                incoming
            },
            active_outbound_pin: self.active_outbound_pin.lock().unwrap().clone(),
            qr_connect_status: self.qr_connect_status.lock().unwrap().clone(),
            transfers,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn home_prefers_actionable_jobs_and_sorts_equal_seconds_stably() {
        let mut map = HashMap::new();
        for i in 0..20 {
            let id = format!("{i:02}");
            let v = LiveTransferView {
                transfer_id: id.clone(),
                direction: "upload".into(),
                status: if i == 19 { "failed" } else { "completed" }.into(),
                can_resume: i == 19,
                updated_at: if i == 18 { 10 } else { 9 },
                ..Default::default()
            };
            map.insert(id, v);
        }
        let mut recent = outgoing(&map, true);
        recent.sort_by(|a, b| order(a).cmp(&order(b)));
        assert_eq!(
            recent
                .iter()
                .map(|t| t.transfer_id.as_str())
                .collect::<Vec<_>>(),
            ["19", "18", "00", "01"]
        );
        assert_eq!(outgoing(&map, false).len(), 20);
    }
}

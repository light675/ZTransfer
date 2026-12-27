// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0
//! One queue per receipt across all clients and the local server sharing
//! this store. Folder operations acquire parent then child, never vice versa.
use super::*;
use std::collections::HashMap;
use std::sync::Weak;

pub(super) type TransferLocks = Arc<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>>;

impl StateStore {
    /// Keep check/write/sync/commit for a task serialized, even over multiple sockets.
    pub(crate) async fn lock_task(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let slot = {
            let mut map = self.locks.lock().unwrap();
            if map.len() > 64 {
                map.retain(|_, v| v.strong_count() > 0);
            }
            let entry = map.entry(id.to_string()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let slot = Arc::new(tokio::sync::Mutex::new(()));
                *entry = Arc::downgrade(&slot);
                slot
            })
        };
        slot.lock_owned().await
    }

    /// Keep the original error if there is no room even to update SQLite.
    /// Terminal receipts are immutable, including after a lost final ACK.
    pub(crate) fn receive_failed(&self, id: &str, error: &CoreError) {
        let _ = self.update_status(
            id,
            Self::receive_error_status(error),
            Some(&error.to_string()),
        );
    }
}

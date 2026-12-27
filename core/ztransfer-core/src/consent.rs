// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! One UI decision per live proposal. No filename, digest or stale UI event
//! can authorize another request. Dropping a request also drops its prompt.
use crate::protocol::FileManifest;
use crate::store::StateStore;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingIncomingTransferView {
    pub request_id: String,
    pub peer_fingerprint: String,
    pub peer_nickname: String,
    pub relative_path: String,
    pub size_bytes: u64,
}

type Choice = Result<Option<PathBuf>, String>;
struct Question {
    // Bound to the exact authenticated proposal. The UI sees only a fresh
    // question ID. Retrying the same file never reuses a prior decision.
    transfer: String,
    session: String,
    view: PendingIncomingTransferView,
    send: oneshot::Sender<Choice>,
}

#[derive(Clone)]
pub struct ConsentQueue {
    store: StateStore,
    entries: Arc<Mutex<VecDeque<Question>>>,
}

struct Pending<'a>(&'a ConsentQueue, String);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0
            .entries
            .lock()
            .unwrap()
            .retain(|q| q.view.request_id != self.1);
    }
}

impl ConsentQueue {
    pub(crate) fn new(store: StateStore) -> Self {
        Self {
            store,
            entries: Default::default(),
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<PendingIncomingTransferView> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.view.clone())
            .collect()
    }

    pub(crate) fn decide(&self, id: &str, accept: bool, dir: Option<PathBuf>) {
        let Some(q) = self.take(|q| q.view.request_id == id) else {
            return;
        };
        let _ = q.send.send(if accept {
            Ok(dir)
        } else {
            Err("接收方已拒绝此次传输".into())
        });
    }

    fn take(&self, matches: impl Fn(&Question) -> bool) -> Option<Question> {
        let mut entries = self.entries.lock().unwrap();
        let index = entries.iter().position(matches)?;
        entries.remove(index)
    }

    pub(crate) fn withdraw(&self, session: &str, peer: &str, transfer: &str) -> bool {
        // Dropping the one-shot sender releases ask(), including its task
        // guard. The cancellation handler must never wait behind that guard.
        self.take(|q| {
            q.transfer == transfer && q.session == session && q.view.peer_fingerprint == peer
        })
        .is_some()
    }

    pub(crate) async fn ask(&self, manifest: &FileManifest, peer: &str, transfer: &str) -> Choice {
        let paired = self
            .store
            .get_paired_peer(peer)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "设备已取消配对".to_string())?;
        let id = Uuid::new_v4().to_string();
        let (send, recv) = oneshot::channel();
        let view = PendingIncomingTransferView {
            request_id: id.clone(),
            peer_fingerprint: peer.to_owned(),
            peer_nickname: paired.display_name,
            relative_path: manifest.relative_path.clone(),
            size_bytes: manifest.size_bytes,
        };
        {
            let mut q = self.entries.lock().unwrap();
            if q.len() >= 16 {
                return Err("等待接收的任务过多，请稍后重试".into());
            }
            q.push_back(Question {
                transfer: transfer.to_owned(),
                session: paired.session_id.clone(),
                view,
                send,
            });
        }
        let _pending = Pending(self, id);
        let decision = tokio::time::timeout(Duration::from_secs(120), recv)
            .await
            .map_err(|_| "等待确认超时，请重新发送".to_string())?
            .map_err(|_| "接收请求已取消".to_string())??;
        if self
            .store
            .get_paired_peer(peer)
            .map_err(|e| e.to_string())?
            .is_none_or(|v| v.session_id != paired.session_id)
        {
            return Err("配对已变更，请重新发送".into());
        }
        Ok(decision)
    }
}
